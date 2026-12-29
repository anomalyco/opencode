import { Cause, Clock, Duration, Effect, Exit, Option, Schedule, Schema, Stream } from "effect"
import { AIError } from "./schema/errors.js"
import type { ApiKeyInput } from "./secret.js"

/** Options of a job call by ID (`status`, `result`, `cancel`): the call's own API key wins over the provider's. */
export interface JobOptions {
  readonly apiKey?: ApiKeyInput
}

/**
 * One status read of a submitted generation. `failed` carries the provider's failure, the same error `result` fails
 * with; `cancelled` and `expired` jobs will never have a result.
 */
export type Status<Error = AIError> =
  | {
      readonly status: "running"
      /** Normalized 0..1 when the provider reports progress. */
      readonly progress?: number
      /** Provider-defined render window, when a result is produced in segments. */
      readonly window?: number
      readonly totalWindows?: number
      readonly renderedSeconds?: number
      readonly etaSeconds?: number
      /** Provider-defined queue position and estimated queue wait time while queued. */
      readonly queuePosition?: number
      readonly queueWaitSeconds?: number
      /** Provider-defined render phase (e.g. `"refining"`), step, and refinement step progress. */
      readonly phase?: string
      readonly step?: number
      readonly totalSteps?: number
      readonly refineStep?: number
      readonly refineTotal?: number
      /** Progressive previews safe to play while the final result is still rendering. */
      readonly previewUrls?: readonly string[]
    }
  | { readonly status: "completed" }
  | { readonly status: "failed"; readonly error: Error }
  | { readonly status: "cancelled" }
  | { readonly status: "expired" }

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

/**
 * How a queued generation is polled. The Effect API takes any `Duration.Input`, where a number is milliseconds; the
 * Promise API takes milliseconds.
 */
export interface PollOptions<Time = Duration.Input> {
  /** Between status reads; 5 seconds by default. */
  readonly interval?: Time
  /** For the whole wait; 10 minutes by default. */
  readonly timeout?: Time
}

export interface AwaitOptions<Time = Duration.Input> {
  readonly poll?: PollOptions<Time>
}

/** `PollOptions` with its durations parsed and defaults applied. */
export interface Polling {
  readonly interval: Duration.Duration
  readonly timeout: Duration.Duration
}

const DEFAULT_POLLING: Polling = { interval: Duration.seconds(5), timeout: Duration.minutes(10) }

/** Parses `options.poll` before a job is submitted; a duration that does not parse fails as an invalid request. */
export const polling = (options?: AwaitOptions): Effect.Effect<Polling, AIError> =>
  Effect.all({
    interval: duration("interval", options?.poll?.interval ?? DEFAULT_POLLING.interval),
    timeout: duration("timeout", options?.poll?.timeout ?? DEFAULT_POLLING.timeout),
  })

const duration = (name: keyof PollOptions, input: Duration.Input) =>
  Option.match(Duration.fromInput(input), {
    onNone: () =>
      Effect.fail(
        new AIError({
          reason: new AIError.InvalidRequest({ message: `poll.${name} is not a valid duration: ${String(input)}` }),
        }),
      ),
    onSome: Effect.succeed,
  })

export const ProgressEvent = Schema.Struct({
  type: Schema.tag("generation-progress"),
  id: Schema.String,
  progress: Schema.optional(Schema.Number),
  window: Schema.optional(Schema.Number),
  totalWindows: Schema.optional(Schema.Number),
  renderedSeconds: Schema.optional(Schema.Number),
  etaSeconds: Schema.optional(Schema.Number),
  phase: Schema.optional(Schema.String),
  refineStep: Schema.optional(Schema.Number),
  refineTotal: Schema.optional(Schema.Number),
  previewUrls: Schema.optional(Schema.Array(Schema.String)),
}).annotate({ identifier: "Generation.Event.Progress" })

export type Observation = Schema.Schema.Type<typeof ProgressEvent>

const isTerminal = (status: Status) => status.status !== "running"

const CANCEL_TIMEOUT = Duration.seconds(5)

// Best-effort upstream cancellation on abort: interruptible so its own timeout can fire inside an uninterruptible
// finalizer, bounded so a hung cancel never stalls abort, and ignoring errors so it never masks the original abort.
const bestEffortCancel = (cancel: Effect.Effect<void, AIError>) =>
  Effect.interruptible(cancel).pipe(Effect.timeoutOption(CANCEL_TIMEOUT), Effect.ignore)

