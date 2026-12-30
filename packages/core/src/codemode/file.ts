export * as CodeModeFile from "./file.js"

import { Extension, Host } from "@opencode/codemode"
import { FSUtil } from "@opencode/util/fs-util"
import { Context, Effect, Option, Schema, Stream } from "effect"
import { Environment } from "../environment/index.js"
import { FileAccess } from "../file-access.js"
import { FileMutation } from "../file-mutation.js"
import { FileWrite } from "../file-write.js"
import { Instructions } from "../instructions/index.js"
import { fileDiff } from "../tool/plugin/file-diff.js"
import {
  decode,
  followed,
  MAX_READ_BYTES,
  method,
  mime,
  nodeError,
  owned,
  readTooLarge,
  readWhole,
  text,
  toPath,
} from "./bun.js"
import { CodeModeDiffs } from "./diffs.js"
import { CodeModeExecution, later } from "./execution.js"

export { MAX_READ_BYTES }

/** The session's file services, which the `file` global reads and writes through. */
export type Services = FileAccess.Service | FileWrite.Service | FileMutation.Service

type FileHost = {
  readonly context: FileAccess.Invocation
  readonly access: FileAccess.Interface
  readonly fileWrite: FileWrite.Interface
  readonly fileMutation: FileMutation.Interface
}

type Slice = { readonly start?: number; readonly end?: number }
type WholeHandle = { readonly _tag: "whole"; readonly name: string }
type SliceHandle = { readonly _tag: "slice"; readonly name: string; readonly slices: readonly [Slice, ...Slice[]] }
type Handle = WholeHandle | SliceHandle
type WriteMode = "write" | "append"
type Bound = "start" | "end"

export type StreamBody = {
  readonly type: string
  readonly size: number | undefined
  readonly open: () => Effect.Effect<ReadableStream<Uint8Array>>
}

// Keep `bytes` as a plain function (not `Host.fn`) because psychoscript 0.21.0 only registers plain functions in its
// reverse map for `takesFunctions` and snapshot rewrap.
const handles = new WeakMap<Function, Handle>()

const service = <I, S>(key: Context.Key<I, S>) =>
  Effect.flatMap(Effect.serviceOption(key), (found) =>
    Option.isSome(found)
      ? Effect.succeed(found.value)
      : Effect.die(new Error("Code Mode file() needs the session's file services.")),
  )

const call = <A, E>(syscall: string, name: string, run: (host: FileHost) => Effect.Effect<A, E>) =>
  Effect.gen(function* () {
    const context = yield* CodeModeExecution.Service
    const access = yield* service(FileAccess.Service)
    const fileWrite = yield* service(FileWrite.Service)
    const fileMutation = yield* service(FileMutation.Service)
    return yield* run({ context, access, fileWrite, fileMutation })
  }).pipe(Effect.mapError((error) => nodeError(error, syscall, name)))

const open = (input: unknown) => {
  if ((typeof input === "string" && input.length > 0) || input instanceof URL)
    return makeRef({ _tag: "whole", name: toPath(input) })
  throw new TypeError("file(path) expects a non-empty path string or file: URL.")
}

const makeRef = (handle: Handle) => {
  const readRow: CodeModeExecution.Row = { tool: "read", input: { path: handle.name } }
  const bytes = later(() => CodeModeExecution.track(readRow, read(handle)))
  handles.set(bytes, handle)
  return {
    path: handle.name,
    text: later(() => CodeModeExecution.track(readRow, read(handle).pipe(Effect.map(decode)))),
    json: later(() =>
      CodeModeExecution.track(
        readRow,
        read(handle).pipe(
          Effect.flatMap((data) =>
            Effect.try({ try: (): unknown => JSON.parse(decode(data)), catch: (error) => error }),
          ),
        ),
      ),
    ),
    bytes,
    slice: (startByte?: unknown, endByte?: unknown): unknown => {
      const start = normalizeBound(startByte, "start")
      const end = normalizeBound(endByte, "end")
      const next: Slice = {
        ...(start === undefined ? {} : { start }),
        ...(end === undefined ? {} : { end }),
      }
      const slices: readonly [Slice, ...Slice[]] = handle._tag === "slice" ? [...handle.slices, next] : [next]
      return makeRef({ _tag: "slice", name: handle.name, slices })
    },
    exists: later(() => exists(handle)),
    stat: later(() => stat(handle)),
    ...mutations(handle),
  }
}

