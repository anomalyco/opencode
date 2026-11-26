import { describe, expect } from "bun:test"
import { Cause, Clock, Deferred, Duration, Effect, Exit, Fiber } from "effect"
import { HttpClient, HttpClientError, HttpClientRequest, HttpClientResponse } from "effect/http"
import { TestClock } from "effect/testing"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { SharedCache } from "@opencode/core/shared-cache"
import { testEffect } from "./lib/effect"

const it = testEffect(AppNodeBuilder.build(SharedCache.node))

const request = HttpClientRequest.get("https://models.example/v1")
const status = (code: number, headers?: Record<string, string>) =>
  HttpClient.filterStatusOk(
    HttpClient.make((request) =>
      Effect.succeed(HttpClientResponse.fromWeb(request, new Response(null, { status: code, headers }))),
    ),
  )
    .execute(request)
    .pipe(Effect.flip)

describe("SharedCache", () => {
  it.effect("counts network errors, timeouts and 408, 429 or 5xx as transient, and nothing else", () =>
    Effect.gen(function* () {
      const reason = (value: HttpClientError.HttpClientError["reason"]) =>
        new HttpClientError.HttpClientError({ reason: value })
      expect(SharedCache.transient(reason(new HttpClientError.TransportError({ request })))).toBe(true)
      expect(SharedCache.transient(new Cause.TimeoutError())).toBe(true)
      expect(SharedCache.transient(yield* status(503))).toBe(true)
      expect(SharedCache.transient(yield* status(429))).toBe(true)
      expect(SharedCache.transient(yield* status(401))).toBe(false)
      expect(SharedCache.transient(yield* status(404))).toBe(false)
      expect(SharedCache.transient(reason(new HttpClientError.InvalidUrlError({ request })))).toBe(false)
      expect(SharedCache.transient(new TypeError("fetch failed"))).toBe(false)
    }),
  )

  it.effect("joins a running load, refreshes after the caller's interval, and forces without overlapping", () =>
    Effect.gen(function* () {
      const cache = yield* SharedCache.Service
      const loads = { a: 0, b: 0 }
      const gate = yield* Deferred.make<void>()
      const get = (key: "a" | "b", options: { interval?: Duration.Input; force?: boolean } = {}) =>
        cache.get({ key, ...options, load: Deferred.await(gate).pipe(Effect.map(() => `${key}${++loads[key]}`)) })

      const joined = yield* Effect.all([get("a"), get("a", { force: true }), get("b")], {
        concurrency: "unbounded",
      }).pipe(Effect.forkChild({ startImmediately: true }))
      yield* Deferred.succeed(gate, undefined)
      expect(yield* Fiber.join(joined)).toEqual(["a1", "a1", "b1"])

      yield* TestClock.adjust("5 minutes")
      expect(yield* get("a")).toBe("a1")
      expect(yield* get("a", { interval: "1 minute" })).toBe("a2")
      expect(yield* get("a", { force: true })).toBe("a3")
      yield* TestClock.adjust("10 minutes")
      expect(yield* get("b")).toBe("b2")
      expect(loads).toEqual({ a: 3, b: 2 })
    }),
  )

  it.effect("retries cold transient failures, skips retries on warm refresh, and keeps the last list", () =>
    Effect.gen(function* () {
      const cache = yield* SharedCache.Service
      const remote = { results: [] as unknown[], loads: 0 }
      const get = (force?: boolean) =>
        cache.get({
          key: "models",
          force,
          load: Effect.suspend(() => {
            remote.loads++
            const result = remote.results.shift()
            return typeof result === "string" ? Effect.succeed(result) : Effect.fail(result)
          }),
        })
      const timeout = new Cause.TimeoutError()

      remote.results = [401]
      expect(yield* Effect.flip(get())).toBe(401)
      yield* TestClock.adjust("9 minutes")
      expect(yield* Effect.flip(get())).toBe(401)
      remote.results = [timeout, timeout, "list"]
      const flaky = yield* get(true).pipe(Effect.forkChild({ startImmediately: true }))
      // Jittered exponential backoff: up to 1.2s, then up to 2.4s.
      yield* Effect.yieldNow.pipe(Effect.andThen(TestClock.adjust("1200 millis")))
      yield* Effect.yieldNow.pipe(Effect.andThen(TestClock.adjust("2400 millis")))
      expect(yield* Fiber.join(flaky)).toBe("list")
      expect(remote.loads).toBe(4)

      // A warm refresh does not retry transient failures in-flight, avoiding retry storms during stalls.
      remote.results = [401, timeout]
      expect(yield* get(true)).toBe("list")
      expect(yield* get(true)).toBe("list")
      expect(yield* get()).toBe("list")
      expect(remote.loads).toBe(6)
    }),
  )

  it.effect(
    "backs off across consecutive transient failures up to 30m, resets on success or non-transient error, and measures from completion",
    () =>
      Effect.gen(function* () {
        const cache = yield* SharedCache.Service
        const auth = yield* status(401)
        const remote = { outcome: "ok" as "ok" | "slow-timeout" | "auth", loads: 0 }
        const get = (force?: boolean) =>
          cache.get({
            key: "config",
            interval: "5 minutes",
            force,
            load: Effect.gen(function* () {
              remote.loads++
              if (remote.outcome === "ok") return `v${remote.loads}`
              if (remote.outcome === "auth") return yield* Effect.fail(auth)
              yield* Effect.sleep("5 seconds")
              return yield* Effect.fail(new Cause.TimeoutError())
            }),
          })

        expect(yield* get()).toBe("v1")
        remote.outcome = "slow-timeout"

        // 1st transient failure on warm refresh: 1 attempt, cooldown 5 minutes from completion.
        yield* TestClock.adjust("5 minutes")
        const fail1 = yield* get().pipe(Effect.forkChild({ startImmediately: true }))
        yield* Effect.yieldNow.pipe(Effect.andThen(TestClock.adjust("5 seconds")))
        expect(yield* Fiber.join(fail1)).toBe("v1")
        expect(remote.loads).toBe(2)

        // Still inside 5-minute cooldown measured from completion (not start).
        yield* TestClock.adjust("298 seconds")
        expect(yield* get()).toBe("v1")
        expect(remote.loads).toBe(2)

        // 2nd consecutive transient failure: backs off to 10 minutes.
        yield* TestClock.adjust("2 seconds")
        const fail2 = yield* get().pipe(Effect.forkChild({ startImmediately: true }))
        yield* Effect.yieldNow.pipe(Effect.andThen(TestClock.adjust("5 seconds")))
        expect(yield* Fiber.join(fail2)).toBe("v1")
        expect(remote.loads).toBe(3)

        yield* TestClock.adjust("9 minutes")
        expect(yield* get()).toBe("v1")
        expect(remote.loads).toBe(3)

        // 3rd consecutive transient failure: backs off to 20 minutes.
        yield* TestClock.adjust("1 minute")
        const fail3 = yield* get().pipe(Effect.forkChild({ startImmediately: true }))
        yield* Effect.yieldNow.pipe(Effect.andThen(TestClock.adjust("5 seconds")))
        expect(yield* Fiber.join(fail3)).toBe("v1")
        expect(remote.loads).toBe(4)

        yield* TestClock.adjust("19 minutes")
        expect(yield* get()).toBe("v1")
        expect(remote.loads).toBe(4)

        // 4th consecutive transient failure: capped at 30 minutes (not 40).
        yield* TestClock.adjust("1 minute")
        const fail4 = yield* get().pipe(Effect.forkChild({ startImmediately: true }))
        yield* Effect.yieldNow.pipe(Effect.andThen(TestClock.adjust("5 seconds")))
        expect(yield* Fiber.join(fail4)).toBe("v1")
        expect(remote.loads).toBe(5)

        yield* TestClock.adjust("29 minutes")
        expect(yield* get()).toBe("v1")
        expect(remote.loads).toBe(5)

        // Non-transient failure resets backoff back to the base 5-minute interval.
        remote.outcome = "auth"
        yield* TestClock.adjust("1 minute")
        expect(yield* get()).toBe("v1")
        expect(remote.loads).toBe(6)

        // Backoff builds again, and `force: true` bypasses it and resets on success.
        remote.outcome = "slow-timeout"
        yield* TestClock.adjust("5 minutes")
        const fail5 = yield* get().pipe(Effect.forkChild({ startImmediately: true }))
        yield* Effect.yieldNow.pipe(Effect.andThen(TestClock.adjust("5 seconds")))
        expect(yield* Fiber.join(fail5)).toBe("v1")
        expect(remote.loads).toBe(7)

        remote.outcome = "ok"
        expect(yield* get(true)).toBe("v8")
        expect(remote.loads).toBe(8)
        yield* TestClock.adjust("5 minutes")
        expect(yield* get()).toBe("v9")
        expect(remote.loads).toBe(9)
      }),
  )

  it.effect("skips cold in-flight retries after a key has already failed transiently", () =>
    Effect.gen(function* () {
      const cache = yield* SharedCache.Service
      const remote = { loads: 0 }
      const get = () =>
        cache.get({
          key: "cold-outage",
          interval: "5 minutes",
          load: Effect.suspend(() => {
            remote.loads++
            return Effect.fail(new Cause.TimeoutError())
          }),
        })

      // First cold load attempts once plus 2 jittered retries (3 loads).
      const first = yield* Effect.flip(get()).pipe(Effect.forkChild({ startImmediately: true }))
      yield* Effect.yieldNow.pipe(Effect.andThen(TestClock.adjust("1200 millis")))
      yield* Effect.yieldNow.pipe(Effect.andThen(TestClock.adjust("2400 millis")))
      expect(yield* Fiber.join(first)).toBeInstanceOf(Cause.TimeoutError)
      expect(remote.loads).toBe(3)

      // Next cold probe after cooldown sends only 1 request (no fast retry burst).
      yield* TestClock.adjust("5 minutes")
      expect(yield* Effect.flip(get())).toBeInstanceOf(Cause.TimeoutError)
      expect(remote.loads).toBe(4)
    }),
  )

  it.effect("honors Retry-After delta seconds, HTTP dates, and 15-minute clamp without fast-retrying", () =>
    Effect.gen(function* () {
      const cache = yield* SharedCache.Service
      const limited = yield* status(429, { "retry-after": "60" })
      const remote = { error: limited as unknown, loads: 0 }
      const get = (interval: Duration.Input) =>
        cache.get({
          key: "rate-limited",
          interval,
          load: Effect.suspend(() => {
            remote.loads++
            return remote.error ? Effect.fail(remote.error) : Effect.succeed("ok")
          }),
        })

      // Cold 429 with Retry-After does not immediately retry 1s later.
      expect(yield* Effect.flip(get("30 seconds"))).toBe(limited)
      expect(remote.loads).toBe(1)

      // Even after the caller's 30s interval passes, Retry-After (60s) still holds.
      yield* TestClock.adjust("45 seconds")
      expect(yield* Effect.flip(get("30 seconds"))).toBe(limited)
      expect(remote.loads).toBe(1)

      // HTTP-date Retry-After is parsed relative to completion time.
      yield* TestClock.adjust("15 seconds")
      const now = yield* Clock.currentTimeMillis
      const dated = yield* status(429, { "retry-after": new Date(now + 90_000).toUTCString() })
      remote.error = dated
      expect(yield* Effect.flip(get("30 seconds"))).toBe(dated)
      expect(remote.loads).toBe(2)
      yield* TestClock.adjust("89 seconds")
      expect(yield* Effect.flip(get("30 seconds"))).toBe(dated)
      expect(remote.loads).toBe(2)

      // Excessive Retry-After is clamped to 15 minutes.
      yield* TestClock.adjust("1 second")
      const huge = yield* status(429, { "retry-after": "3600" })
      remote.error = huge
      expect(yield* Effect.flip(get("30 seconds"))).toBe(huge)
      expect(remote.loads).toBe(3)
      yield* TestClock.adjust("14 minutes")
      expect(yield* Effect.flip(get("30 seconds"))).toBe(huge)
      expect(remote.loads).toBe(3)

      remote.error = undefined
      yield* TestClock.adjust("1 minute")
      expect(yield* get("30 seconds")).toBe("ok")
      expect(remote.loads).toBe(4)
    }),
  )

  it.effect("never keeps interrupts or defects, and an interrupted caller leaves the load to the others", () =>
    Effect.gen(function* () {
      const cache = yield* SharedCache.Service
      const gate = yield* Deferred.make<void>()
      const loads = { count: 0 }
      const get = (load: Effect.Effect<number>) =>
        cache.get({
          key: "models",
          load: Effect.suspend(() => {
            loads.count++
            return load
          }),
        })

      const first = yield* get(Deferred.await(gate).pipe(Effect.as(1))).pipe(
        Effect.forkChild({ startImmediately: true }),
      )
      const second = yield* get(Effect.succeed(2)).pipe(Effect.forkChild({ startImmediately: true }))
      yield* Effect.yieldNow
      yield* Fiber.interrupt(first)
      yield* Deferred.succeed(gate, undefined)
      expect(yield* Fiber.join(second)).toBe(1)

      yield* TestClock.adjust("10 minutes")
      expect(Exit.hasDies(yield* Effect.exit(get(Effect.die("bug"))))).toBe(true)
      expect(Exit.hasInterrupts(yield* Effect.exit(get(Effect.interrupt)))).toBe(true)
      expect(yield* get(Effect.succeed(3))).toBe(3)
      expect(loads.count).toBe(4)
    }),
  )

  it.effect("drops entries unread for 24 hours, never one still in use or loading", () =>
    Effect.gen(function* () {
      const cache = yield* SharedCache.Service
      const loads = { idle: 0, used: 0, daily: 0, slow: 0 }
      const once = (key: keyof typeof loads) =>
        Effect.suspend(() => (++loads[key] === 1 ? Effect.succeed(key) : Effect.fail("offline")))
      const gate = yield* Deferred.make<void>()

      expect(yield* cache.get({ key: "idle", load: once("idle") })).toBe("idle")
      expect(yield* cache.get({ key: "daily", interval: "48 hours", load: once("daily") })).toBe("daily")
      const getSlow = cache
        .get({ key: "slow", load: Deferred.await(gate).pipe(Effect.andThen(once("slow"))) })
        .pipe(Effect.forkChild({ startImmediately: true }))
      const slow = yield* getSlow
      yield* Effect.yieldNow
      // A Location refreshing every 10 minutes keeps its entry, so its list survives later failures.
      for (let elapsed = 0; elapsed <= 25 * 60; elapsed += 10) {
        expect(yield* cache.get({ key: "used", load: once("used") })).toBe("used")
        yield* TestClock.adjust("10 minutes")
      }

      expect(yield* Effect.flip(cache.get({ key: "idle", load: once("idle") }))).toBe("offline")
      expect(loads.idle).toBe(2)
      yield* TestClock.adjust("23 hours")
      expect(yield* cache.get({ key: "daily", interval: "48 hours", load: once("daily") })).toBe("daily")
      const joined = yield* getSlow
      yield* Deferred.succeed(gate, undefined)
      expect([yield* Fiber.join(slow), yield* Fiber.join(joined)]).toEqual(["slow", "slow"])
      expect(loads.slow).toBe(1)
    }),
  )
})
