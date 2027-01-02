export * as ModelRetry from "./model-retry.js"

import { AIError, Retry } from "@opencode/ai/effect"
import { Clock, Duration, Effect, Pull, Schedule } from "effect"

interface Input {
  readonly cause: AIError
  readonly retry: boolean
  /** Session turns wait out a usage window; one-shot calls fail instead. */
  readonly pauseForUsage?: boolean
}

/** The longest usage window a session waits out. A longer one fails the step at once. */
const USAGE_WINDOW_MAX = Duration.toMillis("7 days")
/** Usage-window pauses one step may take, so a window that keeps refusing cannot hold a session forever. */
const MAX_USAGE_PAUSES = 3
/** Provider-requested waits above this are usage windows (paused for), not throttles (retried quickly). */
const RETRY_AFTER_MAX = Duration.toMillis("15 minutes")

// Exponential from 2s capped at 10s per gap, for 10 retries, honoring `retryAfterMs` up to 15 minutes.
// `shouldRetry` stays open so `policy` still yields `{ retry: false }` to the `session.retry` plugin hook
// for non-retryable errors and past the timeout cap.
const schedule = Retry.schedule({ maxRetries: 10, maxDelay: "15 minutes", shouldRetry: () => true })

// This machine has no network path to the provider: the host name didn't resolve, or there is no route or interface.
// While that lasts every attempt fails before reaching the provider, and the outage behind it (a router restart, a
// dropped VPN, a laptop between networks) usually outlasts the general allowance, so these retry on their own budget:
// exponential from 2s capped at 30s per gap, for up to an hour after the first one. A refused connection is left out:
// something answered, so it is the server's state.
const UNREACHABLE_CODES = new Set(["ENOTFOUND", "EAI_AGAIN", "ENETUNREACH", "EHOSTUNREACH", "ENETDOWN"])
export const UNREACHABLE_WINDOW = Duration.hours(1)
const UNREACHABLE_GAP_MAX = 30_000

/** Whether the failure says this machine has no network path to the provider's host. */
export const isUnreachable = (error: AIError) =>
  error.reason._tag === "Network" && error.reason.code !== undefined && UNREACHABLE_CODES.has(error.reason.code)

// A certificate failure is permanent until the trust store changes, so another attempt cannot fix it.
const CERTIFICATE_FAILURE =
  /(?:ERR_CERT_|ERR_TLS_CERT_|DEPTH_ZERO_SELF_SIGNED_CERT|SELF_SIGNED_CERT_IN_CHAIN|UNABLE_TO_VERIFY_LEAF_SIGNATURE|UNABLE_TO_GET_ISSUER_CERT|CERT_HAS_EXPIRED|CERT_NOT_YET_VALID|CERT_SIGNATURE_FAILURE|CERT_REVOKED|HOSTNAME_MISMATCH|UNKNOWN_CA|certificate verify failed|self[ -]signed certificate)/i

/** Whether the failure is certificate validation that another attempt cannot fix. */
export const isCertificateFailure = (reason: AIError["reason"]) =>
  reason._tag === "Network" && CERTIFICATE_FAILURE.test(`${reason.code ?? ""} ${reason.message}`)

const unreachableSchedule = Schedule.max([
  Schedule.min([Schedule.exponential("2 seconds"), Schedule.spaced(Duration.millis(UNREACHABLE_GAP_MAX))]),
  Schedule.during(UNREACHABLE_WINDOW),
]).pipe(
  Schedule.jittered,
  Schedule.setInputType<Input>(),
  // Jitter scales the capped gap by up to 1.2, so cap it again after.
  Schedule.modifyDelay(({ duration }) =>
    Effect.succeed(Duration.millis(Math.min(Math.ceil(Duration.toMillis(duration)), UNREACHABLE_GAP_MAX))),
  ),
)

// A timed-out attempt already waited minutes before failing, so the general allowance would let a
// dead provider hold a call for most of an hour. Cap those attempts well below it.
const MAX_TIMEOUT_RETRIES = 3

// A wait beyond the transient cap is a usage window, such as a five-hour or weekly allowance, not a throttle: retries
// inside the cap would only be refused until it resets. The reset is the provider's retry-after, or the Go window
// reset that OpenCode Console names in its refusal.
const usageWindowWait = (input: Input, now: number) => {
  if (input.pauseForUsage !== true) return undefined
  const reason = input.cause.reason
  if (reason._tag !== "RateLimit" && reason._tag !== "QuotaExceeded") return undefined
  // Waiting does not help this refusal: switching models does, as QuotaExceeded.isRetryable already says.
  if (reason.body?.includes("FreeLimitGoActiveError")) return undefined
  const wait = input.cause.retryAfterMs ?? goResetInBody(reason.body, now)
  return wait !== undefined && wait > RETRY_AFTER_MAX ? wait : undefined
}