const mutations = (handle: Handle) => {
  switch (handle._tag) {
    case "whole":
      return {
        write: later((src: unknown) => mutate(handle, src, "write")),
        append: later((src: unknown) => mutate(handle, src, "append")),
        delete: later(() => remove(handle)),
      }
    case "slice":
      return {
        write: later(() => Effect.fail(new TypeError("Cannot write to a sliced file handle."))),
        append: later(() => Effect.fail(new TypeError("Cannot append to a sliced file handle."))),
        delete: later(() => Effect.fail(new TypeError("Cannot delete a sliced file handle."))),
      }
    default:
      return handle satisfies never
  }
}

const normalizeBound = (value: unknown, bound: Bound): number | undefined => {
  if (value === undefined) return undefined
  if (typeof value !== "number") throw new TypeError("file.slice expects numeric byte offsets.")
  if (Number.isNaN(value) || value === -Infinity) return 0
  if (value === Infinity) return bound === "end" ? undefined : Number.MAX_SAFE_INTEGER
  return Math.trunc(value)
}

const resolveRange = (slices: readonly [Slice, ...Slice[]], size: number) =>
  slices.reduce(
    (range, slice) => {
      const start = clamp(slice.start, 0, range.length)
      const end = clamp(slice.end, range.length, range.length)
      return { offset: range.offset + start, length: Math.max(end - start, 0) }
    },
    { offset: 0, length: size },
  )

const clamp = (value: number | undefined, fallback: number, size: number) => {
  if (value === undefined) return fallback
  return value < 0 ? Math.max(size + value, 0) : Math.min(value, size)
}

const read = (handle: Handle) =>
  call("open", handle.name, (host) =>
    Effect.gen(function* () {
      const target = yield* host.access.authorizeRead(handle.name, host.context)
      const files = target.environment.files
      const info = yield* followedFile(files, target.absolute)
      if (handle._tag === "whole") return yield* readWhole(files, target.absolute, handle.name, info.size)
      const range = resolveRange(handle.slices, info.size)
      if (range.length === 0) return new Uint8Array(0)
      if (range.length > MAX_READ_BYTES) return yield* Effect.fail(readTooLarge(handle.name, range.length))
      return plainBytes((yield* files.read(target.absolute, range)).bytes)
    }),
  )

// A plain Uint8Array over the same memory: a driver may return a Buffer.
const plainBytes = (bytes: Uint8Array) => new Uint8Array(bytes.buffer, bytes.byteOffset, bytes.byteLength)

const followedFile = (files: Environment.Files, absolute: string) =>
  Effect.flatMap(followed(files, absolute), (info) =>
    info.type === "directory"
      ? Effect.fail(new Environment.WrongKind({ path: absolute, actual: info.type }))
      : Effect.succeed(info),
  )

const exists = (handle: Handle) =>
  call("access", handle.name, (host) =>
    Effect.gen(function* () {
      const target = yield* host.access.authorizeRead(handle.name, host.context)
      return yield* Environment.typeFollowing(target.environment.files, target.absolute).pipe(
        Effect.map((type) => type === "file"),
        Effect.catchTag("Environment.NotFound", () => Effect.succeed(false)),
      )
    }),
  )

// Plain JSON so the result survives REPL snapshots. Follows valid symlinks and reports dangling ones as "symlink".
const stat = (handle: Handle) =>
  call("stat", handle.name, (host) =>
    Effect.gen(function* () {
      const target = yield* host.access.authorizeRead(handle.name, host.context)
      const files = target.environment.files
      const own = yield* statOption(files, target.absolute)
      if (own === undefined) return null
      const info =
        own.type !== "symlink"
          ? own
          : yield* files.read(target.absolute, { offset: 0, length: 0 }).pipe(
              Effect.map((result) => result.info),
              Effect.catchTag("Environment.WrongKind", (error) => Effect.succeed({ ...own, type: error.actual })),
              Effect.catchTag("Environment.NotFound", () => Effect.succeed(own)),
            )
      return { type: fileType(info.type), size: info.size, mtimeMs: info.mtimeMs }
    }),
  )

