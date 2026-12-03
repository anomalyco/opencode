export * as ShellCapture from "./capture.js"

import path from "path"
import { createWriteStream, type WriteStream } from "node:fs"
import { type FileHandle, open, stat, unlink } from "node:fs/promises"
import { Duration, Effect, Fiber, Latch, Result, Semaphore } from "effect"
import type { Shell } from "@opencode/schema/shell"
import type { Environment } from "../environment/index.js"
import { Machine } from "../machine/index.js"
import { Link } from "../machine/link.js"

export const OUTPUT_FILE_PATTERN = /^sh_[0-9a-f]{12}.*\.out$/
// Bounded per-command in-memory tail and remote flush chunk size (keeps remote builds O(1) RAM on workerd).
const REMOTE_CHUNK_BYTES = 128 * 1024
const REMOTE_FLUSH_DELAY = Duration.seconds(1)
const REMOTE_SWEEP_LIMIT = 250
const REMOTE_SWEEP_TIMEOUT = Duration.seconds(10)
const REMOTE_READ_RETRY_DELAYS = [
  Duration.millis(100),
  Duration.millis(200),
  Duration.millis(400),
  Duration.millis(800),
]
// Keep single-call result and range reads within opencode-worker's link message cap (~96 MiB raw before base64)
// and workerd's 128 MiB isolate heap.
export const MAX_RESULT_BYTES = 64 * 1024 * 1024
const MAX_REMOTE_READ_BYTES = MAX_RESULT_BYTES + 3

export type OutputSlice = {
  readonly bytes: Buffer
  readonly size: number
  readonly unreadable?: boolean
}

export type OutputStore = {
  readonly knownSize?: () => number | undefined
  readonly size: () => Effect.Effect<number>
  readonly read: (start: number, length: number) => Effect.Effect<Buffer>
  readonly slice: (start: number, length: number) => Effect.Effect<OutputSlice>
  readonly newlines: () => number | undefined
  readonly error: () => string | undefined
  readonly ensureFile: () => Effect.Effect<void>
  readonly removeFile: () => Effect.Effect<void>
}

export const remoteStoragePath = Effect.fnUntraced(function* (
  target: Environment.Interface,
  cwd: string,
  projectID: string,
  id: Shell.ID,
) {
  const home = target.home ? yield* target.home.pipe(Effect.orElseSucceed(() => undefined)) : undefined
  if (target.path === path.win32) {
    if (home) return path.win32.join(home, "AppData", "Local", "Temp", "opencode-shell", `${id}.out`)
    const root = path.win32.parse(cwd).root
    return path.win32.join(root.length > 2 ? root : "C:\\", `opencode-shell-${projectID}`, `${id}.out`)
  }
  return home && home !== "/"
    ? path.posix.join(home, ".cache", "opencode", "shell", `${id}.out`)
    : `/tmp/opencode-shell-${projectID}/${id}.out`
})

export const sweepRemoteOutputDir = (
  target: Environment.Interface,
  dir: string,
  keepNames: ReadonlySet<string>,
  retention: Duration.Duration,
) =>
  Effect.gen(function* () {
    const entries = yield* target.files.list(dir).pipe(Effect.orElseSucceed(() => []))
    const candidates = entries
      .filter((entry) => entry.type === "file" && OUTPUT_FILE_PATTERN.test(entry.name) && !keepNames.has(entry.name))
      .map((entry) => entry.name)
      .toSorted((a, b) => a.localeCompare(b))
      .slice(0, REMOTE_SWEEP_LIMIT)
    const cutoff = Date.now() - Duration.toMillis(retention)
    yield* Effect.forEach(
      candidates,
      (name) =>
        Effect.gen(function* () {
          const file = target.path.join(dir, name)
          const info = yield* target.files.stat(file).pipe(Effect.orElseSucceed(() => undefined))
          if (!info || info.type !== "file" || info.mtimeMs >= cutoff) return
          yield* target.files.remove(file).pipe(Effect.ignore)
        }),
      { concurrency: 4, discard: true },
    )
  }).pipe(Effect.timeoutOption(REMOTE_SWEEP_TIMEOUT), Effect.ignore, Effect.asVoid)

