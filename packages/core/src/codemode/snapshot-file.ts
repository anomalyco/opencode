export * as CodeModeSnapshotFile from "./snapshot-file.js"

import { ByteSize, Clock, Duration, Effect, Layer, Option, Schema } from "effect"
import path from "path"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { FSUtil } from "@opencode/util/fs-util"
import { Global } from "@opencode/util/global"
import { CodeModeSnapshots } from "./snapshots.js"

/** Marks a file as a Code Mode snapshot, so a foreign file is refused before its header is decoded. */
export const MAGIC = "OPENCODE_CODEMODE_SNAPSHOT"
export const VERSION = 1
/** The most a snapshot file may hold, header included. */
export const MAX_BYTES = 64 * 1024 * 1024
export const DIRECTORY = "codemode"
const RETENTION = Duration.days(7)
/** A file younger than this may belong to a write in progress, so a sweep leaves it alone even when not kept. */
const GRACE = Duration.hours(1)

const EXTENSION = ".snapshot"
const TEMPORARY = ".tmp"
const encoder = new TextEncoder()
const MAGIC_BYTES = encoder.encode(MAGIC)
const VERSION_OFFSET = MAGIC_BYTES.length
const LENGTH_OFFSET = VERSION_OFFSET + 1
const HEADER_OFFSET = LENGTH_OFFSET + 4
const decoder = new TextDecoder("utf-8", { fatal: true })

const decodeHeader = Schema.decodeUnknownOption(Schema.fromJsonString(CodeModeSnapshots.Header))

