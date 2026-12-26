import { randomUUID } from "node:crypto"
import fs from "node:fs/promises"
import path from "node:path"
import { Effect, Stream } from "effect"
import type { ChildProcessSpawner } from "effect/process/ChildProcessSpawner"
import type { Driver } from "./driver.js"
import {
  Failed,
  isValidReadRange,
  NotFound,
  paginate,
  WrongKind,
  type FileInfo,
  type Files,
  type FileType,
} from "./files.js"

const STREAM_CHUNK_BYTES = 64 * 1024

/**
 * The host filesystem binding. Deliberately raw node:fs rather than effect's
 * FileSystem service or FSUtil: the contract needs lstat semantics (stat
 * reports "symlink"), and effect's node FileSystem stat always follows
 * symlinks. Nothing above the environment seam touches node:fs.
 */
export const localFiles: Files = {
  read: (value, range) =>
    Effect.gen(function* () {
      if (range !== undefined && !isValidReadRange(range)) {
        return yield* new Failed({ path: value, cause: new Error("Invalid read range") })
      }
      const info = yield* stat(value, true)
      if (info.type !== "file") return yield* new WrongKind({ path: value, actual: info.type })
      if (range === undefined) {
        const bytes = yield* attempt(value, () => fs.readFile(value), true)
        return { info, bytes }
      }
      // Zero-size entries may be procfs/sysfs pseudo-files whose contents only materialize on read.
      const limit =
        info.size > 0
          ? Math.max(0, Math.min(range.length, info.size - range.offset))
          : Math.min(range.length, Number.MAX_SAFE_INTEGER - range.offset)
      if (limit === 0) return { info, bytes: new Uint8Array(0) }
      const bytes = yield* attempt(
        value,
        async () => {
          const handle = await fs.open(value, "r")
          try {
            return info.size > 0
              ? await readRange(handle, range.offset, limit)
              : await readUnknownRange(handle, range.offset, limit)
          } finally {
            await handle.close()
          }
        },
        true,
      )
      return { info, bytes }
    }),
  stat: (value) => stat(value, false),
  list: (value) =>
    Effect.gen(function* () {
      const info = yield* stat(value, true)
      if (info.type !== "directory") return yield* new WrongKind({ path: value, actual: info.type })
      const entries = yield* attempt(value, () => fs.readdir(value, { withFileTypes: true }), true)
      return entries.map((entry) => ({ name: entry.name, type: fileType(entry) }))
    }),
  write: (value, bytes) => attempt(value, () => writeLocal(value, bytes)),
  remove: (value) => attempt(value, () => fs.rm(value, { recursive: true, force: true })),
  move: (from, to) =>
    Effect.gen(function* () {
      yield* stat(from, false)
      const destination = yield* stat(to, false).pipe(
        Effect.map((info) => (info.type === "directory" ? path.join(to, path.basename(from)) : to)),
        Effect.catchIf(
          (error) => error instanceof NotFound,
          () => Effect.succeed(to),
        ),
      )
      yield* attempt(from, () => fs.rename(from, destination))
    }),
  mkdir: (value) => attempt(value, () => mkdir(value)),
  append: (value, bytes) => attempt(value, () => fs.appendFile(value, bytes)),
  realpath: (value) => attempt(value, () => fs.realpath(value), true),
  stream: (value, options) =>
    options?.bytesToRead !== undefined && options.bytesToRead <= 0
      ? Stream.empty
      : Stream.unwrap(
          Effect.map(
            Effect.acquireRelease(
              attempt(value, () => fs.open(value, "r"), true),
              (handle) => Effect.tryPromise(() => handle.close()).pipe(Effect.ignore),
            ),
            (handle) =>
              paginate(options, STREAM_CHUNK_BYTES, (offset, length) =>
                attempt(value, () => readRange(handle, offset, length), true),
              ),
          ),
        ),
  writeStream: (value, chunks) =>
    Effect.gen(function* () {
      const temporary = path.join(path.dirname(value), `.opencode-copy-${randomUUID()}.tmp`)
      let moved = false
      yield* Effect.scoped(
        Effect.gen(function* () {
          // Stage replacements privately (0600) so restricted files never briefly widen; new files use default umask.
          const handle = yield* Effect.acquireRelease(
            Effect.uninterruptible(
              attempt(temporary, async () => {
                const initial = await fs.lstat(value).catch(() => undefined)
                return fs.open(temporary, "wx", initial?.isFile() ? 0o600 : 0o666)
              }),
            ),
            (file) => closeStagedFile(file, temporary, moved),
          )
          yield* Stream.runForEach(chunks, (bytes) =>
            bytes.length === 0
              ? Effect.void
              : Effect.uninterruptible(attempt(temporary, () => writeAll(handle, bytes))),
          )
          yield* Effect.uninterruptible(
            attempt(value, async () => {
              const existing = await fs.lstat(value).catch(() => undefined)
              // Permission bits only: a replaced file's setuid, setgid and sticky bits are never carried over.
              if (existing?.isFile() && process.platform !== "win32") await handle.chmod(existing.mode & 0o777)
              await handle.close()
              await fs.rename(temporary, value)
              moved = true
            }),
          )
        }),
      )
    }),
}

