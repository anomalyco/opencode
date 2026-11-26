export * as SharedCache from "./shared-cache.js"

import { Cause, Clock, Context, Duration, Effect, Exit, Fiber, FiberSet, Layer, Pull, Schedule } from "effect"
import { HttpClientError } from "effect/http"
import { Hash } from "@opencode/util/hash"
import { makeGlobalNode } from "@opencode/util/effect/app-node"

/** How long a result stays fresh, and how often callers refresh, unless a caller passes its own. */
export const interval = Duration.minutes(10)

const MAX_BACKOFF = Duration.minutes(30)
const MAX_RETRY_AFTER = Duration.toMillis(Duration.minutes(15))

const retrySchedule = Schedule.exponential("1 second").pipe(
  Schedule.jittered,
  Schedule.while(({ input, now }) => transient(input) && (retryAfterMs(input, now) ?? 0) === 0),
)

// Doubles the caller's interval on each consecutive transient failure (1x, 2x, 4x, ...), capped at 30 minutes
// (or the caller's interval if longer), and never shorter than a server-requested Retry-After.
const backoffSchedule = Schedule.min([Schedule.exponential(1), Schedule.spaced(MAX_BACKOFF)]).pipe(
  Schedule.setInputType<{ readonly age: Duration.Duration; readonly error: unknown }>(),
  Schedule.modifyDelay(({ duration, input, now }) => {
    const scaled = Duration.min(
      Duration.times(Duration.max(input.age, Duration.zero), Duration.toMillis(duration)),
      Duration.max(input.age, MAX_BACKOFF),
    )
    const server = retryAfterMs(input.error, now)
    return Effect.succeed(server === undefined ? scaled : Duration.max(scaled, Duration.millis(server)))
  }),
)

const makeBackoff = Schedule.toStep(backoffSchedule)
type BackoffStep = Effect.Success<typeof makeBackoff>

export interface Input<A, E> {
  /** Everything that changes the answer, such as the connection and base URL. Never a raw secret: see `fingerprint`. */
  readonly key: string
  readonly load: Effect.Effect<A, E>
  /** How long a result stays fresh. Defaults to `interval`; a caller refreshing on a timer uses the same value. */
  readonly interval?: Duration.Input
  /** Skips the age and backoff checks, but still joins a running load. */
  readonly force?: boolean
}

export interface Interface {
  /**
   * Returns the last result for `key` while it is fresh, otherwise joins the running load or starts one, so loads
   * never overlap per key. A cold load retries `transient` failures twice with jittered backoff unless the server
   * sends `Retry-After`; a refresh with a cached value does not retry in-flight. A failure keeps the last good
   * value, or without one is returned, backing off across consecutive transient failures and honoring `Retry-After`.
   * Interrupts and defects are never kept. Entries nobody asked for in 24 hours, or in two of their intervals if
   * longer, are dropped.
   */
  readonly get: <A, E>(input: Input<A, E>) => Effect.Effect<A, E>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/SharedCache") {}

/** A short, one-way stand-in for a secret in a cache key, so a secret changed in place loads again. */
export const fingerprint = (secret: string) => Hash.sha256(secret).slice(0, 16)

/** Network errors, timeouts and HTTP 408, 429, 500, 502, 503 or 504, as Effect's `HttpClient.retryTransient` counts them. */
export const transient = (error: unknown) =>
  Cause.isTimeoutError(error) ||
  (HttpClientError.isHttpClientError(error) &&
    (error.reason._tag === "TransportError" ||
      (error.reason._tag === "StatusCodeError" &&
        [408, 429, 500, 502, 503, 504].includes(error.reason.response.status))))

interface Entry {
  last?: { readonly exit: Exit.Exit<unknown, unknown>; readonly time: number; readonly until: number }
  backoff?: BackoffStep
  loading?: Fiber.Fiber<unknown, unknown>
  read: number
  unread: number
}

const unread = Duration.toMillis(Duration.hours(24))

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const run = yield* FiberSet.makeRuntime<never, unknown, unknown>()
    const entries = new Map<string, Entry>()