const layer = Layer.effect(
  CodeModeSnapshots.Service,
  Effect.gen(function* () {
    const fs = yield* FSUtil.Service
    const global = yield* Global.Service
    const directory = path.join(global.cache, DIRECTORY)

    const file = (runID: string) => path.join(directory, runID + EXTENSION)

    const discard = (target: string) =>
      fs.remove(target, { force: true }).pipe(Effect.ignore, Effect.as(Option.none<CodeModeSnapshots.Saved>()))

    const write = Effect.fn("CodeModeSnapshotFile.write")(function* (
      runID: string,
      header: CodeModeSnapshots.Header,
      bytes: Uint8Array,
    ) {
      if (!safeRunID(runID))
        return yield* new CodeModeSnapshots.WriteError({ runID, cause: new Error("Unsafe Code Mode run ID") })
      const json = encoder.encode(JSON.stringify(header))
      const size = HEADER_OFFSET + json.length + bytes.length
      if (size > MAX_BYTES) return yield* new CodeModeSnapshots.TooLargeError({ size, max: MAX_BYTES })
      const prefix = new Uint8Array(HEADER_OFFSET)
      prefix.set(MAGIC_BYTES)
      prefix[VERSION_OFFSET] = VERSION
      new DataView(prefix.buffer).setUint32(LENGTH_OFFSET, json.length, true)
      // The temporary file sits beside its destination so the rename replaces it in one step on the same file system.
      const temporary = path.join(directory, `${runID}.${crypto.randomUUID()}${TEMPORARY}`)
      yield* Effect.gen(function* () {
        yield* fs.ensureDir(directory)
        if (process.platform !== "win32") yield* fs.chmod(directory, 0o700)
        yield* Effect.gen(function* () {
          const handle = yield* fs.open(temporary, { flag: "wx", mode: 0o600 })
          yield* handle.writeAll(prefix)
          yield* handle.writeAll(json)
          yield* handle.writeAll(bytes)
          yield* handle.sync
          if (process.platform !== "win32") yield* fs.chmod(temporary, 0o600)
        }).pipe(
          Effect.scoped,
          Effect.andThen(fs.rename(temporary, file(runID))),
          Effect.onError(() => fs.remove(temporary, { force: true }).pipe(Effect.ignore)),
        )
      }).pipe(Effect.mapError((cause) => new CodeModeSnapshots.WriteError({ runID, cause })))
    })

    const read = Effect.fnUntraced(function* (runID: string) {
      if (!safeRunID(runID)) return Option.none<CodeModeSnapshots.Saved>()
      const target = file(runID)
      const info = yield* fs.stat(target).pipe(Effect.catch(() => Effect.undefined))
      if (!info || info.type !== "File") return Option.none<CodeModeSnapshots.Saved>()
      if (info.size > ByteSize.bytes(MAX_BYTES)) return yield* discard(target)
      // A read that fails for a temporary reason is not damage, so the file stays for a later attempt.
      const content = yield* fs.readFile(target).pipe(Effect.catch(() => Effect.undefined))
      if (!content) return Option.none<CodeModeSnapshots.Saved>()
      // The file may have grown between the stat and the read.
      if (content.length > MAX_BYTES) return yield* discard(target)
      const snapshot = parse(content)
      if (snapshot && snapshot.header.runID === runID) return Option.some(snapshot)
      return yield* discard(target)
    })

    const remove = Effect.fn("CodeModeSnapshotFile.remove")(function* (runID: string) {
      if (!safeRunID(runID)) return
      yield* fs.remove(file(runID), { force: true }).pipe(Effect.ignore)
    })

    // A file whose modified time is unknown is never deleted, since its age can't be told.
    const removeIfOlder = (target: string, cutoff: number) =>
      Effect.gen(function* () {
        const info = yield* fs.stat(target)
        const mtime = Option.getOrUndefined(info.mtime)
        if (!mtime || mtime.getTime() >= cutoff) return
        yield* fs.remove(target, { force: true })
      }).pipe(Effect.ignore)

    const sweep = Effect.fn("CodeModeSnapshotFile.sweep")(function* (options: CodeModeSnapshots.SweepOptions) {
      const names = yield* fs.readDirectory(directory).pipe(Effect.orElseSucceed(() => [] as Array<string>))
      const targets = names.filter((name) => name.endsWith(EXTENSION) || name.endsWith(TEMPORARY))
      // A keep lookup can be a database query; pay for it once, and only when a file's fate depends on it.
      const keep = yield* Effect.cached(options.keep)
      const now = yield* Clock.currentTimeMillis
      const cutoff = now - Duration.toMillis(options.maxAge ?? RETENTION)
      const graceCutoff = now - Duration.toMillis(GRACE)
      yield* Effect.forEach(
        targets,
        Effect.fnUntraced(function* (name) {
          const target = path.join(directory, name)
          if (name.endsWith(TEMPORARY)) return yield* removeIfOlder(target, graceCutoff)
          const info = yield* fs.stat(target).pipe(Effect.orElseSucceed(() => undefined))
          const mtime = info && Option.getOrUndefined(info.mtime)?.getTime()
          if (mtime === undefined) return
          // Fresh and expired files get the same answer whether kept or not.
          if (mtime < cutoff === mtime < graceCutoff) {
            if (mtime < graceCutoff) yield* removeIfOlder(target, graceCutoff)
            return
          }
          const kept = (yield* keep).has(name.slice(0, -EXTENSION.length))
          yield* removeIfOlder(target, kept ? cutoff : graceCutoff)
        }),
        { concurrency: 8, discard: true },
      )
    })

    return CodeModeSnapshots.Service.of({ write, read, remove, sweep })
  }),
)

export const node = makeGlobalNode({ service: CodeModeSnapshots.Service, layer, deps: [FSUtil.node, Global.node] })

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

function parse(content: Uint8Array): CodeModeSnapshots.Saved | undefined {
  if (content.length < HEADER_OFFSET) return
  if (!MAGIC_BYTES.every((byte, index) => content[index] === byte)) return
  if (content[VERSION_OFFSET] !== VERSION) return
  const length = new DataView(content.buffer, content.byteOffset, content.byteLength).getUint32(LENGTH_OFFSET, true)
  const end = HEADER_OFFSET + length
  if (length === 0 || end > content.length) return
  const text = decodeText(content.subarray(HEADER_OFFSET, end))
  if (text === undefined) return
  const header = Option.getOrUndefined(decodeHeader(text))
  if (!header) return
  return { header, bytes: content.subarray(end) }
}

function decodeText(bytes: Uint8Array) {
  try {
    return decoder.decode(bytes)
  } catch {
    return undefined
  }
}
