export * as CodeModeSnapshotFile from "./snapshot-file.js"

import { ByteSize, Context, Duration, Effect, Layer, Option, Schema } from "effect"
import path from "path"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { FSUtil } from "@opencode/util/fs-util"
import { Global } from "@opencode/util/global"

/** Marks a file as a Code Mode snapshot, so a foreign file is refused before its header is decoded. */
export const MAGIC = "OPENCODE_CODEMODE_SNAPSHOT"
export const VERSION = 1
/** The most a snapshot file may hold, header included. */
export const MAX_BYTES = 64 * 1024 * 1024
export const DIRECTORY = "codemode"
export const RETENTION = Duration.days(7)

const EXTENSION = ".snapshot"
const TEMPORARY = ".tmp"
/** A temporary file younger than this may belong to a write in another process, so a sweep leaves it alone. */
const TEMPORARY_GRACE = Duration.hours(1)
const MAGIC_BYTES = new TextEncoder().encode(MAGIC)
const VERSION_OFFSET = MAGIC_BYTES.length
const LENGTH_OFFSET = VERSION_OFFSET + 1
const HEADER_OFFSET = LENGTH_OFFSET + 4
const encoder = new TextEncoder()
const decoder = new TextDecoder()

export const Header = Schema.Struct({
  fingerprint: Schema.String,
  runID: Schema.String,
  sessionID: Schema.String,
  /** Opaque run state: step rows, the call.key -> row map and diff baselines. */
  state: Schema.Json,
})

export type Header = typeof Header.Type

const decodeHeader = Schema.decodeUnknownOption(Schema.fromJsonString(Header))

export interface Snapshot {
  readonly header: Header
  readonly bytes: Uint8Array
}

export interface SweepOptions {
  readonly keep: (runID: string) => boolean
  /** Files last modified longer ago than this are deleted. Defaults to seven days. */
  readonly maxAge?: Duration.Input
}

export class TooLargeError extends Schema.TaggedError<TooLargeError>()("CodeModeSnapshotFile.TooLargeError", {
  size: Schema.Number,
  max: Schema.Number,
}) {
  override get message() {
    return `Code mode snapshot is ${this.size} bytes, over the ${this.max} byte limit`
  }
}

export interface Interface {
  readonly write: (runID: string, header: Header, bytes: Uint8Array) => Effect.Effect<void, TooLargeError>
  /** A missing or unreadable file is none; a damaged one is deleted before returning none. */
  readonly read: (runID: string) => Effect.Effect<Option.Option<Snapshot>>
  readonly remove: (runID: string) => Effect.Effect<void>
  /** Deletes snapshots `keep` rejects, snapshots older than `maxAge`, and stale temporary files. */
  readonly sweep: (options: SweepOptions) => Effect.Effect<void>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/CodeModeSnapshotFile") {}

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const fs = yield* FSUtil.Service
    const global = yield* Global.Service
    const directory = path.join(global.state, DIRECTORY)

    const file = (runID: string) => path.join(directory, runID + EXTENSION)

    const discard = (target: string) =>
      fs.remove(target, { force: true }).pipe(Effect.ignore, Effect.as(Option.none<Snapshot>()))

    const write = Effect.fn("CodeModeSnapshotFile.write")(function* (runID: string, header: Header, bytes: Uint8Array) {
      if (!safeRunID(runID)) return yield* Effect.die(new Error(`Unsafe Code Mode run ID: ${JSON.stringify(runID)}`))
      const json = encoder.encode(JSON.stringify(header))
      const size = HEADER_OFFSET + json.length + bytes.length
      if (size > MAX_BYTES) return yield* new TooLargeError({ size, max: MAX_BYTES })
      yield* fs.makeDirectory(directory, { recursive: true, mode: 0o700 }).pipe(Effect.orDie)
      yield* fs.chmod(directory, 0o700).pipe(Effect.orDie)
      const prefix = new Uint8Array(HEADER_OFFSET)
      prefix.set(MAGIC_BYTES)
      prefix[VERSION_OFFSET] = VERSION
      new DataView(prefix.buffer).setUint32(LENGTH_OFFSET, json.length, true)
      // The temporary file sits beside its destination so the rename replaces it in one step on the same file system.
      const temporary = path.join(directory, `${runID}.${crypto.randomUUID()}${TEMPORARY}`)
      yield* Effect.gen(function* () {
        const handle = yield* fs.open(temporary, { flag: "wx", mode: 0o600 })
        yield* handle.writeAll(prefix)
        yield* handle.writeAll(json)
        yield* handle.writeAll(bytes)
        yield* handle.sync
        yield* fs.chmod(temporary, 0o600)
      }).pipe(
        Effect.scoped,
        Effect.andThen(fs.rename(temporary, file(runID))),
        Effect.onError(() => fs.remove(temporary, { force: true }).pipe(Effect.ignore)),
        Effect.orDie,
      )
    })