export const localFileSize = (file: string) =>
  Effect.promise(() =>
    stat(file).then(
      (s) => s.size,
      () => 0,
    ),
  )

export const removeLocalFile = (file: string) => Effect.promise(() => unlink(file).catch(() => {}))

const readHandle = async (handle: FileHandle, start: number, count: number) => {
  const buffer = Buffer.alloc(count)
  let offset = 0
  while (offset < count) {
    const chunk = await handle.read(buffer, offset, count - offset, start + offset)
    if (chunk.bytesRead === 0) break
    offset += chunk.bytesRead
  }
  return buffer.subarray(0, offset)
}

const withLocalFile = <A>(file: string, fallback: () => A, use: (handle: FileHandle) => Promise<A>) =>
  Effect.acquireUseRelease(
    Effect.tryPromise(() => open(file, "r")),
    (handle) => Effect.tryPromise(() => use(handle)),
    (handle) => Effect.promise(() => handle.close().catch(() => {})),
  ).pipe(Effect.orElseSucceed(fallback))

export const readLocalRange = (file: string, start: number, length: number) =>
  length <= 0
    ? Effect.succeed(Buffer.alloc(0))
    : withLocalFile(
        file,
        () => Buffer.alloc(0),
        (handle) => readHandle(handle, start, length),
      )

export const sliceLocalRange = (file: string, start: number, length: number): Effect.Effect<OutputSlice> =>
  withLocalFile<OutputSlice>(
    file,
    () => ({ bytes: Buffer.alloc(0), size: 0, unreadable: true }),
    async (handle) => {
      const info = await handle.stat()
      const count = Math.max(0, Math.min(length, info.size - start))
      if (count === 0) return { bytes: Buffer.alloc(0), size: info.size }
      const bytes = await readHandle(handle, start, count)
      return { bytes, size: Math.max(info.size, start + bytes.length) }
    },
  )

const isTransientFileFailure = (error: Environment.NotFound | Environment.WrongKind | Environment.Failed) => {
  if (error._tag !== "Environment.Failed") return false
  const cause = error.cause
  if (cause instanceof Machine.Unknown || cause instanceof Link.Closed) return true
  if (cause instanceof Machine.NotSent) return cause.offline._tag === "Disconnected"
  return false
}

const describeFileError = (error: Environment.NotFound | Environment.WrongKind | Environment.Failed) => {
  if (error._tag === "Environment.NotFound") return "output file not found"
  if (error._tag === "Environment.WrongKind") return "output path is not a file"
  const cause = error.cause
  const detail = cause instanceof Error ? cause.message : String(cause ?? error.message)
  return detail || "failed to read output file"
}