const fileType = (type: Environment.FileType): "file" | "directory" | "symlink" | "other" => {
  switch (type) {
    case "file":
    case "directory":
    case "symlink":
    case "other":
      return type
    default:
      return type satisfies never
  }
}

const mutate = (to: WholeHandle, src: unknown, mode: WriteMode) => {
  const from = handleOf(src)
  const row: CodeModeExecution.Row = {
    tool: "write",
    input: from ? { path: to.name, from: from.name } : { path: to.name },
  }
  const getReader = from ? undefined : bodyReader(src)
  const action = from
    ? copy(to, from, mode)
    : getReader
      ? call("open", to.name, (host) =>
          putStream(host, to, mode, () => Effect.succeed(readerStream(getReader, `file.${mode}`))),
        )
      : contents(src, `file.${mode}`).pipe(Effect.flatMap((bytes) => put(to, bytes, mode)))
  return CodeModeExecution.track(row, action)
}

const copy = (to: WholeHandle, from: Handle, mode: WriteMode) =>
  call("open", to.name, (host) =>
    Effect.gen(function* () {
      const fromError = (error: unknown) => nodeError(error, "open", from.name)
      const source = yield* host.access.authorizeRead(from.name, host.context).pipe(Effect.mapError(fromError))
      return yield* putStream(host, to, mode, (destination) =>
        Effect.gen(function* () {
          const sourceInfo = yield* followedFile(source.environment.files, source.absolute).pipe(
            Effect.mapError(fromError),
          )
          const range = from._tag === "slice" ? resolveRange(from.slices, sourceInfo.size) : undefined
          const same =
            source.environment.id === destination.environment.id &&
            (source.environment.local
              ? FSUtil.resolve(source.absolute) === FSUtil.resolve(destination.absolute)
              : source.absolute === destination.absolute)
          if (same && range === undefined && mode === "write") return sourceInfo.size
          if (same && range === undefined && sourceInfo.size === 0) return 0
          // Bound non-empty appends to the starting size so self-appends (including via links) never chase new bytes,
          // while leaving 0-byte non-self sources unbounded so pseudo-files such as /proc/* still stream.
          const options =
            range !== undefined
              ? { offset: range.offset, bytesToRead: range.length }
              : mode === "append" && sourceInfo.size > 0
                ? { offset: 0, bytesToRead: sourceInfo.size }
                : undefined
          return range?.length === 0
            ? Stream.empty
            : Environment.stream(source.environment.files, source.absolute, options).pipe(Stream.mapError(fromError))
        }),
      )
    }),
  )

const MAX_SYMLINK_HOPS = 40

const resolveSymlinkTarget = (
  files: Environment.Files,
  rules: FileAccess.Target["environment"]["path"],
  linkPath: string,
) =>
  Effect.gen(function* () {
    const realpath = files.realpath
    if (realpath === undefined) return linkPath
    const resolved = yield* realpath(linkPath).pipe(
      Effect.catchTag("Environment.NotFound", () => Effect.undefined),
    )
    if (resolved !== undefined) return resolved
    const readlink = files.readlink
    if (readlink === undefined) return linkPath
    let current = linkPath
    for (let hop = 0; hop < MAX_SYMLINK_HOPS; hop++) {
      const raw = yield* readlink(current).pipe(Effect.catchTag("Environment.NotFound", () => Effect.undefined))
      if (raw === undefined) return current
      const dir = rules.dirname(current)
      const base = yield* realpath(dir).pipe(Effect.catchTag("Environment.NotFound", () => Effect.succeed(dir)))
      const next = rules.resolve(base, raw)
      const nextInfo = yield* statOption(files, next)
      if (nextInfo?.type !== "symlink") return next
      current = next
    }
    return yield* new Environment.Failed({
      path: linkPath,
      cause: Object.assign(new Error(`ELOOP: too many levels of symbolic links, '${linkPath}'`), { code: "ELOOP" }),
    })
  })

