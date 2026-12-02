export * as ShellCapture from "./capture.js"

import path from "path"
import { createWriteStream, type WriteStream } from "node:fs"
import { open, stat, unlink } from "node:fs/promises"
import { Clock, Deferred, Duration, Effect, Exit, Fiber, Option, Result, Semaphore } from "effect"
import type { Shell } from "@opencode/schema/shell"
import type { Environment } from "../environment/index.js"
import { Machine } from "../machine/index.js"

export const OUTPUT_FILE_PATTERN = /^sh_[0-9a-f]{12}.*\.out$/
// Bounded per-command in-memory tail and remote flush chunk size (keeps remote builds O(1) RAM on workerd).
const REMOTE_CHUNK_BYTES = 128 * 1024
const REMOTE_FLUSH_DELAY = Duration.seconds(1)
const REMOTE_FLUSH_RETRY_INITIAL_MS = 250
const REMOTE_FLUSH_RETRY_MAX_MS = 1000
const REMOTE_FLUSH_RETRY_WINDOW_MS = 15_000
const REMOTE_SWEEP_LIMIT = 100
const REMOTE_SWEEP_TIMEOUT = Duration.seconds(10)

export type FlushOptions = {
  readonly retryWait?: Duration.Duration
}

export type OutputStore = {
  readonly size: () => Effect.Effect<number>
  readonly read: (start: number, length: number, options?: FlushOptions) => Effect.Effect<Buffer>
  readonly newlines: () => number | undefined
  readonly error: () => string | undefined
  readonly ensureFile: (options?: FlushOptions) => Effect.Effect<void>
  readonly cancel: () => Effect.Effect<void>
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
  return home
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

export const readLocalRange = (file: string, start: number, length: number) =>
  length <= 0
    ? Effect.succeed(Buffer.alloc(0))
    : Effect.acquireUseRelease(
        Effect.tryPromise(() => open(file, "r")),
        (handle) =>
          Effect.tryPromise(async () => {
            const buffer = Buffer.alloc(length)
            let offset = 0
            while (offset < length) {
              const chunk = await handle.read(buffer, offset, length - offset, start + offset)
              if (chunk.bytesRead === 0) break
              offset += chunk.bytesRead
            }
            return buffer.subarray(0, offset)
          }),
        (handle) => Effect.promise(() => handle.close().catch(() => {})),
      ).pipe(Effect.orElseSucceed(() => Buffer.alloc(0)))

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

const isTransientDisconnect = (error: Environment.Failed) =>
  error.cause instanceof Machine.NotSent || error.cause instanceof Machine.Unknown

const formatFailed = (error: Environment.Failed) =>
  error.cause instanceof Error ? error.cause.message : String(error.cause ?? error.message)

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
      size: () => (outputError === undefined ? Effect.succeed(size) : localFileSize(storagePath)),
      newlines: () => (outputError === undefined ? newlines : undefined),
      error: () => outputError,
      read: (start: number, length: number) => readLocalRange(storagePath, start, length),
      ensureFile: () => Effect.void,
      cancel: () => Effect.void,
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

  type FlushCycle = {
    readonly firstAttempt: Deferred.Deferred<void>
    readonly done: Deferred.Deferred<void>
  }

  const makeCycle = (): FlushCycle => ({
    firstAttempt: Deferred.makeUnsafe<void>(),
    done: Deferred.makeUnsafe<void>(),
  })

  const settleCycle = (cycle: FlushCycle) => {
    Deferred.doneUnsafe(cycle.firstAttempt, Effect.void)
    Deferred.doneUnsafe(cycle.done, Effect.void)
  }

  const lock = Semaphore.makeUnsafe(1)
  const removedSignal = Deferred.makeUnsafe<void>()
  let spilled = false
  let writeAttempted = false
  let flushedBytes = 0
  let closed = false
  let removed = false
  let flushFiber: Fiber.Fiber<void> | undefined
  let pumpCycle: FlushCycle | undefined
  let bgFlush: { readonly fiber: Fiber.Fiber<void>; readonly cycle: FlushCycle } | undefined
  let backgroundForce = false
  let pending: Uint8Array[] = []
  let pendingBytes = 0
  let tail: Uint8Array[] = []
  let tailBytes = 0
  let tailOffset = 0

  const stopRetries = Effect.sync(() => {
    removed = true
    Deferred.doneUnsafe(removedSignal, Effect.void)
  })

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

  const recordSpill = (first: boolean, bytes: number) => {
    spilled = true
    flushedBytes += bytes
    if (first && !removed) onFirstRemoteSpill(target, storagePath)
  }

  // Retries transient worker disconnects across a restart window, reconciling uncertain mid-flight appends via stat so
  // reconnecting workers neither lose the trailing batch nor duplicate bytes that already landed on disk.
  const flushUnlocked = (force = false, cycle?: FlushCycle) =>
    Effect.uninterruptible(
      Effect.gen(function* () {
        if (removed || outputError !== undefined || (pendingBytes === 0 && (spilled || !force))) return
        const batch = Buffer.concat(pending, pendingBytes)
        pending = []
        pendingBytes = 0
        const first = !spilled
        if (first) writeAttempted = true

        let uncertain = false
        let delayMs = REMOTE_FLUSH_RETRY_INITIAL_MS
        let deadline: number | undefined

        const waitRetry = (error: Environment.Failed) =>
          Effect.gen(function* () {
            if (cycle) Deferred.doneUnsafe(cycle.firstAttempt, Effect.void)
            const now = yield* Clock.currentTimeMillis
            deadline ??= now + REMOTE_FLUSH_RETRY_WINDOW_MS
            if (now >= deadline) {
              outputError = formatFailed(error)
              return false
            }
            const sleepMs = Math.min(delayMs, deadline - now)
            delayMs = Math.min(delayMs * 2, REMOTE_FLUSH_RETRY_MAX_MS)
            yield* Effect.raceFirst(Effect.sleep(Duration.millis(sleepMs)), Deferred.await(removedSignal))
            return !removed
          })

        for (;;) {
          if (removed) return

          if (uncertain) {
            const checked = yield* Effect.result(target.files.stat(storagePath))
            if (Result.isFailure(checked)) {
              const statError = checked.failure
              if (statError._tag === "Environment.NotFound") {
                outputError = "Output file missing after reconnect"
                return
              }
              if (!isTransientDisconnect(statError)) {
                outputError = formatFailed(statError)
                return
              }
              if (!(yield* waitRetry(statError))) return
              continue
            }
            const info = checked.success
            if (info.type !== "file") {
              outputError = `Output path is a ${info.type}`
              return
            }
            if (info.size === flushedBytes + batch.length) {
              recordSpill(first, batch.length)
              return
            }
            if (info.size !== flushedBytes) {
              outputError = `Unexpected output file size after reconnect (${info.size} bytes, expected ${flushedBytes} or ${flushedBytes + batch.length})`
              return
            }
            uncertain = false
          }

          if (removed) return

          const written = yield* Effect.result(
            first ? target.files.write(storagePath, batch) : target.files.append(storagePath, batch),
          )
          if (Result.isSuccess(written)) {
            recordSpill(first, batch.length)
            return
          }

          const writeError = written.failure
          if (!isTransientDisconnect(writeError)) {
            outputError = formatFailed(writeError)
            return
          }
          if (!first && writeError.cause instanceof Machine.Unknown) uncertain = true
          if (!(yield* waitRetry(writeError))) return
        }
      }),
    )

  const nextCycle = (force: boolean): FlushCycle | undefined => {
    if (removed || outputError !== undefined) return undefined
    if (pumpCycle) return pumpCycle
    if (bgFlush) {
      if (force) backgroundForce = true
      return bgFlush.cycle
    }
    if (pendingBytes === 0 && (spilled || !force)) return undefined
    if (force) backgroundForce = true
    const cycle = makeCycle()
    const fiber = runFork(
      Effect.uninterruptible(
        lock.withPermits(1)(
          Effect.gen(function* () {
            const forceNow = backgroundForce
            backgroundForce = false
            yield* flushUnlocked(forceNow, cycle)
          }).pipe(
            Effect.ensuring(
              Effect.sync(() => {
                if (bgFlush?.fiber === fiber) bgFlush = undefined
                settleCycle(cycle)
              }),
            ),
          ),
        ),
      ),
    )
    const immediate = fiber.pollUnsafe()
    if (immediate !== undefined) {
      settleCycle(cycle)
      return Exit.isFailure(immediate) ? undefined : cycle
    }
    bgFlush = { fiber, cycle }
    fiber.addObserver(() => {
      if (bgFlush?.fiber === fiber) bgFlush = undefined
      settleCycle(cycle)
    })
    return cycle
  }

  // Runs state-mutating flushes uninterruptibly on runFork under lock while callers await completion interruptibly,
  // with an optional bound on how long the caller waits once reconnect retry sleeps begin.
  const flush = (force = false, retryWait?: Duration.Duration) =>
    Effect.gen(function* () {
      const targetSize = size
      const satisfied = () =>
        removed || outputError !== undefined || (flushedBytes >= targetSize && (spilled || !force))
      if (satisfied()) return

      const deadline =
        retryWait === undefined || !Duration.isFinite(retryWait)
          ? undefined
          : (yield* Clock.currentTimeMillis) + Math.max(0, Duration.toMillis(retryWait))

      for (;;) {
        if (satisfied()) return
        const cycle = nextCycle(force)
        if (!cycle) return
        yield* Deferred.await(cycle.firstAttempt)
        if (satisfied()) return
        if (deadline === undefined) {
          yield* Deferred.await(cycle.done)
          continue
        }
        const remaining = deadline - (yield* Clock.currentTimeMillis)
        if (remaining <= 0) return
        const done = yield* Deferred.await(cycle.done).pipe(Effect.timeoutOption(Duration.millis(remaining)))
        if (Option.isNone(done)) return
      }
    })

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

  return {
    size: () => Effect.succeed(size),
    newlines: () => newlines,
    error: () => outputError,
    read: (start: number, length: number, options?: FlushOptions) =>
      Effect.gen(function* () {
        if (length <= 0 || start >= size) return Buffer.alloc(0)
        if (start >= tailOffset) return readTail(start, length)
        const end = Math.min(size, start + length)
        yield* flush(false, options?.retryWait)
        if (flushedBytes >= end) {
          const res = yield* target.files.read(storagePath, { offset: start, length: end - start })
          return Buffer.from(res.bytes)
        }
        // Flush stopped early or is still retrying in the background, so storagePath holds [0, flushedBytes) and tail
        // holds [tailOffset, size) with tailOffset <= flushedBytes. Snapshot the tail suffix before the remote read.
        const split = tailOffset
        const diskLength = split - start
        if (diskLength <= 0) return readTail(start, end - start)
        const suffix = readTail(split, end - split)
        const res = yield* target.files.read(storagePath, { offset: start, length: diskLength })
        const prefix = Buffer.from(res.bytes)
        if (prefix.length < diskLength) return prefix
        return Buffer.concat([prefix, suffix])
      }).pipe(Effect.orElseSucceed(() => Buffer.alloc(0))),
    ensureFile: (options?: FlushOptions) => flush(true, options?.retryWait),
    cancel: () => stopRetries,
    removeFile: () =>
      Effect.gen(function* () {
        yield* stopRetries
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
                const cycle = makeCycle()
                pumpCycle = cycle
                yield* cancelScheduledFlush.pipe(
                  Effect.andThen(flushUnlocked(false, cycle)),
                  Effect.ensuring(
                    Effect.sync(() => {
                      if (pumpCycle === cycle) pumpCycle = undefined
                      settleCycle(cycle)
                    }),
                  ),
                )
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