// Only OpenCode Go's rolling windows are paused for. A budget's reset is a spending decision, so it still fails.
const goResetInBody = (body: string | undefined, now: number) => {
  if (body === undefined || !body.includes("GoUsageLimitError")) return undefined
  const reset = /"resetsAt"\s*:\s*"([^"]+)"/.exec(body)?.[1]
  if (reset === undefined) return undefined
  const at = Date.parse(reset)
  return Number.isNaN(at) ? undefined : Math.max(0, at - now)
}

export const policy = Effect.gen(function* () {
  const step = yield* Schedule.toStep(schedule)
  const unreachable = yield* Schedule.toStep(unreachableSchedule)
  let attempt = 1
  let timeouts = 0
  let pauses = 0
  return (input: Input) =>
    Effect.gen(function* () {
      if (isCertificateFailure(input.cause.reason)) return undefined
      const now = yield* Clock.currentTimeMillis
      const usageWait = usageWindowWait(input, now)
      // Waiting out the window is what makes the retry worthwhile, so the proposed `input.retry` does not apply. The
      // transient allowance is untouched, so a short throttle later in the same step still gets its retries.
      if (usageWait !== undefined) {
        attempt++
        pauses++
        return {
          attempt,
          delay: Math.ceil(usageWait),
          retry: usageWait <= USAGE_WINDOW_MAX && pauses <= MAX_USAGE_PAUSES,
        }
      }
      // Unreachable failures don't spend the general allowance, so a flaky link that also drops streams keeps it.
      const next = yield* (
        input.retry && isUnreachable(input.cause) ? unreachable(now, input) : step(now, input.cause)
      ).pipe(Pull.catchDone(() => Effect.succeed(undefined)))
      if (!next) return undefined
      const [, duration] = next
      attempt++
      if (input.cause.reason._tag === "Timeout") timeouts++
      return {
        attempt,
        delay: Math.ceil(Duration.toMillis(duration)),
        retry: input.retry && timeouts <= MAX_TIMEOUT_RETRIES,
      }
    })
})

/** Retry a buffered model call from scratch; failed attempts never contribute to its returned output. */
export const retry = <A, R>(effect: Effect.Effect<A, AIError, R>) =>
  Effect.gen(function* () {
    const decide = yield* policy
    while (true) {
      const result = yield* Effect.result(effect)
      if (result._tag === "Success") return result.success
      const decision = yield* decide({ cause: result.failure, retry: result.failure.isRetryable })
      if (!decision?.retry) return yield* result.failure
      yield* Effect.sleep(Duration.millis(decision.delay))
    }
  })

// One-shot generations (stateless text, images, decisions) can be billed per attempt, so they retry only failures
// the provider never ran, a few times, with the same backoff and retry-after handling.
const ONE_SHOT_RETRIES = 3
// Only codes that fail before a connection exists: a dropped interface or route can also fail a response already being read.
const NOT_SENT_CODES = new Set(["ECONNREFUSED", "ENOTFOUND", "EAI_AGAIN"])

const notRun = (error: AIError) => {
  if (error.reason._tag === "ContentFilter") return false
  if (error.reason.http !== undefined && error.reason.http.status >= 400) {
    const hint = error.reason.http.headers["x-should-retry"]
    if (hint === "true" || hint === "false") return hint === "true"
  }
  const reason = error.reason
  if (reason._tag === "RateLimit") return true
  if (reason._tag === "Provider") return reason.http?.status === 503 || reason.http?.status === 529
  if (reason._tag === "Network")
    return reason.delivery === "not-sent" || (reason.code !== undefined && NOT_SENT_CODES.has(reason.code))
  return false
}

/** Retry a one-shot call only when the provider clearly didn't run it: rate limits, overload, unreachable hosts. */
export const retryOneShot = <A, R>(effect: Effect.Effect<A, AIError, R>) =>
  Effect.gen(function* () {
    const decide = yield* policy
    let retries = 0
    while (true) {
      const result = yield* Effect.result(effect)
      if (result._tag === "Success") return result.success
      const decision = yield* decide({ cause: result.failure, retry: notRun(result.failure) })
      if (!decision?.retry || retries++ >= ONE_SHOT_RETRIES) return yield* result.failure
      yield* Effect.sleep(Duration.millis(decision.delay))
    }
  })