const resolveDestination = (host: FileHost, target: FileAccess.Target) =>
  Effect.gen(function* () {
    const files = target.environment.files
    const own = yield* statOption(files, target.absolute)
    if (own?.type !== "symlink") {
      return { destination: target, targets: [target] as const, existing: own }
    }
    // Follow an existing (including dangling) destination symlink so permission checks and writes act on its target.
    const resolved = yield* resolveSymlinkTarget(files, target.environment.path, target.absolute)
    const destination =
      resolved === target.absolute ? target : yield* host.access.resolve({ path: resolved, kind: "file", base: target })
    if (destination !== target) yield* host.access.authorizeExternal([destination], host.context)
    const existing = yield* followedOption(files, target.absolute)
    return {
      destination,
      targets: destination === target ? [target] : [target, destination],
      existing,
    }
  })

const putStream = <E1, E2>(
  host: FileHost,
  to: WholeHandle,
  mode: WriteMode,
  prepare: (destination: FileAccess.Target) => Effect.Effect<Stream.Stream<Uint8Array, E2> | number, E1>,
) =>
  Effect.gen(function* () {
    const target = yield* host.fileWrite.target(to.name, host.context)
    const { destination, targets, existing } = yield* resolveDestination(host, target)
    return yield* Effect.gen(function* () {
      const content = yield* prepare(destination)
      if (existing?.type === "directory")
        return yield* new Environment.WrongKind({ path: target.absolute, actual: existing.type })
      const status = existing === undefined ? "added" : "modified"
      yield* host.fileWrite.authorize(targets, host.context)
      if (typeof content === "number") return content
      const result =
        mode === "write"
          ? yield* host.fileMutation.writeStream({ target: destination, content })
          : yield* host.fileMutation.appendStream({ target: destination, content })
      yield* mode === "write"
        ? CodeModeDiffs.written(target, status, undefined)
        : CodeModeDiffs.appended(target, status, undefined)
      return result.bytesWritten
    }).pipe(host.fileMutation.withLock(targets))
  })

const put = (to: WholeHandle, bytes: Uint8Array, mode: WriteMode) =>
  call("open", to.name, (host) =>
    Effect.gen(function* () {
      const target = yield* host.fileWrite.target(to.name, host.context)
      const { destination, targets, existing } = yield* resolveDestination(host, target)
      return yield* Effect.gen(function* () {
        if (existing?.type === "directory")
          return yield* new Environment.WrongKind({ path: target.absolute, actual: existing.type })
        const status = existing === undefined ? "added" : "modified"
        const withinBudget =
          bytes.byteLength <= CodeModeDiffs.MAX_PATCH_BYTES &&
          (mode === "append" || (existing?.size ?? 0) <= CodeModeDiffs.MAX_PATCH_BYTES)
        const after = withinBudget ? text(bytes) : undefined
        const before =
          after === undefined || mode === "append" || existing === undefined
            ? ""
            : text((yield* destination.environment.files.read(destination.absolute)).bytes)
        const preview =
          after !== undefined && before !== undefined ? fileDiff(target.resource, before, after, status) : undefined
        yield* host.fileWrite.authorize(targets, host.context, preview)
        if (mode === "append") {
          if (existing === undefined)
            yield* destination.environment.files.mkdir(
              destination.environment.path.dirname(destination.absolute),
            )
          yield* host.fileMutation.append({ target: destination, content: bytes })
          yield* CodeModeDiffs.appended(target, status, after)
          return bytes.byteLength
        }
        yield* host.fileMutation.write({ target: destination, content: bytes })
        yield* CodeModeDiffs.written(target, status, preview)
        return bytes.byteLength
      }).pipe(host.fileMutation.withLock(targets))
    }),
  )