/** Poll a started generation until it reaches a terminal status, then fetch the result. Fails with a `Timeout` reason on deadline. */
export const wait = <Response>(
  started: Started<Response>,
  poll: Polling = DEFAULT_POLLING,
): Effect.Effect<Response, AIError> =>
  Effect.suspend(() => {
    let terminal = isTerminal(started.status)
    const status = started.route.status.pipe(
      Effect.tap((current) =>
        Effect.sync(() => {
          if (isTerminal(current)) terminal = true
        }),
      ),
    )
    const settled: Effect.Effect<unknown, AIError> = terminal
      ? Effect.void
      : status.pipe(Effect.repeat({ schedule: Schedule.spaced(poll.interval), until: isTerminal }))
    const finish = settled.pipe(
      // Non-completed terminal states also go through `result` so the route can surface its provider failure body.
      Effect.flatMap(() => started.route.result),
      Effect.timeoutOrElse({ duration: poll.timeout, orElse: () => timeoutError(started.id, poll.timeout) }),
    )
    const cancel = started.route.cancel
    if (cancel === undefined) return finish
    return finish.pipe(Effect.onInterrupt(() => (terminal ? Effect.void : bestEffortCancel(cancel))))
  })

/**
 * Progress observations of a started generation, then the expanded result. Each poll, each sleep between polls and the
 * result fetch are bounded by the time remaining until `poll.timeout`, so a hung request or a long interval fails the
 * stream at the deadline instead of stalling it. (`Stream.interruptWhen` would express this directly but deadlocks
 * under `TestClock` when the source completes while the timer sleeps.)
 */
export const resultEvents = <Response, A>(
  started: Started<Response>,
  expand: (response: Response) => ReadonlyArray<A>,
  poll: Polling = DEFAULT_POLLING,
): Stream.Stream<Observation | A, AIError> => {
  const timeout = poll.timeout
  return Stream.unwrap(
    Clock.currentTimeMillis.pipe(
      Effect.map((start) => {
        const deadline = start + Duration.toMillis(timeout)
        const result = Stream.fromIterableEffect(
          within(started.route.result, started.id, timeout, deadline).pipe(Effect.map(expand)),
        )
        if (isTerminal(started.status)) return result
        let terminal = false
        const refresh = within(started.route.status, started.id, timeout, deadline).pipe(
          Effect.tap((status) =>
            Effect.sync(() => {
              if (isTerminal(status)) terminal = true
            }),
          ),
        )
        const spaced = Schedule.spaced(poll.interval).pipe(
          Schedule.modifyDelay((meta) =>
            Effect.succeed(Duration.min(meta.duration, Duration.millis(Math.max(0, deadline - meta.now)))),
          ),
        )
        const stream = Stream.fromEffectSchedule(refresh, spaced).pipe(
          Stream.takeUntil(isTerminal),
          Stream.filter((status) => status.status === "running"),
          Stream.map(
            (status): Observation => ({
              type: "generation-progress",
              id: started.id,
              progress: status.progress,
              ...(status.window === undefined ? {} : { window: status.window }),
              ...(status.totalWindows === undefined ? {} : { totalWindows: status.totalWindows }),
              ...(status.renderedSeconds === undefined ? {} : { renderedSeconds: status.renderedSeconds }),
              ...(status.etaSeconds === undefined ? {} : { etaSeconds: status.etaSeconds }),
              ...(status.phase === undefined ? {} : { phase: status.phase }),
              ...(status.refineStep === undefined ? {} : { refineStep: status.refineStep }),
              ...(status.refineTotal === undefined ? {} : { refineTotal: status.refineTotal }),
              ...(status.previewUrls === undefined ? {} : { previewUrls: status.previewUrls }),
            }),
          ),
          Stream.concat(result),
        )
        const cancel = started.route.cancel
        if (cancel === undefined) return stream
        return Stream.onExit(stream, (exit) =>
          !terminal && (Exit.isSuccess(exit) || Cause.hasInterruptsOnly(exit.cause))
            ? bestEffortCancel(cancel)
            : Effect.void,
        )
      }),
    ),
  )
}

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
    reason: new AIError.Timeout({
      message: `Generation ${id} did not finish within ${Duration.format(timeout)}`,
      scope: "poll",
      timeoutMs: Math.min(Number.MAX_SAFE_INTEGER, Math.max(0, Math.ceil(Duration.toMillis(timeout)))),
    }),
  })