export const makeLocalDriver = (spawner: ChildProcessSpawner["Service"]): Driver => ({
  spawner,
  overrides: localFiles,
})

/**
 * Closes a staged replacement's handle and removes its temporary file unless it was moved into place. A close that fails,
 * which `Effect.promise` would turn into a defect `Effect.ignore` cannot catch, still removes the file.
 */
export const closeStagedFile = (file: Pick<fs.FileHandle, "close">, temporary: string, moved: boolean) =>
  Effect.tryPromise(() => file.close()).pipe(
    Effect.ignore,
    Effect.ensuring(
      moved ? Effect.void : Effect.tryPromise(() => fs.rm(temporary, { force: true })).pipe(Effect.ignore),
    ),
  )

const writeLocal = async (value: string, bytes: Uint8Array): Promise<void> => {
  // Stat before opening so FIFOs and devices are never opened O_RDWR and closed, which sends a spurious EOF to a
  // waiting FIFO reader and can block the subsequent O_WRONLY open.
  const existing = await fs.stat(value).catch((cause: unknown) => {
    if (errorCode(cause) === "ENOENT") return undefined
    throw cause
  })
  if (existing === undefined) return writeNew(value, bytes)
  if (!existing.isFile()) return fs.writeFile(value, bytes)

  // Overwrite in place without O_TRUNC so the inode, links and mode stay put, and truncate only once every byte
  // is written. A failed write (e.g. ENOSPC) restores the original size and overwritten prefix instead of leaving
  // a cut-off file.
  const handle = await fs.open(value, fs.constants.O_RDWR).catch((cause: unknown) => {
    const code = errorCode(cause)
    if (code === "ENOENT") return "missing" as const
    // A write-only file cannot be opened for reading: overwrite it as before, without rollback.
    if (code === "EACCES" || code === "EPERM") return "denied" as const
    throw cause
  })
  if (handle === "missing") return writeNew(value, bytes)
  if (handle === "denied") return fs.writeFile(value, bytes)

  let closed = false
  try {
    const info = await handle.stat()
    if (!info.isFile()) {
      closed = true
      await handle.close()
      return fs.writeFile(value, bytes)
    }
    const previous = await readRange(handle, 0, Math.min(info.size, bytes.length))
    let written = 0
    const restore = async (cause: unknown): Promise<never> => {
      if (written === 0) throw cause
      // Truncate first to release any blocks allocated past the original size before rewriting the prefix.
      const restoreError = await (written > info.size ? handle.truncate(info.size) : Promise.resolve())
        .then(() => writeAll(handle, previous.subarray(0, Math.min(previous.length, written)), 0))
        .then(
          () => undefined,
          (error: unknown) => error,
        )
      if (restoreError === undefined) throw cause
      const detail = cause instanceof Error ? cause.message : String(cause)
      const restoreDetail = restoreError instanceof Error ? restoreError.message : String(restoreError)
      const wrapped = new Error(`${detail} (failed to restore original file: ${restoreDetail})`, { cause })
      const code = errorCode(cause)
      if (typeof code === "string") Object.assign(wrapped, { code })
      throw wrapped
    }
    await writeAll(handle, bytes, 0, (count) => {
      written = count
    }).catch(restore)
    if (bytes.length < info.size) await handle.truncate(bytes.length).catch(restore)
  } finally {
    if (!closed) await handle.close()
  }
}