export const createRemoteFileStore = (options: {
  readonly target: Environment.Interface
  readonly storagePath: string
  readonly hasExited: () => boolean
  readonly finalBytes: () => number | undefined
  readonly newlines: () => number | undefined
  readonly writeError: () => string | undefined
}): OutputStore => {
  let removed = false
  let lastSize = 0
  let readError: string | undefined
  const removedLatch = Latch.makeUnsafe()

  const shouldRetry = () => {
    const final = options.finalBytes()
    return !removed && ((final !== undefined && final > 0) || (final === undefined && options.hasExited()))
  }

  const recordFailure = (failure: Environment.NotFound | Environment.WrongKind | Environment.Failed) => {
    const final = options.finalBytes()
    if (final === 0 || (final === undefined && options.hasExited() && failure._tag === "Environment.NotFound")) {
      readError = undefined
      return
    }
    readError = describeFileError(failure)
  }

  const runRead = <A>(
    op: Effect.Effect<A, Environment.NotFound | Environment.WrongKind | Environment.Failed>,
  ): Effect.Effect<Result.Result<A, Environment.NotFound | Environment.WrongKind | Environment.Failed>> =>
    Effect.gen(function* () {
      let attempt = 0
      while (true) {
        const result = yield* Effect.result(op)
        if (Result.isSuccess(result)) return result
        if (!shouldRetry() || !isTransientFileFailure(result.failure) || attempt >= REMOTE_READ_RETRY_DELAYS.length) {
          return result
        }
        const delay = REMOTE_READ_RETRY_DELAYS[attempt++]!
        yield* Effect.sleep(delay).pipe(Effect.raceFirst(removedLatch.await))
        if (removed) return result
      }
    })

  const slice = (start: number, length: number): Effect.Effect<OutputSlice> =>
    Effect.gen(function* () {
      const final = options.finalBytes()
      if (removed) return { bytes: Buffer.alloc(0), size: 0, unreadable: true }
      if (final !== undefined && (final === 0 || start >= final || length <= 0)) {
        return { bytes: Buffer.alloc(0), size: final }
      }
      const bounded = Math.max(
        0,
        Math.min(MAX_REMOTE_READ_BYTES, final === undefined ? length : Math.min(length, final - start)),
      )
      const result = yield* runRead(options.target.files.read(options.storagePath, { offset: start, length: bounded }))
      if (Result.isSuccess(result)) {
        readError = undefined
        const bytes = Buffer.from(result.success.bytes)
        const actual =
          bytes.length === 0 ? result.success.info.size : Math.max(result.success.info.size, start + bytes.length)
        const size = final === undefined ? actual : Math.min(final, actual)
        lastSize = size
        return { bytes, size }
      }
      recordFailure(result.failure)
      if (!isTransientFileFailure(result.failure)) {
        lastSize = 0
        return { bytes: Buffer.alloc(0), size: final ?? 0, unreadable: true }
      }
      return { bytes: Buffer.alloc(0), size: final ?? lastSize, unreadable: true }
    })

  return {
    knownSize: () => options.finalBytes(),
    size: () =>
      Effect.gen(function* () {
        const final = options.finalBytes()
        if (final !== undefined) return final
        if (removed) return 0
        const result = yield* runRead(options.target.files.stat(options.storagePath))
        if (Result.isSuccess(result)) {
          readError = undefined
          lastSize = result.success.size
          return result.success.size
        }
        recordFailure(result.failure)
        if (!isTransientFileFailure(result.failure)) lastSize = 0
        return lastSize
      }),
    read: (start: number, length: number) =>
      length <= 0 ? Effect.succeed(Buffer.alloc(0)) : slice(start, length).pipe(Effect.map((res) => res.bytes)),
    slice,
    newlines: () => options.newlines(),
    error: () => options.writeError() ?? (options.finalBytes() === 0 ? undefined : readError),
    ensureFile: () => Effect.void,
    removeFile: () =>
      Effect.gen(function* () {
        removed = true
        yield* removedLatch.open
        yield* options.target.files.remove(options.storagePath).pipe(Effect.ignore)
      }),
  }
}

const closeStream = (stream: WriteStream) =>
  Effect.promise(
    () =>
      new Promise<void>((resolve) => {
        if (stream.destroyed || stream.closed) return resolve()
        const done = () => {
          stream.off("close", done)
          stream.off("error", done)
          resolve()
        }
        stream.once("close", done)
        stream.once("error", done)
        if (!stream.writableEnded) stream.end()
      }),
  )