const remove = (handle: WholeHandle) =>
  CodeModeExecution.track(
    { tool: "delete", input: { path: handle.name } },
    call("unlink", handle.name, (host) =>
      Effect.gen(function* () {
        const target = yield* host.fileWrite.target(handle.name, host.context)
        yield* Effect.gen(function* () {
          const info = yield* target.environment.files.stat(target.absolute)
          if (info.type === "directory")
            return yield* new Environment.WrongKind({ path: target.absolute, actual: info.type })
          yield* host.fileWrite.authorize(target, host.context)
          yield* target.environment.files.remove(target.absolute)
          yield* CodeModeDiffs.record({ file: target.resource, status: "deleted" })
        }).pipe(host.fileMutation.withLock([target]))
      }),
    ),
  )

const statOption = (files: Environment.Files, absolute: string) =>
  files.stat(absolute).pipe(Effect.catchTag("Environment.NotFound", () => Effect.undefined))

const followedOption = (files: Environment.Files, absolute: string) =>
  followed(files, absolute).pipe(Effect.catchTag("Environment.NotFound", () => Effect.undefined))

/** A `file()` handle given as a `fetch` body, read into a Blob of its MIME type. Any other value is left as it is. */
export const body = <A>(value: A) => {
  const from = handleOf(value)
  if (!from) return Effect.succeed(value)
  return Effect.map(read(from), (bytes) => new Blob([owned(bytes)], { type: mime(from.name) }))
}

/**
 * A `file()` handle prepared as a repeatable streaming `fetch` body for HTTP requests, so 307/308 redirects can open a
 * fresh stream. Returns `undefined` for any other value without touching file services.
 */
export const streamBody = (value: unknown) => {
  const from = handleOf(value)
  if (!from) return Effect.undefined
  return call("open", from.name, (host) =>
    Effect.gen(function* () {
      const target = yield* host.access.authorizeRead(from.name, host.context)
      const files = target.environment.files
      const info = yield* followedFile(files, target.absolute)
      const range = from._tag === "slice" ? resolveRange(from.slices, info.size) : undefined
      // Skip Content-Length for 0-byte unsliced files because pseudo-files such as /proc/* report size 0.
      const size = range !== undefined ? range.length : info.size > 0 ? info.size : undefined
      const options = range ? { offset: range.offset, bytesToRead: range.length } : undefined
      const prepared: StreamBody = {
        type: mime(from.name),
        size,
        open: () =>
          Stream.toReadableStreamEffect(
            range?.length === 0 ? Stream.empty : Environment.stream(files, target.absolute, options),
            { strategy: { highWaterMark: 0 } },
          ),
      }
      return prepared
    }),
  )
}

const handleOf = (value: unknown) => {
  const bytes = method(value, "bytes")
  return bytes && handles.get(bytes)
}

const bodyReader = (value: unknown) => {
  if (typeof value !== "object" || value === null || !("body" in value)) return undefined
  return method(value.body, "getReader")
}

const readerStream = (getReader: Function, api: string): Stream.Stream<Uint8Array, unknown> =>
  Stream.unwrap(
    Effect.gen(function* () {
      let done = false
      const reader = yield* Effect.acquireRelease(
        Effect.try({
          try: () => {
            const raw: unknown = getReader()
            const read = method(raw, "read")
            if (!read) throw new TypeError(`${api} expected Response.body.getReader() to return a reader.`)
            return { read, cancel: method(raw, "cancel"), releaseLock: method(raw, "releaseLock") }
          },
          catch: (error) => error,
        }),
        (acquired) => {
          if (done) {
            const release = acquired.releaseLock
            return release ? Effect.try(() => void release()).pipe(Effect.ignore) : Effect.void
          }
          // Cancel unfinished readers so psychoscript clears the StreamingResponse suspend hold on failure/interrupt.
          const cancel = acquired.cancel
          return cancel ? Effect.tryPromise(async () => void (await cancel())).pipe(Effect.ignore) : Effect.void
        },
      )
      return Stream.paginate(undefined as void, () =>
        Effect.tryPromise({ try: async (): Promise<unknown> => reader.read(), catch: (error) => error }).pipe(
          Effect.flatMap((step) => {
            if (typeof step !== "object" || step === null)
              return Effect.fail(new TypeError(`${api} expected a stream read result object.`))
            if ("done" in step && step.done === true) {
              done = true
              return Effect.succeed([[] as ReadonlyArray<Uint8Array>, Option.none<void>()] as const)
            }
            const chunk = "value" in step ? step.value : undefined
            if (!(chunk instanceof Uint8Array))
              return Effect.fail(new TypeError(`${api} expected Uint8Array chunks from Response.body.`))
            return Effect.succeed([chunk.byteLength > 0 ? [chunk] : [], Option.some<void>(undefined)] as const)
          }),
        ),
      )
    }),
  )

