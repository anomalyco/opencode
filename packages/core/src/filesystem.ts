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

export class AccessDeniedError extends Schema.TaggedError<AccessDeniedError>()("FileSystem.AccessDeniedError", {
  path: RelativePath,
}) {
  override get message() {
    return `Access denied: ${this.path}`
  }
}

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
  readonly read: (input: ReadInput) => Effect.Effect<File, NotFoundError | AccessDeniedError | UnavailableError>
  /** Fails with `NotFoundError` when the path is missing or is not a directory. */
  readonly list: (input?: ListInput) => Effect.Effect<Entry[], NotFoundError | AccessDeniedError | UnavailableError>
  readonly find: (input: FindInput) => Effect.Effect<Entry[], UnavailableError>
  /** Writes a file at an absolute path or one relative to the location; not confined to it. */
  readonly write: (input: WriteInput) => Effect.Effect<Write, UnavailableError>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/FileSystem") {}

const UNAVAILABLE_MESSAGE = "Filesystem is not available in this environment (no execution plane)"

const mapFileErrors = <A>(
  effect: Effect.Effect<A, Environment.NotFound | Environment.WrongKind | Environment.Failed>,
  target: RelativePath,
): Effect.Effect<A, NotFoundError | AccessDeniedError> =>
  effect.pipe(
    Effect.catchTags({
      "Environment.NotFound": () => Effect.fail(new NotFoundError({ path: target })),
      "Environment.WrongKind": () => Effect.fail(new NotFoundError({ path: target })),
      "Environment.Failed": (error) =>
        Environment.isAccessDenied(error) ? Effect.fail(new AccessDeniedError({ path: target })) : Effect.die(error),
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

/** Canonicalizes a local directory and checks readability, classifying missing and unreadable paths. */
export const verifyDirectory = (
  fs: FSUtil.Interface,
  directory: AbsolutePath,
): Effect.Effect<string, DirectoryNotFoundError | DirectoryAccessDeniedError> =>
  fs.realPath(directory).pipe(
    // Linux realpath succeeds on an unreadable directory, so probe readability explicitly.
    Effect.tap((real) => fs.access(real, { readable: true })),
    Effect.catchReason(
      "PlatformError",
      "NotFound",
      (_, cause) => Effect.fail(new DirectoryNotFoundError({ directory, cause })),
      (_, cause) =>
        FSUtil.isAccessDenied(cause)
          ? Effect.fail(new DirectoryAccessDeniedError({ directory, cause }))
          : Effect.die(cause),
    ),
  )

const baseLayer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const environment = yield* Environment.Service
    const fs = yield* FSUtil.Service
    const location = yield* Location.Service
    const search = yield* FileSystemSearch.Service
    const envPath = environment.path
    // A location with no execution plane cannot serve files; every other environment reports real
    // I/O failures through Environment.Failed, which stays a defect (unless access was denied) instead
    // of a retryable 503.
    const unavailable = !environment.available

    // Directories outside the server host do not live on the host filesystem,
    // so a host realpath probe at boot would consult the wrong filesystem and
    // block construction when no matching local directory exists. Host
    // placements keep boot realpath canonicalization and symlink containment;
    // remote reads enforce lexical containment while isolation lives at the
    // remote sandbox or worker boundary.
    const root = environment.local ? yield* verifyDirectory(fs, location.directory) : location.directory

    return Service.of({
      find: (input) =>
        unavailable ? Effect.fail(new UnavailableError({ message: UNAVAILABLE_MESSAGE })) : search.find(input),
      read: Effect.fn("FileSystem.read")(function* (input) {
        if (unavailable) return yield* new UnavailableError({ message: UNAVAILABLE_MESSAGE })
        if (input.path.includes("\u0000")) return yield* new NotFoundError({ path: input.path })
        const absolute = envPath.resolve(location.directory, input.path)
        if (!FSUtil.contains(location.directory, absolute, envPath))
          return yield* new NotFoundError({ path: input.path })
        const realpath = environment.local ? environment.files.realpath : undefined
        const target = realpath ? yield* mapFileErrors(realpath(absolute), input.path) : absolute
        if (realpath && !FSUtil.contains(root, target, envPath)) return yield* new NotFoundError({ path: input.path })
        // Zero-byte ranged read checks existence, file kind, size, and mtime without transferring file bytes
        // until the caller actually consumes stream().
        const probe = yield* mapFileErrors(environment.files.read(target, { offset: 0, length: 0 }), input.path)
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
        const items = yield* mapFileErrors(environment.files.list(directory), RelativePath.make(input.path ?? "."))
        // Environment.files.list keeps each entry's own type; a zero-byte read follows a symlink in one
        // round trip (without opening the file locally). Dangling, looping, or unreadable targets are
        // omitted so one bad link does not fail the whole directory listing.
        const resolved = yield* Effect.forEach(
          items,
          (item) => {
            if (item.type !== "symlink") return Effect.succeed(item)
            return environment.files.read(envPath.join(directory, item.name), { offset: 0, length: 0 }).pipe(
              Effect.map((result) => ({ name: item.name, type: result.info.type })),
              Effect.catchTag("Environment.WrongKind", (error) =>
                Effect.succeed({ name: item.name, type: error.actual }),
              ),
              Effect.catchIf(
                (error) => error._tag === "Environment.NotFound" || !error.transient,
                () => Effect.succeed(undefined),
              ),
              Effect.orDie,
            )
          },
          { concurrency: 8 },
        )
        return resolved
          .flatMap((item) => {
            if (!item || (item.type !== "file" && item.type !== "directory")) return []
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
