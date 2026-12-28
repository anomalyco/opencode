export * as ShellCapture from "./capture.js"

import path from "path"
import { createWriteStream, type WriteStream } from "node:fs"
import { Duration, Effect, Latch, Result } from "effect"
import type { Shell } from "@opencode/schema/shell"
import { Environment } from "../environment/index.js"
import { Machine } from "../machine/index.js"

export const OUTPUT_FILE_PATTERN = /^sh_[0-9a-f]{12}.*\.out$/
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

const isTransientFileFailure = (error: Environment.NotFound | Environment.WrongKind | Environment.Failed) =>
  error._tag === "Environment.Failed" && error.transient === true

const describeFileError = (error: Environment.NotFound | Environment.WrongKind | Environment.Failed) => {
  if (error._tag === "Environment.NotFound") return "output file not found"
  if (error._tag === "Environment.WrongKind") return "output path is not a file"
  if (isTransientFileFailure(error)) return "worker went offline before its output could be read"
  const cause = error.cause
  if (cause instanceof Machine.NotSent) {
    const reason = cause.offline._tag === "Refused" ? `: ${Machine.describeRefusal(cause.offline.reason)}` : ""
    return `worker went offline before its output could be read${reason}`
  }
  const detail = cause instanceof Error ? cause.message : String(cause ?? error.message)
  return detail || "failed to read output file"
}

export const createFileStore = (options: {
  readonly files: Environment.Files
  readonly storagePath: string
  readonly retry?: boolean
  readonly knownSize?: () => number | undefined
  readonly hasExited?: () => boolean
  readonly newlines: () => number | undefined
  readonly writeError: () => string | undefined
}): OutputStore => {
  let removed = false
  let lastSize = 0
  let readError: string | undefined
  const removedLatch = Latch.makeUnsafe()
  const retry = options.retry === true
  const retryable = (failure: Environment.NotFound | Environment.WrongKind | Environment.Failed) =>
    retry && isTransientFileFailure(failure)

  const shouldRetry = () => {
    if (!retry || removed) return false
    const known = options.knownSize?.()
    return (known !== undefined && known > 0) || (known === undefined && options.hasExited?.() === true)
  }

  const recordFailure = (failure: Environment.NotFound | Environment.WrongKind | Environment.Failed) => {
    if (!retry) return
    const known = options.knownSize?.()
    if (known === 0 || (known === undefined && lastSize === 0 && failure._tag === "Environment.NotFound")) {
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
        const delay = REMOTE_READ_RETRY_DELAYS[attempt++]
        if (!delay || !shouldRetry() || !retryable(result.failure)) return result
        yield* Effect.sleep(delay).pipe(Effect.raceFirst(removedLatch.await))
        if (removed) return result
      }
    })

  const slice = (start: number, length: number): Effect.Effect<OutputSlice> =>
    Effect.gen(function* () {
      const known = options.knownSize?.()
      if (removed) return { bytes: Buffer.alloc(0), size: 0, unreadable: true }
      if (known !== undefined && (known === 0 || start >= known || length <= 0)) {
        return { bytes: Buffer.alloc(0), size: known }
      }
      const bounded = Math.max(
        0,
        Math.min(MAX_REMOTE_READ_BYTES, known === undefined ? length : Math.min(length, known - start)),
      )
      const result = yield* runRead(options.files.read(options.storagePath, { offset: start, length: bounded }))
      if (Result.isSuccess(result)) {
        readError = undefined
        const bytes = Buffer.from(
          result.success.bytes.buffer,
          result.success.bytes.byteOffset,
          result.success.bytes.byteLength,
        )
        const actual =
          bytes.length === 0 ? result.success.info.size : Math.max(result.success.info.size, start + bytes.length)
        const size = retry ? (known === undefined ? actual : Math.min(known, actual)) : (known ?? actual)
        lastSize = size
        return { bytes, size }
      }
      recordFailure(result.failure)
      if (!retryable(result.failure)) lastSize = 0
      return { bytes: Buffer.alloc(0), size: known ?? lastSize, unreadable: true }
    })

  return {
    knownSize: options.knownSize,
    size: () =>
      Effect.gen(function* () {
        const known = options.knownSize?.()
        if (known !== undefined) return known
        if (removed) return 0
        const result = yield* runRead(options.files.stat(options.storagePath))
        if (Result.isSuccess(result)) {
          readError = undefined
          lastSize = result.success.size
          return result.success.size
        }
        recordFailure(result.failure)
        if (!retryable(result.failure)) lastSize = 0
        return lastSize
      }),
    read: (start: number, length: number) =>
      length <= 0 ? Effect.succeed(Buffer.alloc(0)) : slice(start, length).pipe(Effect.map((res) => res.bytes)),
    slice,
    newlines: options.newlines,
    error: () => options.writeError() ?? (options.knownSize?.() === 0 ? undefined : readError),
    removeFile: () =>
      Effect.gen(function* () {
        removed = true
        yield* removedLatch.open
        yield* options.files.remove(options.storagePath).pipe(Effect.ignore)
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

/** Captures a locally spawned command's output straight to host disk, with its own byte and line counts. */
export const createLocalCapture = Effect.fnUntraced(function* (storagePath: string) {
  let size = 0
  let newlines = 0
  let outputError: string | undefined
  const scan = (chunk: Uint8Array) => {
    for (let index = chunk.indexOf(10); index !== -1; index = chunk.indexOf(10, index + 1)) newlines++
    size += chunk.length
  }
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
  const store = createFileStore({
    files: Environment.localFiles,
    storagePath,
    retry: false,
    knownSize: () => (outputError === undefined ? size : undefined),
    newlines: () => (outputError === undefined ? newlines : undefined),
    writeError: () => outputError,
  })
  return {
    ...store,
    write: (chunk: Uint8Array) =>
      Effect.callback<void>((resume) => {
        if (outputError !== undefined) {
          resume(Effect.void)
          return
        }
        const ready = stream.write(chunk)
        scan(chunk)
        if (ready || stream.destroyed || outputError !== undefined) {
          resume(Effect.void)
          return
        }
        // Wait for the file to drain so a slow destination stops the producer instead of buffering in memory.
        const done = () => {
          stream.off("drain", done)
          stream.off("error", done)
          stream.off("close", done)
          resume(Effect.void)
        }
        stream.once("drain", done)
        stream.once("error", done)
        stream.once("close", done)
        return Effect.sync(() => {
          stream.off("drain", done)
          stream.off("error", done)
          stream.off("close", done)
        })
      }),
    dispose: () => closeStream(stream),
  }
})
