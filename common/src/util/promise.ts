export const INITIAL_RETRY_DELAY = 1000 // 1 second

export async function withRetry<T>(
  operation: () => Promise<T>,
  options: {
    maxRetries?: number
    retryIf?: (error: any) => boolean
    onRetry?: (error: any, attempt: number) => void
    retryDelayMs?: number
  } = {},
): Promise<T> {
  const {
    maxRetries = 3,
    retryIf = (error) => error?.type === 'APIConnectionError',
    onRetry = () => {},
    retryDelayMs = INITIAL_RETRY_DELAY,
  } = options

  let lastError: any = null

  for (let attempt = 0; attempt < maxRetries; attempt++) {
    try {
      return await operation()
    } catch (error) {
      lastError = error

      if (!retryIf(error) || attempt === maxRetries - 1) {
        throw error
      }

      onRetry(error, attempt + 1)

      // Exponential backoff with jitter (±20%) to prevent thundering herd
      const baseDelayMs = retryDelayMs * Math.pow(2, attempt)
      const jitter = 0.8 + Math.random() * 0.4 // Random multiplier between 0.8 and 1.2
      const delayMs = Math.round(baseDelayMs * jitter)
      await new Promise((resolve) => setTimeout(resolve, delayMs))
    }
  }

  throw lastError
}

export const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms))

/**
 * `AbortSignal.any([signal, AbortSignal.timeout(ms)])` that fires on Node.
 * `any` holds its sources weakly, so GC can collect an inline
 * `AbortSignal.timeout` (an awaiting function keeps only the variables it reads
 * later) and the deadline never fires (Node 22; Bun is unaffected). Here the
 * timer's closure holds the controller, and with it its signal. Call `clear()`
 * when the work is done.
 */
export function deadlineSignal(
  ms: number,
  signal?: AbortSignal,
): { signal: AbortSignal; clear: () => void } {
  const controller = new AbortController()
  const timer = setTimeout(
    () =>
      controller.abort(
        new DOMException('The operation timed out.', 'TimeoutError'),
      ),
    ms,
  )
  return {
    signal: signal
      ? AbortSignal.any([signal, controller.signal])
      : controller.signal,
    clear: () => clearTimeout(timer),
  }
}

/**
 * Wraps a promise with a timeout
 * @param promise The promise to wrap
 * @param timeoutMs Timeout in milliseconds
 * @param timeoutMessage Optional message for the timeout error
 * @returns A promise that resolves with the result of the original promise or rejects with a timeout error
 */
/**
 * The timer pair `withTimeout` waits on. Production uses the event loop.
 * Narrower than `typeof setTimeout` so a test can pass a plain function
 * (the Node timer overloads include `__promisify__`).
 */
export type TimeoutTimers = {
  setTimeout(callback: () => void, ms: number): unknown
  clearTimeout(handle: unknown): void
}

export async function withTimeout<T>(
  promise: Promise<T>,
  timeoutMs: number,
  timeoutMessage: string = `Operation timed out after ${timeoutMs}ms`,
  timers?: TimeoutTimers,
): Promise<T> {
  // Looked up at the call, not at import: a test that spies on clearTimeout,
  // and the process fake clock, keep seeing the event loop. An explicit
  // `timers` does not.
  const active = timers ?? {
    setTimeout: (callback: () => void, ms: number) =>
      globalThis.setTimeout(callback, ms),
    clearTimeout: (handle: unknown) => {
      globalThis.clearTimeout(handle as ReturnType<typeof setTimeout>)
    },
  }
  let timeoutId: unknown

  const timeoutPromise = new Promise<never>((_, reject) => {
    timeoutId = active.setTimeout(() => {
      reject(new Error(timeoutMessage))
    }, timeoutMs)
  })

  try {
    return await Promise.race([promise, timeoutPromise])
  } finally {
    if (timeoutId !== undefined) {
      active.clearTimeout(timeoutId)
    }
  }
}

/**
 * {@link withTimeout} for callers that fail open: settles to `fallback`
 * instead of rejecting when `timeoutMs` passes first. A rejection of `promise`
 * before the deadline still rejects; to treat that as the fallback too, pass
 * `promise.catch(() => fallback)`. The timer is cleared either way, and a
 * late rejection after the fallback won is handled by the race, never
 * reported as unhandled.
 */
export async function withTimeoutOr<T, F>(
  promise: Promise<T>,
  timeoutMs: number,
  fallback: F,
): Promise<T | F> {
  let timeoutId: ReturnType<typeof setTimeout> | undefined

  const timeoutPromise = new Promise<F>((resolve) => {
    timeoutId = setTimeout(() => resolve(fallback), timeoutMs)
  })

  try {
    return await Promise.race([promise, timeoutPromise])
  } finally {
    if (timeoutId !== undefined) {
      clearTimeout(timeoutId)
    }
  }
}

/** Runs `run` over `items` with at most `concurrency` calls in flight (a
 *  fraction rounds down, but never below one), taking items in order as calls
 *  finish. After a rejection no further item starts; the calls already running
 *  finish, then the first rejection is thrown. */
export async function forEachConcurrently<T>(
  items: readonly T[],
  concurrency: number,
  run: (item: T) => Promise<void>,
): Promise<void> {
  if (!(concurrency > 0))
    throw new RangeError(`concurrency must be above 0, got ${concurrency}`)
  let next = 0
  let failure: { error: unknown } | undefined
  const worker = async () => {
    while (!failure && next < items.length) {
      try {
        await run(items[next++]!)
      } catch (error) {
        failure ??= { error }
      }
    }
  }
  await Promise.all(
    Array.from(
      {
        length: Math.min(Math.max(1, Math.floor(concurrency)), items.length),
      },
      worker,
    ),
  )
  if (failure) throw failure.error
}
