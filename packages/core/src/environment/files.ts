import {
  type DirEntry,
  Failed,
  type FileError,
  type FileInfo,
  FileType,
  NotFound,
  WrongKind,
} from "@opencode/schema/environment"
import { Effect, Option, Stream } from "effect"

export { type DirEntry, Failed, type FileError, type FileInfo, FileType, NotFound, WrongKind }

/** Whether the operating system refused access to the path; Windows reports ACL denials as EPERM. */
export const isAccessDenied = ({ cause }: Failed) =>
  cause !== null && typeof cause === "object" && "code" in cause && (cause.code === "EPERM" || cause.code === "EACCES")

export const isValidReadRange = (range: { readonly offset: number; readonly length: number }) =>
  Number.isSafeInteger(range.offset) && range.offset >= 0 && Number.isSafeInteger(range.length) && range.length >= 0

export interface FilesImpl {
  /**
   * Content operations (`read`, `list`) follow final symlinks; metadata operations (`stat` and entry
   * tags returned by `list`) do not. `info` describes the target file whose bytes are returned.
   * The process-backed default caps collected output at 64 MiB; larger whole-file reads fail with
   * `Failed`, so callers must use ranges for larger files.
   */
  readonly read: (
    path: string,
    range?: { readonly offset: number; readonly length: number },
  ) => Effect.Effect<{ readonly info: FileInfo; readonly bytes: Uint8Array }, NotFound | WrongKind | Failed>
  readonly write: (path: string, bytes: Uint8Array) => Effect.Effect<void, Failed>
  /** Describes the path entry itself, so a final symlink is reported as `symlink` rather than followed. */
  readonly stat: (path: string) => Effect.Effect<FileInfo, NotFound | Failed>
  /** Follows a final symlink to the listed directory while preserving each returned entry's own type. */
  readonly list: (path: string) => Effect.Effect<ReadonlyArray<DirEntry>, NotFound | WrongKind | Failed>
  readonly remove: (path: string) => Effect.Effect<void, Failed>
  readonly move: (from: string, to: string) => Effect.Effect<void, NotFound | Failed>
  readonly mkdir: (path: string) => Effect.Effect<void, Failed>
  /** Adds bytes to the end of a file, creating it when missing. */
  readonly append: (path: string, bytes: Uint8Array) => Effect.Effect<void, Failed>
}

export interface Files extends FilesImpl {
  /**
   * Canonicalizes symlinks when the backend enforces host symlink containment (currently `makeLocalDriver`).
   * Remote environments enforce isolation at the sandbox or worker boundary instead.
   */
  readonly realpath?: (path: string) => Effect.Effect<string, NotFound | Failed>
  /** Reads the text of a symlink as written, on the backends that have `realpath`. */
  readonly readlink?: (path: string) => Effect.Effect<string, NotFound | Failed>
  /**
   * Streams bytes over one open handle when the backend supports it (currently `makeLocalDriver`).
   * Callers fall back to chunked `read` pagination when absent.
   */
  readonly stream?: (path: string, options?: StreamOptions) => Stream.Stream<Uint8Array, NotFound | WrongKind | Failed>
  /**
   * Atomically writes `chunks` to `path` through a private sibling temporary file, preserving an existing regular
   * file's mode when replacing it (currently `makeLocalDriver`).
   */
  readonly writeStream?: <E>(path: string, chunks: Stream.Stream<Uint8Array, E>) => Effect.Effect<void, E | Failed>
}

/**
 * Derives a follow-stat kind from the lstat-like Files contract. A dangling
 * symlink fails with `NotFound`.
 */
export const typeFollowing = (files: Files, path: string) =>
  files.stat(path).pipe(
    Effect.flatMap((info) =>
      info.type === "symlink"
        ? files.read(path, { offset: 0, length: 0 }).pipe(
            Effect.map((result) => result.info.type),
            Effect.catchTag("Environment.WrongKind", (error) => Effect.succeed(error.actual)),
          )
        : Effect.succeed(info.type),
    ),
  )

/** Follows a final symlink, so a dangling symlink does not exist. */
export const exists = (files: Files, path: string) =>
  typeFollowing(files, path).pipe(
    Effect.as(true),
    Effect.catchTag("Environment.NotFound", () => Effect.succeed(false)),
  )