// Captures spawned command output. Local environments stream straight to host disk; remote environments keep a
// bounded sliding tail (O(1) RAM) and spill to target.files in bounded chunks or on demand.
export const createCapture = Effect.fnUntraced(function* (
  target: Environment.Interface,
  storagePath: string,
  runFork: <A, E>(effect: Effect.Effect<A, E>) => Fiber.Fiber<A, E>,
  onFirstRemoteSpill: (target: Environment.Interface, storagePath: string) => void,
) {
  let size = 0
  let newlines = 0
  let outputError: string | undefined
  const scan = (chunk: Uint8Array) => {
    for (let index = chunk.indexOf(10); index !== -1; index = chunk.indexOf(10, index + 1)) newlines++
    size += chunk.length
  }
  if (target.local) {
    const stream = yield* Effect.acquireRelease(
      Effect.sync(() => {
        const next = createWriteStream(storagePath, { mode: 0o600 })
        next.on("error", (cause) => {
          outputError ??= cause.message
        })
        return next
      }),
      closeStream,
    )
    yield* Effect.callback<void>((resume) => {
      if (stream.pending === false || stream.destroyed || stream.closed) {
        resume(Effect.void)
        return
      }
      const done = () => {
        stream.off("open", done)
        stream.off("error", done)
        stream.off("close", done)
        resume(Effect.void)
      }
      stream.once("open", done)
      stream.once("error", done)
      stream.once("close", done)
      return Effect.sync(() => {
        stream.off("open", done)
        stream.off("error", done)
        stream.off("close", done)
      })
    })
    return {
      knownSize: () => (outputError === undefined ? size : undefined),
      size: () => (outputError === undefined ? Effect.succeed(size) : localFileSize(storagePath)),
      newlines: () => (outputError === undefined ? newlines : undefined),
      error: () => outputError,
      read: (start: number, length: number) => readLocalRange(storagePath, start, length),
      slice: (start: number, length: number): Effect.Effect<OutputSlice> =>
        outputError !== undefined
          ? sliceLocalRange(storagePath, start, length)
          : start >= size
            ? Effect.succeed({ bytes: Buffer.alloc(0), size })
            : sliceLocalRange(storagePath, start, Math.max(0, Math.min(length, size - start))).pipe(
                Effect.map((res) => (res.unreadable ? { ...res, size } : { bytes: res.bytes, size })),
              ),
      ensureFile: () => Effect.void,
      removeFile: () => removeLocalFile(storagePath),
      write: (chunk: Uint8Array) =>
        Effect.sync(() => {
          if (outputError !== undefined) return
          stream.write(chunk)
          scan(chunk)
        }),
      finish: () => Effect.void,
      dispose: () => closeStream(stream),
    }
  }

  const lock = Semaphore.makeUnsafe(1)
  let spilled = false
  let writeAttempted = false
  let flushedBytes = 0
  let closed = false
  let removed = false
  let flushFiber: Fiber.Fiber<void> | undefined
  let pending: Uint8Array[] = []
  let pendingBytes = 0
  let tail: Uint8Array[] = []
  let tailBytes = 0
  let tailOffset = 0

  const cancelScheduledFlush = Effect.suspend(() => {
    const fiber = flushFiber
    flushFiber = undefined
    return fiber ? Fiber.interrupt(fiber) : Effect.void
  })

  const dispose = () =>
    Effect.sync(() => {
      closed = true
    }).pipe(Effect.andThen(cancelScheduledFlush))

  yield* Effect.addFinalizer(() => dispose())

  const flushUnlocked = (force = false) =>
    Effect.uninterruptible(
      Effect.suspend(() => {
        if (removed || outputError !== undefined || (pendingBytes === 0 && (spilled || !force))) return Effect.void
        const batch = Buffer.concat(pending, pendingBytes)
        pending = []
        pendingBytes = 0
        const first = !spilled
        if (first) writeAttempted = true
        return (first ? target.files.write(storagePath, batch) : target.files.append(storagePath, batch)).pipe(
          Effect.tap(() =>
            Effect.sync(() => {
              spilled = true
              flushedBytes += batch.length
              if (first) onFirstRemoteSpill(target, storagePath)
            }),
          ),
          Effect.catch((error) =>
            Effect.sync(() => {
              outputError = error.cause instanceof Error ? error.cause.message : String(error.cause ?? error.message)
            }),
          ),
        )
      }),
    )

  const flush = (force = false) => lock.withPermits(1)(flushUnlocked(force))

  const scheduleFlush = () => {
    if (flushFiber || closed || removed || !spilled || pendingBytes === 0 || outputError !== undefined) return
    const fiber = runFork(
      Effect.sleep(REMOTE_FLUSH_DELAY).pipe(
        Effect.andThen(
          Effect.sync(() => {
            if (flushFiber === fiber) flushFiber = undefined
          }),
        ),
        Effect.andThen(flush()),
      ),
    )
    flushFiber = fiber
  }

  const appendTail = (chunk: Uint8Array) => {
    if (chunk.length >= REMOTE_CHUNK_BYTES) {
      const kept = chunk.slice(chunk.length - REMOTE_CHUNK_BYTES)
      tail = [kept]
      tailBytes = kept.length
      tailOffset = size - tailBytes
      return
    }
    tail.push(chunk)
    tailBytes += chunk.length
    while (tail.length > 1 && tailBytes - tail[0].length >= REMOTE_CHUNK_BYTES) {
      const dropped = tail.shift()
      if (!dropped) break
      tailBytes -= dropped.length
      tailOffset += dropped.length
    }
  }

  const readTail = (start: number, length: number) =>
    Buffer.concat(tail, tailBytes).subarray(start - tailOffset, start - tailOffset + length)

  const readRange = (
    start: number,
    length: number,
  ): Effect.Effect<{ readonly bytes: Buffer; readonly unreadable?: boolean }> =>
    Effect.gen(function* () {
      if (length <= 0 || start >= size) return { bytes: Buffer.alloc(0) }
      if (start >= tailOffset) return { bytes: readTail(start, length) }
      const end = Math.min(size, start + length)
      yield* flush()
      if (flushedBytes >= end) {
        const res = yield* target.files.read(storagePath, { offset: start, length: end - start })
        return { bytes: Buffer.from(res.bytes) }
      }
      // Flush stopped early, so storagePath holds [0, flushedBytes) and tail holds [tailOffset, size) with
      // tailOffset <= flushedBytes. Snapshot the tail suffix before awaiting the remote read.
      const split = tailOffset
      const diskLength = split - start
      if (diskLength <= 0) return { bytes: readTail(start, end - start) }
      const suffix = readTail(split, end - split)
      const res = yield* target.files.read(storagePath, { offset: start, length: diskLength })
      const prefix = Buffer.from(res.bytes)
      if (prefix.length < diskLength) return { bytes: prefix }
      return { bytes: Buffer.concat([prefix, suffix]) }
    }).pipe(Effect.orElseSucceed(() => ({ bytes: Buffer.alloc(0), unreadable: true })))

  const read = (start: number, length: number) => readRange(start, length).pipe(Effect.map((res) => res.bytes))

  return {
    knownSize: () => size,
    size: () => Effect.succeed(size),
    newlines: () => newlines,
    error: () => outputError,
    read,
    slice: (start: number, length: number): Effect.Effect<OutputSlice> =>
      readRange(start, Math.max(0, Math.min(length, size - start))).pipe(
        Effect.map((res) =>
          res.unreadable ? { bytes: res.bytes, size, unreadable: true } : { bytes: res.bytes, size },
        ),
      ),
    ensureFile: () => flush(true),
    removeFile: () =>
      Effect.gen(function* () {
        removed = true
        yield* cancelScheduledFlush
        yield* lock.withPermits(1)(
          Effect.suspend(() =>
            spilled || writeAttempted ? target.files.remove(storagePath).pipe(Effect.ignore) : Effect.void,
          ),
        )
      }),
    write: (chunk: Uint8Array) =>
      Effect.gen(function* () {
        let offset = 0
        while (offset < chunk.length) {
          const stopped = yield* lock.withPermits(1)(
            Effect.gen(function* () {
              if (removed || outputError !== undefined) return true
              const sliceEnd = Math.min(chunk.length, offset + Math.max(1, REMOTE_CHUNK_BYTES - pendingBytes))
              const slice = offset === 0 && sliceEnd === chunk.length ? chunk : chunk.slice(offset, sliceEnd)
              offset = sliceEnd
              scan(slice)
              appendTail(slice)
              pending.push(slice)
              pendingBytes += slice.length
              if (pendingBytes >= REMOTE_CHUNK_BYTES) {
                yield* cancelScheduledFlush
                yield* flushUnlocked()
                return false
              }
              scheduleFlush()
              return false
            }),
          )
          if (stopped) return
        }
      }),
    finish: () =>
      Effect.gen(function* () {
        closed = true
        yield* cancelScheduledFlush
        if (spilled) yield* flush()
      }),
    dispose,
  }
})