    const start = Effect.fnUntraced(function* (
      key: string,
      entry: Entry,
      load: Effect.Effect<unknown, unknown>,
      age: Duration.Duration,
    ) {
      const started = yield* Clock.currentTimeMillis
      const previous = entry.last?.exit
      const hasValue = previous !== undefined && Exit.isSuccess(previous)
      // Only retry a cold load that has not already failed transiently: warm refreshes keep the last good value,
      // and retrying inside a refresh multiplies load on a stalled upstream.
      const attempt = hasValue || entry.backoff ? load : Effect.retry(load, { schedule: retrySchedule, times: 2 })
      const exit = yield* Effect.exit(attempt)
      const completed = yield* Clock.currentTimeMillis
      entry.read = completed
      if (Exit.isFailure(exit) && Cause.hasInterruptsOnly(exit.cause)) return yield* exit
      if (Exit.isFailure(exit)) yield* Effect.logWarning("failed to load shared value", { key, cause: exit.cause })
      if (Exit.isFailure(exit) && Cause.hasDies(exit.cause)) return yield* exit
      if (Exit.isSuccess(exit)) {
        entry.backoff = undefined
        entry.last = { exit, time: started, until: 0 }
        return exit.value
      }
      const error = Cause.squash(exit.cause)
      const delay = yield* nextDelay(entry, error, age, completed)
      entry.last = { exit: hasValue ? previous : exit, time: completed, until: completed + delay }
      return yield* entry.last.exit
    })

    const get = Effect.fnUntraced(function* <A, E>(input: Input<A, E>) {
      const now = yield* Clock.currentTimeMillis
      const age = Duration.fromInputUnsafe(input.interval ?? interval)
      const ageMs = Duration.toMillis(age)
      for (const [key, item] of entries) if (!item.loading && now - item.read > item.unread) entries.delete(key)
      const entry = entries.get(input.key) ?? { read: now, unread }
      entries.set(input.key, entry)
      entry.read = now
      // A caller refreshing less often than daily must never find its entry dropped between two of its refreshes.
      if (Number.isFinite(ageMs)) entry.unread = Math.max(entry.unread, 2 * ageMs)
      const last = entry.last
      // The key decides the value's type, so a stored or joined result under the same key has this caller's types.
      if (!input.force && last && (now < last.until || now - last.time < ageMs))
        return yield* last.exit as Exit.Exit<A, E>
      // Yield first so `entry.loading` is set before a synchronous load can finish and clear it.
      entry.loading ??= run(
        Effect.yieldNow.pipe(
          Effect.andThen(start(input.key, entry, input.load, age)),
          Effect.ensuring(
            Effect.sync(() => {
              entry.loading = undefined
            }),
          ),
        ),
      )
      return yield* Fiber.join(entry.loading as Fiber.Fiber<A, E>)
    })

    return Service.of({ get })
  }),
)

const nextDelay = Effect.fnUntraced(function* (entry: Entry, error: unknown, age: Duration.Duration, now: number) {
  if (!transient(error)) {
    entry.backoff = undefined
    return retryAfterMs(error, now) ?? 0
  }
  entry.backoff ??= yield* makeBackoff
  return yield* entry.backoff(now, { age, error }).pipe(
    Effect.map(([, delay]) => Duration.toMillis(delay)),
    Pull.catchDone(() => Effect.succeed(0)),
  )
})

function retryAfterMs(error: unknown, now: number) {
  if (!HttpClientError.isHttpClientError(error) || error.reason._tag !== "StatusCodeError") return undefined
  const value = error.reason.response.headers["retry-after"]?.trim()
  if (!value) return undefined
  const seconds = Number(value)
  if (Number.isFinite(seconds)) return Math.min(MAX_RETRY_AFTER, Math.max(0, Math.ceil(seconds * 1000)))
  const date = Date.parse(value)
  if (!Number.isNaN(date)) return Math.min(MAX_RETRY_AFTER, Math.max(0, Math.ceil(date - now)))
  return undefined
}

export const node = makeGlobalNode({ service: Service, layer, deps: [] })
