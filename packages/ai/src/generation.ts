import { Clock, Duration, Effect, Schedule, Schema, Stream } from "effect"
import { AIError, TimeoutError } from "./schema/errors.js"
import type { Secret } from "./secret.js"

/** Options of a job call by ID (`status`, `result`, `cancel`): the call's own API key wins over the provider's. */
export interface JobOptions {
  readonly apiKey?: string | Secret
}

/** Why a generation ended in `error`. */
export const Reason = Schema.Literals(["failed", "cancelled", "expired"])
export type Reason = Schema.Schema.Type<typeof Reason>

/** One status read of a submitted generation. `progress` exists only while running and `reason` only on `error`. */
export type Status =
  | {
      readonly status: "running"
      /** Normalized 0..1 when the provider reports progress. */
      readonly progress?: number
    }
  | { readonly status: "completed" }
  | { readonly status: "error"; readonly reason: Reason }

/** A submitted generation. Store `id` with the model to read the job later, from any process. */
export interface Job {
  /** The provider's job ID. */
  readonly id: string
}

/** Route-owned operations for one generation, closed over its decoded job ID. */
export interface Route<Response> {
  readonly status: Effect.Effect<Status, AIError>
  readonly result: Effect.Effect<Response, AIError>
  readonly cancel?: Effect.Effect<void, AIError>
}

/** A generation `start` just submitted: its job ID, the status the submission reported, and its operations. */
export interface Started<Response> {
  readonly id: string
  readonly status: Status
  readonly route: Route<Response>
}

export interface Poll {
  readonly interval?: Duration.Input
  readonly timeout?: Duration.Input
}

export interface AwaitOptions {
  readonly poll?: Poll
}

const DEFAULT_POLL_INTERVAL = Duration.seconds(5)
const DEFAULT_POLL_TIMEOUT = Duration.minutes(10)

export const ProgressEvent = Schema.Struct({
  type: Schema.tag("generation-progress"),
  id: Schema.String,
  progress: Schema.optional(Schema.Number),
}).annotate({ identifier: "Generation.Event.Progress" })

export type Observation = Schema.Schema.Type<typeof ProgressEvent>

const isTerminal = (status: Status) => status.status !== "running"

/** Poll a started generation until it reaches a terminal status, then fetch the result. Fails with a `Timeout` reason on deadline. */
export const wait = <Response>(
  started: Started<Response>,
  options?: AwaitOptions,
): Effect.Effect<Response, AIError> => {
  const timeout = timeoutOf(options)
  const settled: Effect.Effect<unknown, AIError> = isTerminal(started.status)
    ? Effect.void
    : started.route.status.pipe(Effect.repeat({ schedule: schedule(options?.poll), until: isTerminal }))
  return settled.pipe(
    // Non-completed terminal states also go through `result` so the route can surface its provider failure body.
    Effect.flatMap(() => started.route.result),
    Effect.timeoutOrElse({ duration: timeout, orElse: () => timeoutError(started.id, timeout) }),
  )
}

/**
 * Progress observations of a started generation, then the expanded result. Each poll, each sleep between polls and the
 * result fetch are bounded by the time remaining until `poll.timeout`, so a hung request or a long interval fails the
 * stream at the deadline instead of stalling it. (`Stream.interruptWhen` would express this directly but deadlocks
 * under `TestClock` when the source completes while the timer sleeps.)
 */
export const resultEvents = <Response, A>(
  started: Started<Response>,
  expand: (response: Response) => ReadonlyArray<A>,
  options?: AwaitOptions,
): Stream.Stream<Observation | A, AIError> => {
  const timeout = timeoutOf(options)
  return Stream.unwrap(
    Clock.currentTimeMillis.pipe(
      Effect.map((start) => {
        const deadline = start + Duration.toMillis(timeout)
        const result = Stream.fromIterableEffect(
          within(started.route.result, started.id, timeout, deadline).pipe(Effect.map(expand)),
        )
        if (isTerminal(started.status)) return result
        const refresh = within(started.route.status, started.id, timeout, deadline)
        const spaced = schedule(options?.poll).pipe(
          Schedule.modifyDelay((meta) =>
            Effect.succeed(Duration.min(meta.duration, Duration.millis(Math.max(0, deadline - meta.now)))),
          ),
        )
        return Stream.fromEffectSchedule(refresh, spaced).pipe(
          Stream.takeUntil(isTerminal),
          Stream.filter((status) => status.status === "running"),
          Stream.map(
            (status): Observation => ({ type: "generation-progress", id: started.id, progress: status.progress }),
          ),
          Stream.concat(result),
        )
      }),
    ),
  )
}

const timeoutOf = (options: AwaitOptions | undefined) =>
  Duration.fromInputUnsafe(options?.poll?.timeout ?? DEFAULT_POLL_TIMEOUT)

const schedule = (poll: Poll | undefined) => Schedule.spaced(poll?.interval ?? DEFAULT_POLL_INTERVAL)

/**
 * Run `effect` within the time left until `deadline`. Fails before starting once the deadline has passed: a fast
 * request could otherwise win the zero-budget race and schedule another zero-delay poll.
 */
const within = <A>(effect: Effect.Effect<A, AIError>, id: string, timeout: Duration.Duration, deadline: number) =>
  Clock.currentTimeMillis.pipe(
    Effect.flatMap((now) =>
      now >= deadline
        ? Effect.fail(timeoutError(id, timeout))
        : effect.pipe(
            Effect.timeoutOrElse({
              duration: Duration.millis(deadline - now),
              orElse: () => Effect.fail(timeoutError(id, timeout)),
            }),
          ),
    ),
  )

const timeoutError = (id: string, timeout: Duration.Duration) =>
  new AIError({
    reason: new TimeoutError({
      message: `Generation ${id} did not finish within ${Duration.format(timeout)}`,
      timeoutMs: Math.min(Number.MAX_SAFE_INTEGER, Math.max(0, Math.ceil(Duration.toMillis(timeout)))),
    }),
  })
