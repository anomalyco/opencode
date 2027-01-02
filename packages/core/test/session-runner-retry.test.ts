import { describe, expect, test } from "bun:test"
import { AIError, HttpContext } from "@opencode/ai/effect"
import { ModelRetry } from "@opencode/core/model-retry"
import { Agent } from "@opencode/schema/agent"
import { Model } from "@opencode/schema/model"
import { Provider } from "@opencode/core/provider"
import { SessionSchema } from "@opencode/core/session/schema"
import { SessionRunnerRetry } from "@opencode/core/session/runner/retry"
import { toSessionError } from "@opencode/core/session/to-session-error"
import { Clock, Duration, Effect } from "effect"
import { TestClock } from "effect/testing"
import { it } from "./lib/effect"

const timeout = new AIError({
  reason: new AIError.Timeout({ message: "Timed out", operation: "request" }),
})
const internal = new AIError({ reason: new AIError.Provider({ problem: "internal", message: "internal" }) })
const dnsFailure = new AIError({
  reason: new AIError.Network({
    message: "getaddrinfo ENOTFOUND opencode.ai",
    transport: "http",
    operation: "request",
    code: "ENOTFOUND",
    url: "https://opencode.ai/zen/v1/responses",
  }),
})
const refused = new AIError({
  reason: new AIError.Network({
    message: "Unable to connect",
    transport: "http",
    operation: "request",
    code: "ECONNREFUSED",
  }),
})
const certificate = new AIError({
  reason: new AIError.Network({
    message: "DEPTH_ZERO_SELF_SIGNED_CERT: self signed certificate",
    transport: "http",
    operation: "request",
    code: "DEPTH_ZERO_SELF_SIGNED_CERT",
  }),
})

const input = (cause: AIError, pauseForUsage = false) => ({
  cause,
  error: toSessionError(cause),
  agent: Agent.ID.make("build"),
  model: Model.Ref.make({ id: Model.ID.make("model"), providerID: Provider.ID.make("provider") }),
  hook: () => Effect.void,
  retry: cause.isRetryable,
  pauseForUsage,
})

// Decisions for `count` consecutive failures of the same cause within one step.
const decisions = (cause: AIError, count: number) =>
  Effect.gen(function* () {
    const policy = yield* SessionRunnerRetry.policy(SessionSchema.ID.make("ses_retry"))
    const results: boolean[] = []
    for (let i = 0; i < count; i++) results.push((yield* policy(input(cause))).retry)
    return results
  })

describe("SessionRunnerRetry.policy", () => {
  it.effect("stops retrying transport timeouts after three attempts", () =>
    Effect.gen(function* () {
      expect(yield* decisions(timeout, 4)).toEqual([true, true, true, false])
    }),
  )

  it.effect("keeps the general allowance for other transient failures", () =>
    Effect.gen(function* () {
      expect(yield* decisions(internal, 11)).toEqual([...Array(10).fill(true), false])
    }),
  )

  it.effect("keeps retrying an unreachable host for an hour with gaps of at most 30 seconds", () =>
    Effect.gen(function* () {
      const policy = yield* SessionRunnerRetry.policy(SessionSchema.ID.make("ses_retry"))
      const started = yield* Clock.currentTimeMillis
      const delays: number[] = []
      while (true) {
        const decision = yield* policy(input(dnsFailure))
        if (!decision.retry) break
        delays.push(decision.delay)
        yield* TestClock.adjust(Duration.millis(decision.delay))
      }
      const waited = (yield* Clock.currentTimeMillis) - started
      expect(delays.length).toBeGreaterThan(100)
      expect(Math.max(...delays)).toBeLessThanOrEqual(30_000)
      expect(waited).toBeGreaterThanOrEqual(Duration.toMillis(ModelRetry.UNREACHABLE_WINDOW))
      expect(waited).toBeLessThanOrEqual(Duration.toMillis(ModelRetry.UNREACHABLE_WINDOW) + 30_000)
    }),
  )

  it.effect("keeps a refused connection on the general allowance", () =>
    Effect.gen(function* () {
      expect(ModelRetry.isUnreachable(refused)).toBe(false)
      expect(yield* decisions(refused, 11)).toEqual([...Array(10).fill(true), false])
    }),
  )

  it.effect("doesn't retry a certificate failure even when the transport marks it retryable", () =>
    Effect.gen(function* () {
      expect(certificate.isRetryable).toBe(false)
      const policy = yield* SessionRunnerRetry.policy(SessionSchema.ID.make("ses_retry"))
      expect((yield* policy({ ...input(certificate), retry: true })).retry).toBe(false)
    }),
  )

  it.effect("doesn't spend the general allowance on an unreachable host", () =>
    Effect.gen(function* () {
      const policy = yield* SessionRunnerRetry.policy(SessionSchema.ID.make("ses_retry"))
      for (let i = 0; i < 20; i++) expect((yield* policy(input(dnsFailure))).retry).toBe(true)
      const results: boolean[] = []
      for (let i = 0; i < 11; i++) results.push((yield* policy(input(internal))).retry)
      expect(results).toEqual([...Array(10).fill(true), false])
    }),
  )
})

const FIVE_HOURS = Duration.toMillis("5 hours")
const usageWindow = (retryAfterMs: number) =>
  new AIError({ reason: new AIError.RateLimit({ message: "Usage limit reached", retryAfterMs }) })

