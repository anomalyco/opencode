import { Cause, Clock, Context, Duration, Effect, Option, Pull, Schedule, Stream } from "effect"
import { AIError, retryHint } from "./schema/errors.js"

/** Details passed to {@link RetryOptions.onRetry} before each retry wait. */
export interface RetryEvent<Error = AIError> {
  /** 1-based retry number (1 = first retry after the initial failure). */
  readonly attempt: number
  readonly delayMs: number
  readonly error: Error
}

/** Retry policy options. The Effect API takes any `Duration.Input` for `maxDelay`; the Promise API takes milliseconds. */
export interface RetryOptions<Time = Duration.Input, Error = AIError> {
  /** Max retries after the initial attempt. Default: 2. */
  readonly maxRetries?: number
  /** Hard cap on any single wait, including server `retry-after`. Default: 60s (60_000 ms in Promise). */
  readonly maxDelay?: Time
  /** Override which errors retry. Default: `error.isRetryable` (and unexecuted-only for billed one-shot calls). */
  readonly shouldRetry?: (error: Error, attempt: number) => boolean
  /** Observer called before each retry wait. */
  readonly onRetry?: (event: RetryEvent<Error>) => void
}

export type RetryInput = boolean | RetryOptions

const DEFAULT_MAX_RETRIES = 2
const DEFAULT_MAX_DELAY_MS = 60_000
// A timed-out attempt already waited before failing, so cap default timeout retries below large retry budgets.
const MAX_TIMEOUT_RETRIES = 3
// Only codes that fail before a connection exists: a dropped interface or route can also fail a response being read.
const NOT_SENT_CODES = new Set(["ECONNREFUSED", "ENOTFOUND", "EAI_AGAIN"])

interface ResolvedRetry {
  readonly maxRetries: number
  readonly maxDelayMs: number
  readonly shouldRetry: ((error: AIError, attempt: number) => boolean) | undefined
  readonly onRetry: ((event: RetryEvent) => void) | undefined
}

const invalid = (message: string) => new AIError({ reason: new AIError.InvalidRequest({ message }) })

const parseMaxDelay = (value: Duration.Input | undefined): number | AIError => {
  if (value === undefined) return DEFAULT_MAX_DELAY_MS
  if (typeof value === "number")
    return Number.isFinite(value) && value >= 0
      ? value
      : invalid(`retry.maxDelay must be a finite non-negative duration: ${String(value)}`)
  if (typeof value === "bigint")
    return value >= 0n
      ? Duration.toMillis(Duration.nanos(value))
      : invalid(`retry.maxDelay must be a finite non-negative duration: ${String(value)}`)
  const parsed = Duration.fromInput(value)
  if (Option.isNone(parsed) || !Duration.isFinite(parsed.value))
    return invalid(`retry.maxDelay must be a finite non-negative duration: ${String(value)}`)
  const ms = Duration.toMillis(parsed.value)
  return Number.isFinite(ms) && ms >= 0
    ? ms
    : invalid(`retry.maxDelay must be a finite non-negative duration: ${String(value)}`)
}

const resolve = (input: RetryInput | undefined): ResolvedRetry | undefined | AIError => {
  if (input === false) return undefined
  if (input === undefined || input === true)
    return {
      maxRetries: DEFAULT_MAX_RETRIES,
      maxDelayMs: DEFAULT_MAX_DELAY_MS,
      shouldRetry: undefined,
      onRetry: undefined,
    }
  const maxRetries = input.maxRetries ?? DEFAULT_MAX_RETRIES
  if (typeof maxRetries !== "number" || !Number.isInteger(maxRetries) || maxRetries < 0)
    return invalid(`retry.maxRetries must be a non-negative integer: ${String(input.maxRetries)}`)
  const maxDelayMs = parseMaxDelay(input.maxDelay)
  if (maxDelayMs instanceof AIError) return maxDelayMs
  return { maxRetries, maxDelayMs, shouldRetry: input.shouldRetry, onRetry: input.onRetry }
}

const resolveEffect = (input: RetryInput | undefined): Effect.Effect<ResolvedRetry | undefined, AIError> => {
  const result = resolve(input)
  if (result instanceof AIError) return Effect.fail(result)
  if (result === undefined || result.maxRetries === 0) return Effect.succeed(undefined)
  return Effect.succeed(result)
}

const isRetryable = (error: AIError) => error.isRetryable

/** Whether a billed one-shot call clearly never ran on the provider. */
export const isUnexecuted = (error: AIError): boolean => {
  const reason = error.reason
  if (reason._tag === "ContentFilter") return false
  const hint = retryHint(reason.http)
  if (hint !== undefined) return hint
  if (reason._tag === "RateLimit") return true
  if (reason._tag === "Provider") return reason.http?.status === 503 || reason.http?.status === 529
  if (reason._tag === "Network")
    return (
      reason.isRetryable &&
      (reason.delivery === "not-sent" || (reason.code !== undefined && NOT_SENT_CODES.has(reason.code)))
    )
  return false
}

const retryAfterMs = (error: AIError) =>
  error.reason._tag === "RateLimit" || error.reason._tag === "Provider" ? error.reason.retryAfterMs : undefined

