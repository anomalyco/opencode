export * as FileSystem from "./filesystem.js"

import { Entry, FileSystem, FindInput, Write } from "@opencode/schema/filesystem"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { FSUtil } from "@opencode/util/fs-util"
import { Context, Effect, Layer, Option, PlatformError, Schema, Stream } from "effect"
import { Environment } from "./environment/index.js"
import { UnavailableError } from "./filesystem/error.js"
import { FileSystemSearch } from "./filesystem/search.js"
import { Location } from "./location.js"
import { AbsolutePath, PositiveInt, RelativePath } from "./schema.js"
export { Entry, Match, Submatch } from "@opencode/schema/filesystem"
export { UnavailableError } from "./filesystem/error.js"

export interface ReadInput {
  readonly path: RelativePath
}

export interface WriteInput {
  /** Absolute, or relative to the location directory. */
  readonly path: string
  readonly data: Uint8Array
}

export class NotFoundError extends Schema.TaggedError<NotFoundError>()("FileSystem.NotFoundError", {
  path: RelativePath,
}) {}

export class DirectoryNotFoundError extends Schema.TaggedError<DirectoryNotFoundError>()(
  "FileSystem.DirectoryNotFoundError",
  {
    directory: AbsolutePath,
    cause: Schema.Defect(),
  },
) {
  override get message() {
    return `Directory not found: ${this.directory}`
  }
}

export class DirectoryAccessDeniedError extends Schema.TaggedError<DirectoryAccessDeniedError>()(
  "FileSystem.DirectoryAccessDeniedError",
  {
    directory: AbsolutePath,
    cause: Schema.Defect(),
  },
) {
  override get message() {
    return `Access denied to directory: ${this.directory}`
  }
}

export const Content = Schema.Struct({
  uri: Schema.String,
  name: Schema.String.pipe(Schema.optional),
  content: Schema.String,
  encoding: Schema.Literals(["utf8", "base64"]),
  mime: Schema.String,
}).annotate({ identifier: "FileSystem.Content" })
export type Content = typeof Content.Type

export interface ListInput {
  readonly path?: string
}

export { FindInput, Write }

export const DEFAULT_SEARCH_LIMIT = 100
export const DEFAULT_SEARCH_TIMEOUT_MS = 30_000

export class GlobInput extends Schema.Class<GlobInput>("FileSystem.GlobInput")({
  pattern: Schema.String,
  path: Schema.optionalKey(RelativePath),
  hidden: Schema.optionalKey(Schema.Boolean),
  limit: Schema.optionalKey(PositiveInt),
}) {}

export class GrepInput extends Schema.Class<GrepInput>("FileSystem.GrepInput")({
  pattern: Schema.String,
  path: Schema.optionalKey(RelativePath),
  include: Schema.optionalKey(Schema.String),
  literal: Schema.optionalKey(Schema.Boolean),
  caseSensitive: Schema.optionalKey(Schema.Boolean),
  limit: Schema.optionalKey(PositiveInt),
}) {}

export const Event = FileSystem.Event

export interface File {
  readonly mime: string
  readonly size: number
  readonly mtime: Option.Option<Date>
  readonly stream: (options?: {
    readonly offset?: number
    readonly bytesToRead?: number
  }) => Stream.Stream<Uint8Array, PlatformError.PlatformError>
}

export interface Interface {
  readonly read: (input: ReadInput) => Effect.Effect<File, NotFoundError | UnavailableError>
  /** Fails with `NotFoundError` when the path is missing or is not a directory. */
  readonly list: (input?: ListInput) => Effect.Effect<Entry[], NotFoundError | UnavailableError>
  readonly find: (input: FindInput) => Effect.Effect<Entry[], UnavailableError>
  /** Writes a file at an absolute path or one relative to the location; not confined to it. */
  readonly write: (input: WriteInput) => Effect.Effect<Write, UnavailableError>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/FileSystem") {}

const UNAVAILABLE_MESSAGE = "Filesystem is not available in this environment (no execution plane)"

const mapMissing = <A>(
  effect: Effect.Effect<A, Environment.NotFound | Environment.WrongKind | Environment.Failed>,
  target: RelativePath,
): Effect.Effect<A, NotFoundError> =>
  effect.pipe(
    Effect.catchTags({
      "Environment.NotFound": () => Effect.fail(new NotFoundError({ path: target })),
      "Environment.WrongKind": () => Effect.fail(new NotFoundError({ path: target })),
      "Environment.Failed": Effect.die,
    }),
  )

const toStreamError = (target: string, cause: Environment.NotFound | Environment.WrongKind | Environment.Failed) =>
  PlatformError.systemError({
    _tag:
      cause._tag === "Environment.NotFound"
        ? "NotFound"
        : cause._tag === "Environment.WrongKind"
          ? "BadResource"
          : "Unknown",
    module: "FileSystem",
    method: "stream",
    pathOrDescriptor: target,
    cause,
  })

const baseLayer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const environment = yield* Environment.Service
    const fs = yield* FSUtil.Service
    const location = yield* Location.Service
    const search = yield* FileSystemSearch.Service
    const envPath = environment.path
    // A location with no execution plane cannot serve files; every other environment reports real
    // I/O failures through Environment.Failed, which stays a defect instead of a retryable 503.
    const unavailable = !environment.available