describe("SessionRunnerRetry.policy usage windows", () => {
  it.effect("waits out a five-hour window instead of retrying through it", () =>
    Effect.gen(function* () {
      const policy = yield* SessionRunnerRetry.policy(SessionSchema.ID.make("ses_retry"))
      expect(yield* policy(input(usageWindow(FIVE_HOURS), true))).toMatchObject({ retry: true, delay: FIVE_HOURS })
    }),
  )

  it.effect("keeps the fifteen-minute cap when the step doesn't pause for usage", () =>
    Effect.gen(function* () {
      const policy = yield* SessionRunnerRetry.policy(SessionSchema.ID.make("ses_retry"))
      expect(yield* policy(input(usageWindow(FIVE_HOURS)))).toMatchObject({
        retry: true,
        delay: Duration.toMillis("15 minutes"),
      })
    }),
  )

  it.effect("pauses a quota window with a reset even when its retry isn't proposed", () =>
    Effect.gen(function* () {
      const policy = yield* SessionRunnerRetry.policy(SessionSchema.ID.make("ses_retry"))
      const quota = new AIError({
        reason: new AIError.QuotaExceeded({ message: "Usage limit reached", retryAfterMs: FIVE_HOURS }),
      })
      expect(yield* policy({ ...input(quota, true), retry: false })).toMatchObject({ retry: true, delay: FIVE_HOURS })
    }),
  )

  it.effect("fails a window longer than a week at once", () =>
    Effect.gen(function* () {
      const policy = yield* SessionRunnerRetry.policy(SessionSchema.ID.make("ses_retry"))
      expect(yield* policy(input(usageWindow(Duration.toMillis("8 days")), true))).toMatchObject({ retry: false })
    }),
  )

  it.effect("stops pausing after three windows in one step", () =>
    Effect.gen(function* () {
      const policy = yield* SessionRunnerRetry.policy(SessionSchema.ID.make("ses_retry"))
      const results: boolean[] = []
      for (let i = 0; i < 4; i++) results.push((yield* policy(input(usageWindow(FIVE_HOURS), true))).retry)
      expect(results).toEqual([true, true, true, false])
    }),
  )

  it.effect("pauses until the Go window reset named in the refusal when no retry-after is sent", () =>
    Effect.gen(function* () {
      const policy = yield* SessionRunnerRetry.policy(SessionSchema.ID.make("ses_retry"))
      const now = yield* Clock.currentTimeMillis
      const reset = new Date(now + FIVE_HOURS).toISOString()
      const cause = new AIError({
        reason: new AIError.QuotaExceeded({
          message: "OpenCode Go 5 hour usage limit reached",
          body: JSON.stringify({ error: { type: "GoUsageLimitError", resetsAt: reset } }),
        }),
      })
      const decision = yield* policy({ ...input(cause, true), retry: false })
      expect(decision.retry).toBe(true)
      expect(decision.retry && decision.delay).toBeGreaterThan(FIVE_HOURS - 60_000)
      expect(decision.retry && decision.delay).toBeLessThanOrEqual(FIVE_HOURS)
    }),
  )

  it.effect("doesn't pause a budget whose reset is named in the refusal", () =>
    Effect.gen(function* () {
      const policy = yield* SessionRunnerRetry.policy(SessionSchema.ID.make("ses_retry"))
      const now = yield* Clock.currentTimeMillis
      const reset = new Date(now + FIVE_HOURS).toISOString()
      const cause = new AIError({
        reason: new AIError.QuotaExceeded({
          message: "Workspace usage limit reached",
          body: JSON.stringify({ error: { type: "BudgetLimitError", resetsAt: reset } }),
        }),
      })
      expect(yield* policy({ ...input(cause, true), retry: false })).toMatchObject({ retry: false })
    }),
  )

  it.effect("doesn't pause a Go-active refusal, which switching models fixes", () =>
    Effect.gen(function* () {
      const policy = yield* SessionRunnerRetry.policy(SessionSchema.ID.make("ses_retry"))
      const cause = new AIError({
        reason: new AIError.QuotaExceeded({
          message: "Free limit reached",
          retryAfterMs: FIVE_HOURS,
          body: JSON.stringify({ error: { type: "FreeLimitGoActiveError" } }),
        }),
      })
      expect(yield* policy({ ...input(cause, true), retry: false })).toMatchObject({ retry: false })
    }),
  )
})

describe("ModelRetry.retryOneShot", () => {
  it.effect("doesn't replay a call whose response was cut off by the network going down", () =>
    Effect.gen(function* () {
      let calls = 0
      const cutOff = new AIError({
        reason: new AIError.Network({
          message: "Network is down",
          transport: "http",
          operation: "read",
          code: "ENETDOWN",
        }),
      })
      yield* ModelRetry.retryOneShot(Effect.suspend(() => (calls++, Effect.fail(cutOff)))).pipe(Effect.flip)
      expect(calls).toBe(1)
    }),
  )

  it.effect("doesn't replay a call cut off after a successful response that said to retry", () =>
    Effect.gen(function* () {
      let calls = 0
      const cutOff = new AIError({
        reason: new AIError.Network({
          message: "Connection lost while reading the response: ECONNRESET",
          transport: "http",
          operation: "read",
          code: "ECONNRESET",
          http: new HttpContext({ url: "https://example.com", status: 200, headers: { "x-should-retry": "true" } }),
        }),
      })
      yield* ModelRetry.retryOneShot(Effect.suspend(() => (calls++, Effect.fail(cutOff)))).pipe(Effect.flip)
      expect(calls).toBe(1)
    }),
  )
})

describe("toSessionError", () => {
  test("names the network when the provider's host can't be reached", () => {
    expect(toSessionError(dnsFailure)).toEqual({
      type: "provider.transport",
      message: "Can't reach opencode.ai. Check the network connection. (getaddrinfo ENOTFOUND opencode.ai)",
    })
    expect(toSessionError(refused)).toEqual({ type: "provider.transport", message: "Unable to connect" })
  })

  test("explains the stale trust store on a certificate failure", () => {
    expect(toSessionError(certificate).message).toContain("opencode service restart")
  })
})