const contents = (data: unknown, api: string) => {
  const given = toBytes(data)
  if (given) return Effect.succeed(given)
  const unwritable = () =>
    new TypeError(`${api} expects a string, a Uint8Array, an ArrayBuffer, a file() handle, or a Response.`)
  const reader = method(data, "bytes") ?? method(data, "arrayBuffer") ?? method(data, "text")
  if (!reader) return Effect.fail(unwritable())
  return Effect.tryPromise({ try: async (): Promise<unknown> => reader(), catch: (error) => error }).pipe(
    Effect.flatMap((result) => {
      const bytes = toBytes(result)
      return bytes ? Effect.succeed(bytes) : Effect.fail(unwritable())
    }),
  )
}

const toBytes = (value: unknown) => {
  if (typeof value === "string") return Buffer.from(value)
  if (value instanceof Uint8Array) return value
  if (value instanceof ArrayBuffer) return new Uint8Array(value)
}

const SliceSchema = Schema.Struct({
  start: Schema.optionalKey(Schema.Number),
  end: Schema.optionalKey(Schema.Number),
})

const SavedHandle = Schema.Union([
  Schema.Struct({ _tag: Schema.Literal("whole"), path: Schema.String }),
  Schema.Struct({ _tag: Schema.Literal("slice"), path: Schema.String, slices: Schema.NonEmptyArray(SliceSchema) }),
])

const decodeSaved = Schema.decodeUnknownSync(SavedHandle)

const guide = [
  "## file(path) in Code Mode",
  "",
  "```ts",
  "file(path: string): FileRef // lazy; supports ~, machine:path, fetch body",
  "// src: string | Uint8Array | FileRef | Response (creates parents; streams)",
  "type FileRef = {",
  "  path: string",
  "  text(): Promise<string>; json(): Promise<unknown>; bytes(): Promise<Uint8Array>",
  "  slice(startByte?: number, endByte?: number): FileRef // 0-based, negative from EOF",
  '  exists(): Promise<boolean>; stat(): Promise<{ type: "file"|"directory"|"symlink"|"other"; size: number; mtimeMs: number } | null>',
  "  write(src): Promise<number>; append(src): Promise<number>; delete(): Promise<void> // files only",
  "}",
  "```",
].join("\n")

const instructionsKey = Instructions.Key.make("core/codemode-file")
const instructionsCodec = Schema.toCodecJson(Schema.String)

/** The short guide to `file(path)`, sent while the session's Code Mode has it. */
export const instructions = (enabled: boolean): Instructions.List =>
  Instructions.make({
    key: instructionsKey,
    codec: instructionsCodec,
    read: Effect.succeed(enabled ? guide : Instructions.removed),
    render: {
      initial: (value) => value,
      changed: (_, current) => current,
      removed: () => "file(path) is no longer available in Code Mode scripts.",
    },
  })

/** Lazy `file(path)` global over the session's files and with the permissions the file tools ask. */
export const extension = Extension.make({
  name: "file",
  globals: {
    file: Host.fn((args) => open(args[0]), {
      snapshot: {
        encode: (value) => {
          const handle = handleOf(value)
          if (!handle) throw new TypeError("Cannot snapshot an unknown file() handle.")
          switch (handle._tag) {
            case "whole":
              return { _tag: "whole", path: handle.name }
            case "slice":
              return { _tag: "slice", path: handle.name, slices: handle.slices }
            default:
              return handle satisfies never
          }
        },
        decode: (data) => {
          const saved = decodeSaved(data)
          switch (saved._tag) {
            case "whole":
              return makeRef({ _tag: "whole", name: saved.path })
            case "slice":
              return makeRef({ _tag: "slice", name: saved.path, slices: saved.slices })
            default:
              return saved satisfies never
          }
        },
      },
    }),
  },
})