// Exponential from 2s capped at 10s per gap, jittered (0.8x–1.2x), honoring `retryAfterMs` and clamped to `maxDelayMs`.
const backoff = (maxRetries: number, maxDelayMs: number) =>
  Schedule.max([
    Schedule.min([Schedule.exponential("2 seconds"), Schedule.spaced("10 seconds")]),
    Schedule.recurs(maxRetries),
  ]).pipe(
    Schedule.jittered,
    Schedule.setInputType<AIError>(),
    Schedule.modifyDelay(({ input, duration }) => {
      const minimum = retryAfterMs(input)
      const ms = minimum === undefined ? Duration.toMillis(duration) : Math.max(Duration.toMillis(duration), minimum)
      return Effect.succeed(Duration.millis(Math.min(Math.ceil(ms), maxDelayMs)))
    }),
  )

const makeSchedule = (
  resolved: ResolvedRetry,
  defaultPredicate: (error: AIError) => boolean,
): Schedule.Schedule<Duration.Duration, AIError> =>
  Schedule.fromStep(
    Effect.gen(function* () {
      const step = yield* Schedule.toStep(backoff(resolved.maxRetries, resolved.maxDelayMs))
      let attempt = 0
      let timeouts = 0
      return (now: number, error: AIError) =>
        Effect.gen(function* () {
          const nextAttempt = attempt + 1
          if (nextAttempt > resolved.maxRetries) return yield* Cause.done(Duration.zero)
          const allowed =
            resolved.shouldRetry !== undefined
              ? resolved.shouldRetry(error, nextAttempt)
              : defaultPredicate(error) && (error.reason._tag !== "Timeout" || timeouts < MAX_TIMEOUT_RETRIES)
          if (!allowed) return yield* Cause.done(Duration.zero)
          const [, duration] = yield* step(now, error)
          attempt = nextAttempt
          if (error.reason._tag === "Timeout") timeouts++
          resolved.onRetry?.({ attempt, delayMs: Duration.toMillis(duration), error })
          return [duration, duration] as [Duration.Duration, Duration.Duration]
        })
    }),
  )

/**
 * Exponential backoff `Schedule` (2s → 10s with jitter) for `AIError`s. Honors `retryAfterMs` on `RateLimit` and
 * `Provider` failures, clamps each wait to `maxDelay` (default 60s), stops after `maxRetries` (default 2), and caps
 * `Timeout` retries at 3 unless `shouldRetry` overrides the predicate.
 */
const schedule = (options?: RetryOptions): Schedule.Schedule<Duration.Duration, AIError> => {
  const resolved = resolve(options)
  if (resolved instanceof AIError) throw resolved
  return makeSchedule(
    resolved ?? { maxRetries: 0, maxDelayMs: DEFAULT_MAX_DELAY_MS, shouldRetry: undefined, onRetry: undefined },
    isRetryable,
  )
}

/** Retry schedule helpers for `@opencode/ai/effect`. */
export const Retry = { schedule } as const

/**
 * Internal fallback retry setting (not part of the public API). Used by Promise `AI.make({ retry })` and the shared
 * test harness; an explicit per-call `options.retry` always wins.
 */
export const CurrentRetry = Context.Reference<RetryInput | undefined>("@opencode/ai/CurrentRetry", {
  defaultValue: () => undefined,
})

/** Retry a buffered operation using explicit `retry`, falling back to {@link CurrentRetry} and then defaults. */
export const retryEffect = <A, R>(
  effect: Effect.Effect<A, AIError, R>,
  retry: RetryInput | undefined,
  predicate: (error: AIError) => boolean = isRetryable,
): Effect.Effect<A, AIError, R> =>
  Effect.gen(function* () {
    const resolved = yield* resolveEffect(retry ?? (yield* CurrentRetry))
    if (resolved === undefined) return yield* effect
    return yield* Effect.retry(effect, makeSchedule(resolved, predicate))
  })

/** Retry a stream only before it emits its first event, so callers never observe duplicated output. */
export const retryStream = <A, R>(
  stream: Stream.Stream<A, AIError, R>,
  retry: RetryInput | undefined,
  predicate: (error: AIError) => boolean = isRetryable,
): Stream.Stream<A, AIError, R> =>
  Stream.unwrap(
    Effect.gen(function* () {
      const resolved = yield* resolveEffect(retry ?? (yield* CurrentRetry))
      if (resolved === undefined) return stream
      const step = yield* Schedule.toStep(makeSchedule(resolved, predicate))
      const run = (): Stream.Stream<A, AIError, R> =>
        Stream.suspend(() => {
          let emitted = false
          return stream.pipe(
            Stream.mapArray((items) => {
              if (items.length > 0) emitted = true
              return items
            }),
            Stream.catch((error) => {
              if (emitted) return Stream.fail(error)
              return Stream.unwrap(
                Clock.currentTimeMillis.pipe(
                  Effect.flatMap((now) => step(now, error).pipe(Pull.catchDone(() => Effect.succeed(undefined)))),
                  Effect.flatMap((next) =>
                    next === undefined ? Effect.fail(error) : Effect.sleep(next[1]).pipe(Effect.as(run())),
                  ),
                ),
              )
            }),
          )
        })
      return run()
    }),
  )