    const read = Effect.fnUntraced(function* (runID: string) {
      if (!safeRunID(runID)) return Option.none<Snapshot>()
      const target = file(runID)
      const info = yield* fs.stat(target).pipe(Effect.catch(() => Effect.undefined))
      if (!info) return Option.none<Snapshot>()
      if (info.size > ByteSize.bytes(MAX_BYTES)) return yield* discard(target)
      // A read that fails for a temporary reason is not damage, so the file stays for a later attempt.
      const content = yield* fs.readFile(target).pipe(Effect.catch(() => Effect.undefined))
      if (!content) return Option.none<Snapshot>()
      const snapshot = parse(content)
      if (snapshot) return Option.some(snapshot)
      return yield* discard(target)
    })

    const remove = Effect.fn("CodeModeSnapshotFile.remove")(function* (runID: string) {
      if (!safeRunID(runID)) return
      yield* fs.remove(file(runID), { force: true }).pipe(Effect.ignore)
    })

    const removeIfExpired = (target: string, cutoff: number) =>
      Effect.gen(function* () {
        const info = yield* fs.stat(target)
        const mtime = Option.getOrUndefined(info.mtime)
        if (mtime && mtime.getTime() >= cutoff) return
        yield* fs.remove(target, { force: true })
      }).pipe(Effect.ignore)

    const sweep = Effect.fn("CodeModeSnapshotFile.sweep")(function* (options: SweepOptions) {
      const now = Date.now()
      const cutoff = now - Duration.toMillis(options.maxAge ?? RETENTION)
      const temporaryCutoff = now - Duration.toMillis(TEMPORARY_GRACE)
      const names = yield* fs.readDirectory(directory).pipe(Effect.orElseSucceed(() => [] as Array<string>))
      yield* Effect.forEach(
        names,
        (name) => {
          const target = path.join(directory, name)
          if (name.endsWith(TEMPORARY)) return removeIfExpired(target, temporaryCutoff)
          if (!name.endsWith(EXTENSION)) return Effect.void
          if (!options.keep(name.slice(0, -EXTENSION.length)))
            return fs.remove(target, { force: true }).pipe(Effect.ignore)
          return removeIfExpired(target, cutoff)
        },
        { concurrency: 8, discard: true },
      )
    })

    return Service.of({ write, read, remove, sweep })
  }),
)

export const node = makeGlobalNode({ service: Service, layer, deps: [FSUtil.node, Global.node] })

/** A run ID becomes a file name, so it must stay one path segment. */
function safeRunID(runID: string) {
  return (
    runID.length > 0 &&
    runID !== "." &&
    runID !== ".." &&
    !runID.includes("/") &&
    !runID.includes("\\") &&
    !runID.includes("\0")
  )
}

function parse(content: Uint8Array) {
  if (content.length < HEADER_OFFSET) return
  if (!MAGIC_BYTES.every((byte, index) => content[index] === byte)) return
  if (content[VERSION_OFFSET] !== VERSION) return
  const length = new DataView(content.buffer, content.byteOffset, content.byteLength).getUint32(LENGTH_OFFSET, true)
  const end = HEADER_OFFSET + length
  if (length === 0 || end > content.length) return
  const header = Option.getOrUndefined(decodeHeader(decoder.decode(content.subarray(HEADER_OFFSET, end))))
  if (!header) return
  return { header, bytes: content.subarray(end) }
}