const writeNew = async (value: string, bytes: Uint8Array): Promise<void> => {
  const flags = fs.constants.O_WRONLY | fs.constants.O_CREAT | fs.constants.O_EXCL
  const openExclusive = () =>
    fs.open(value, flags).catch((cause: unknown) => {
      // A dangling symlink or concurrent creator yields EEXIST; fall back to plain writeFile.
      if (errorCode(cause) === "EEXIST") return undefined
      throw cause
    })
  const handle = await openExclusive().catch(async (cause: unknown) => {
    if (errorCode(cause) !== "ENOENT") throw cause
    await mkdir(path.dirname(value))
    return openExclusive()
  })
  if (handle === undefined) return fs.writeFile(value, bytes)
  await writeAll(handle, bytes).catch(async (cause: unknown) => {
    await handle.close().catch(() => undefined)
    await fs.rm(value, { force: true }).catch(() => undefined)
    throw cause
  })
  await handle.close()
}

const writeAll = async (
  handle: fs.FileHandle,
  bytes: Uint8Array,
  position?: number,
  onWritten?: (total: number) => void,
) => {
  let offset = 0
  while (offset < bytes.length) {
    const written = await handle.write(
      bytes,
      offset,
      bytes.length - offset,
      position === undefined ? null : position + offset,
    )
    if (written.bytesWritten === 0) throw new Error("Short write")
    offset += written.bytesWritten
    onWritten?.(offset)
  }
}

const readRange = async (handle: fs.FileHandle, offset: number, length: number) => {
  if (length <= 0) return new Uint8Array(0)
  const buffer = new Uint8Array(length)
  let read = 0
  while (read < length) {
    const chunk = await handle.read(buffer, read, length - read, offset + read)
    if (chunk.bytesRead === 0) break
    read += chunk.bytesRead
  }
  return read === length ? buffer : buffer.subarray(0, read)
}

const readUnknownRange = async (handle: fs.FileHandle, offset: number, length: number) => {
  const chunks: Uint8Array[] = []
  let total = 0
  while (total < length) {
    const size = Math.min(STREAM_CHUNK_BYTES, length - total)
    const scratch = new Uint8Array(size)
    const chunk = await handle.read(scratch, 0, size, offset + total)
    if (chunk.bytesRead === 0) break
    chunks.push(chunk.bytesRead === size ? scratch : scratch.slice(0, chunk.bytesRead))
    total += chunk.bytesRead
  }
  if (chunks.length <= 1) return chunks[0] ?? new Uint8Array(0)
  const buffer = new Uint8Array(total)
  let pos = 0
  for (const chunk of chunks) {
    buffer.set(chunk, pos)
    pos += chunk.byteLength
  }
  return buffer
}

const stat = (value: string, follow: boolean) =>
  attempt(value, () => (follow ? fs.stat(value) : fs.lstat(value)), true).pipe(
    Effect.map((stats): FileInfo => ({ type: fileType(stats), size: stats.size, mtimeMs: stats.mtimeMs })),
  )

const fileType = (entry: { isFile(): boolean; isDirectory(): boolean; isSymbolicLink(): boolean }): FileType => {
  if (entry.isFile()) return "file"
  if (entry.isDirectory()) return "directory"
  if (entry.isSymbolicLink()) return "symlink"
  return "other"
}

function attempt<A>(value: string, run: () => Promise<A>): Effect.Effect<A, Failed>
function attempt<A>(value: string, run: () => Promise<A>, missing: true): Effect.Effect<A, NotFound | Failed>
function attempt<A>(value: string, run: () => Promise<A>, missing = false) {
  return Effect.tryPromise({
    try: run,
    catch: (cause) =>
      missing && isMissing(cause) ? new NotFound({ path: value }) : new Failed({ path: value, cause }),
  })
}

const mkdir = (value: string): Promise<void> =>
  fs.mkdir(value, { recursive: true }).then(
    () => undefined,
    async (cause: unknown) => {
      const code = errorCode(cause)
      // Bun on Windows can throw EEXIST in recursive mode (oven-sh/bun#21901), and
      // CreateDirectoryW returns ERROR_ACCESS_DENIED (EPERM) on existing volume roots.
      if (code !== "EEXIST" && code !== "EPERM" && code !== "EACCES") throw cause
      const existing = await fs.stat(value).catch(() => undefined)
      if (!existing?.isDirectory()) throw cause
    },
  )

const errorCode = (cause: unknown) =>
  cause !== null && typeof cause === "object" && "code" in cause ? cause.code : undefined

const isMissing = (cause: unknown) => {
  const code = errorCode(cause)
  return code === "ENOENT" || code === "ENOTDIR"
}