export interface StreamOptions {
  readonly offset?: number
  readonly bytesToRead?: number
}

const REMOTE_CHUNK_BYTES = 4 * 1024 * 1024

export const paginate = <E>(
  options: StreamOptions | undefined,
  chunkBytes: number | (() => number),
  read: (offset: number, length: number) => Effect.Effect<Uint8Array, E>,
): Stream.Stream<Uint8Array, E> => {
  const start = Math.max(0, options?.offset ?? 0)
  const end = options?.bytesToRead === undefined ? Infinity : start + Math.max(0, options.bytesToRead)
  if (end <= start) return Stream.empty
  return Stream.paginate(start, (offset) => {
    const size = typeof chunkBytes === "function" ? chunkBytes() : chunkBytes
    const length = Math.min(size, end - offset)
    return Effect.map(read(offset, length), (bytes) => {
      const next = offset + bytes.length
      const done = bytes.length < length || next >= end
      return [bytes.length > 0 ? [bytes] : [], done ? Option.none() : Option.some(next)] as const
    })
  })
}

const FIRST_CHUNK_BYTES = 256 * 1024
const READS_AHEAD = 3

/**
 * Like `paginate`, for a backend whose reads cross a link: the first read is small and goes alone, so the first bytes
 * go out after one round trip instead of sharing the link with the reads behind it. Each next read doubles up to
 * `REMOTE_CHUNK_BYTES`, with up to `READS_AHEAD` in flight at once, emitted in order, so the link stays busy without
 * reading further ahead of a slow consumer. Ends at the first short read; reads still in flight then are interrupted.
 * With `inFlight`, reads are halved until `READS_AHEAD` of them fit in that many bytes. When `chunkBytes` is
 * provided, each generated read is also capped dynamically (for example if a direct link fails over to a relay).
 */
export const readAhead = <E>(
  options: StreamOptions | undefined,
  read: (offset: number, length: number) => Effect.Effect<Uint8Array, E>,
  inFlight = Infinity,
  chunkBytes: number | (() => number) = REMOTE_CHUNK_BYTES,
): Stream.Stream<Uint8Array, E> =>
  Stream.suspend(() => {
    const start = Math.max(0, options?.offset ?? 0)
    const end = options?.bytesToRead === undefined ? Infinity : start + Math.max(0, options.bytesToRead)
    if (end <= start) return Stream.empty
    let largest = REMOTE_CHUNK_BYTES
    while (largest > 1 && largest * READS_AHEAD > inFlight) largest /= 2
    const cap = () => Math.min(largest, typeof chunkBytes === "function" ? chunkBytes() : chunkBytes)
    const first = Math.min(FIRST_CHUNK_BYTES, cap(), end - start)
    const rest = function* () {
      let offset = start + first
      let size = Math.min(FIRST_CHUNK_BYTES * 2, largest)
      while (offset < end) {
        const length = Math.min(size, cap(), end - offset)
        yield { offset, length }
        offset += length
        size = Math.min(size * 2, largest)
      }
    }
    const reads = (ranges: Iterable<{ offset: number; length: number }>, concurrency: number) =>
      Stream.fromIterable(ranges, { chunkSize: 1 }).pipe(
        Stream.mapEffect(
          (range) =>
            Effect.map(read(range.offset, range.length), (bytes) => ({ bytes, short: bytes.length < range.length })),
          { concurrency },
        ),
      )
    return reads([{ offset: start, length: first }], 1).pipe(
      Stream.concat(reads(rest(), READS_AHEAD)),
      Stream.takeUntil((chunk) => chunk.short),
      Stream.map((chunk) => chunk.bytes),
      Stream.filter((bytes) => bytes.length > 0),
    )
  })

/** Streams a file using the backend's native handle stream when available, or chunked `read` pagination otherwise. */
export const stream = (
  files: Files,
  path: string,
  options?: StreamOptions,
): Stream.Stream<Uint8Array, NotFound | WrongKind | Failed> =>
  files.stream
    ? files.stream(path, options)
    : paginate(options, REMOTE_CHUNK_BYTES, (offset, length) =>
        Effect.map(files.read(path, { offset, length }), (result) => result.bytes),
      )

export * as EnvironmentFiles from "./files.js"