    // Directories outside the server host do not live on the host filesystem,
    // so a host realpath probe at boot would consult the wrong filesystem and
    // block construction when no matching local directory exists. Host
    // placements keep boot realpath canonicalization and symlink containment;
    // remote reads enforce lexical containment while isolation lives at the
    // remote sandbox or worker boundary.
    const root = environment.local
      ? yield* fs.realPath(location.directory).pipe(
          // Linux realpath succeeds on an unreadable directory, so probe readability explicitly.
          Effect.tap((real) => fs.access(real, { readable: true })),
          Effect.catch((cause): Effect.Effect<never, DirectoryNotFoundError | DirectoryAccessDeniedError> => {
            if (cause.reason._tag === "NotFound")
              return Effect.fail(new DirectoryNotFoundError({ directory: location.directory, cause }))
            if (FSUtil.isAccessDenied(cause))
              return Effect.fail(new DirectoryAccessDeniedError({ directory: location.directory, cause }))
            return Effect.die(cause)
          }),
        )
      : location.directory

    return Service.of({
      find: Effect.fn("FileSystem.find")(function* (input) {
        const entries = yield* search.find(input)
        // Both search backends omit ignored files and serve a stale index for a few seconds after a
        // file appears. Resolve an exact relative path on a miss: a path-like query, or a bare name at
        // the project root, which is how the Desktop renderer sends root-level links. Ordinary fuzzy
        // queries simply miss the probe and stay index-only.
        if (path.isAbsolute(input.query)) return entries
        const trimmed = input.query.replace(/\/$/, "")
        const exact = trimmed.startsWith("./") ? trimmed.slice(2) : trimmed
        if (entries.some((entry) => entry.path === exact || entry.path === `${exact}${path.sep}`)) return entries
        const found = yield* resolve(RelativePath.make(exact)).pipe(
          Effect.flatMap((target) => fs.stat(target.real)),
          Effect.map((info) => {
            const type = info.type === "File" ? "file" : info.type === "Directory" ? "directory" : undefined
            if (!type || (input.type && input.type !== type)) return undefined
            return Entry.make({ path: RelativePath.make(exact + (type === "directory" ? path.sep : "")), type })
          }),
          // Best-effort probe: resolve() dies on non-NotFound realPath failures (ENOTDIR through a
          // file, permission errors) and orElseSucceed only catches typed errors, so a path-like
          // query that goes through a file failed the whole find. Swallow every cause instead.
          Effect.catchCause(() => Effect.succeed<Entry | undefined>(undefined)),
        )
        return found ? [found, ...entries].slice(0, input.limit ?? 50) : entries
      }),
      read: Effect.fn("FileSystem.read")(function* (input) {
        if (unavailable) return yield* new UnavailableError({ message: UNAVAILABLE_MESSAGE })
        if (input.path.includes("\u0000")) return yield* new NotFoundError({ path: input.path })
        const absolute = envPath.resolve(location.directory, input.path)
        if (!FSUtil.contains(location.directory, absolute, envPath))
          return yield* new NotFoundError({ path: input.path })
        const realpath = environment.local ? environment.files.realpath : undefined
        const target = realpath ? yield* mapMissing(realpath(absolute), input.path) : absolute
        if (realpath && !FSUtil.contains(root, target, envPath)) return yield* new NotFoundError({ path: input.path })
        // Zero-byte ranged read checks existence, file kind, size, and mtime without transferring file bytes
        // until the caller actually consumes stream().
        const probe = yield* mapMissing(environment.files.read(target, { offset: 0, length: 0 }), input.path)
        return {
          mime: FSUtil.mimeType(target),
          size: probe.info.size,
          mtime: probe.info.mtimeMs > 0 ? Option.some(new Date(probe.info.mtimeMs)) : Option.none(),
          stream: (options) =>
            Environment.stream(environment.files, target, options).pipe(
              Stream.mapError((cause) => toStreamError(target, cause)),
            ),
        } satisfies File
      }),
      list: Effect.fn("FileSystem.list")(function* (input = {}) {
        if (unavailable) return yield* new UnavailableError({ message: UNAVAILABLE_MESSAGE })
        // Navigation can leave the cwd without activating another Location.
        const directory = envPath.resolve(location.directory, input.path ?? ".")
        const items = yield* mapMissing(environment.files.list(directory), RelativePath.make(input.path ?? "."))
        return items
          .flatMap((item) => {
            if (item.type !== "file" && item.type !== "directory") return []
            const absolute = envPath.join(directory, item.name)
            const relative = envPath.relative(location.directory, absolute) || "."
            return [
              Entry.make({
                path: RelativePath.make(relative + (item.type === "directory" ? envPath.sep : "")),
                type: item.type,
              }),
            ]
          })
          .sort((a, b) => (a.type === b.type ? a.path.localeCompare(b.path) : a.type === "directory" ? -1 : 1))
      }),
      // Unlike read, write is not confined to the location so clients can stage files in the
      // environment's temp directory (e.g. /tmp) for tools to reference.
      write: Effect.fn("FileSystem.write")(function* (input) {
        if (unavailable) return yield* new UnavailableError({ message: UNAVAILABLE_MESSAGE })
        const target = envPath.resolve(location.directory, input.path)
        yield* environment.files.write(target, input.data).pipe(Effect.orDie)
        return Write.make({ path: AbsolutePath.make(target) })
      }),
    })
  }),
)

export const node = makeLocationNode({
  service: Service,
  layer: baseLayer,
  deps: [Environment.node, FSUtil.node, Location.node, FileSystemSearch.node],
})
