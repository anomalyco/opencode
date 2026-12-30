import { describe, expect, test } from "bun:test"
import { Duration, Effect, Exit, Fiber, Layer, Pull, Queue, Schedule, Schema, Stream } from "effect"
import * as TestClock from "effect/testing/TestClock"
import { HttpClientError } from "effect/http"
import { AI as PromiseAI } from "../src/index.js"
import { AI, AIError, HttpContext, Message, Retry, ai, tool, type RetryEvent } from "../src/effect.js"
import { openai, openaiCompatible, xai } from "../src/providers.js"
import { isUnexecuted } from "../src/retry.js"
import { handlerFetch, handlerLayer, json, settle, systemError, watchSleeps } from "./lib/http.js"
import { deltaChunk, finishChunk, toolCallChunk } from "./lib/openai-chunks.js"

const sse = (...chunks: ReadonlyArray<object>) =>
  chunks.map((chunk) => `data: ${JSON.stringify(chunk)}\n\n`).join("") + "data: [DONE]\n\n"

const okSse = (text = "hello") => sse(deltaChunk({ role: "assistant", content: text }), finishChunk("stop"))

const chatModel = openaiCompatible({ baseURL: "https://example.test/v1", apiKey: "test-key" }).model("test-model")
const imageModel = openai({ baseURL: "https://example.test/v1", apiKey: "test-key" }).image("gpt-image-1")
const videoModel = xai({ baseURL: "https://example.test/v1", apiKey: "test-key" }).video("grok-imagine-video")

// Runs on TestClock WITHOUT test/lib/effect.ts's CurrentRetry=false override so default-on behavior is exercised.
const runClock = <A, E>(effect: Effect.Effect<A, E, never>) =>
  Effect.runPromise(effect.pipe(Effect.provide(TestClock.layer())))

const withHttp = <A, E>(handler: Parameters<typeof handlerLayer>[0], effect: Effect.Effect<A, E, AI.Services>) =>
  effect.pipe(Effect.provide(AI.layerWith(handlerLayer(handler))))

const rateLimit = (retryAfterMs?: number) =>
  new AIError({ reason: new AIError.RateLimit({ message: "slow down", retryAfterMs }) })

const providerErr = (status: number, headers: Record<string, string> = {}, retryAfterMs?: number) =>
  new AIError({
    reason: new AIError.Provider({
      problem: "internal",
      message: `http ${status}`,
      retryAfterMs,
      http: new HttpContext({ url: "https://example.test/v1", status, headers }),
    }),
  })

const timeoutErr = () => new AIError({ reason: new AIError.Timeout({ message: "timed out", operation: "request" }) })

const networkErr = (code?: string, message = "network failed", delivery?: "not-sent" | "rejected" | "accepted") =>
  new AIError({
    reason: new AIError.Network({ message, code, delivery, transport: "http", operation: "request" }),
  })

describe("AIError.Network TLS certificate failures", () => {
  test("marks permanent TLS certificate failures as non-retryable", () => {
    expect(networkErr("DEPTH_ZERO_SELF_SIGNED_CERT", "self signed certificate").isRetryable).toBe(false)
    expect(networkErr("ERR_TLS_CERT_ALTNAME_INVALID", "hostname mismatch").isRetryable).toBe(false)
    expect(networkErr(undefined, "SSL routines: certificate verify failed").isRetryable).toBe(false)
    expect(networkErr(undefined, "self-signed certificate in chain").isRetryable).toBe(false)
    expect(networkErr("CERT_HAS_EXPIRED", "expired").isRetryable).toBe(false)
    expect(networkErr("ECONNRESET", "connection reset").isRetryable).toBe(true)
    expect(networkErr("ECONNREFUSED", "connection refused").isRetryable).toBe(true)
  })
})

describe("Retry.schedule", () => {
  test("defaults to 2 retries with jittered 2s -> 4s backoff and invokes onRetry", async () => {
    const events: RetryEvent[] = []
    const delays = await runClock(
      Effect.gen(function* () {
        const step = yield* Schedule.toStep(Retry.schedule({ onRetry: (event) => events.push(event) }))
        const out: number[] = []
        for (let i = 0; i < 4; i++) {
          const next = yield* step(0, rateLimit()).pipe(Pull.catchDone(() => Effect.succeed(undefined)))
          if (!next) break
          out.push(Duration.toMillis(next[1]))
        }
        return out
      }),
    )
    expect(delays).toHaveLength(2)
    expect(delays[0]).toBeGreaterThanOrEqual(1_600)
    expect(delays[0]).toBeLessThanOrEqual(2_400)
    expect(delays[1]).toBeGreaterThanOrEqual(3_200)
    expect(delays[1]).toBeLessThanOrEqual(4_800)
    expect(events.map((e) => e.attempt)).toEqual([1, 2])
    expect(events.map((e) => e.delayMs)).toEqual(delays)
  })

  test("honors retryAfterMs on RateLimit and Provider and clamps to maxDelay", async () => {
    const delays = await runClock(
      Effect.gen(function* () {
        const step = yield* Schedule.toStep(Retry.schedule({ maxRetries: 3 }))
        const d1 = yield* step(0, rateLimit(15_000))
        const d2 = yield* step(0, providerErr(503, {}, 120_000))
        const capped = yield* Schedule.toStep(Retry.schedule({ maxDelay: "5 seconds" }))
        const d3 = yield* capped(0, rateLimit(20_000))
        return [Duration.toMillis(d1[1]), Duration.toMillis(d2[1]), Duration.toMillis(d3[1])]
      }),
    )
    expect(delays).toEqual([15_000, 60_000, 5_000])
  })

  test("caps Timeout retries at 3 unless shouldRetry overrides", async () => {
    const count = (options: Parameters<typeof Retry.schedule>[0]) =>
      runClock(
        Effect.gen(function* () {
          const step = yield* Schedule.toStep(Retry.schedule(options))
          let n = 0
          for (let i = 0; i < 6; i++) {
            const next = yield* step(0, timeoutErr()).pipe(Pull.catchDone(() => Effect.succeed(undefined)))
            if (!next) break
            n++
          }
          return n
        }),
      )
    expect(await count({ maxRetries: 10 })).toBe(3)
    expect(await count({ maxRetries: 5, shouldRetry: () => true })).toBe(5)
  })

  test("rejects negative or non-finite maxRetries and maxDelay", () => {
    expect(() => Retry.schedule({ maxRetries: -1 })).toThrow(AIError)
    expect(() => Retry.schedule({ maxRetries: Number.NaN })).toThrow(AIError)
    expect(() => Retry.schedule({ maxRetries: 1.5 })).toThrow(AIError)
    expect(() => Retry.schedule({ maxDelay: -10 })).toThrow(AIError)
    expect(() => Retry.schedule({ maxDelay: Number.POSITIVE_INFINITY })).toThrow(AIError)
  })

  test("composes with Effect.retry and fails with the last AIError directly", async () => {
    let calls = 0
    const exit = await runClock(
      settle(
        Effect.suspend(() => {
          calls++
          return Effect.fail(new AIError({ reason: new AIError.RateLimit({ message: `fail ${calls}` }) }))
        }).pipe(Effect.retry(Retry.schedule({ maxRetries: 2 })), Effect.exit),
        60,
      ),
    )
    expect(calls).toBe(3)
    expect(Exit.isFailure(exit)).toBe(true)
    if (Exit.isFailure(exit)) {
      const err = exit.cause.reasons[0]
      expect(err?._tag === "Fail" && err.error instanceof AIError && err.error.message).toBe("fail 3")
    }
  })
})

describe("isUnexecuted (billed one-shot predicate)", () => {
  test("matches only failures that clearly did not execute", () => {
    expect(isUnexecuted(rateLimit())).toBe(true)
    expect(isUnexecuted(providerErr(503))).toBe(true)
    expect(isUnexecuted(providerErr(529))).toBe(true)
    expect(isUnexecuted(providerErr(500))).toBe(false)
    expect(isUnexecuted(providerErr(500, { "x-should-retry": "true" }))).toBe(true)
    expect(isUnexecuted(providerErr(503, { "x-should-retry": "false" }))).toBe(false)
    expect(isUnexecuted(new AIError({ reason: new AIError.ContentFilter({ message: "blocked" }) }))).toBe(false)
    expect(isUnexecuted(networkErr("ECONNREFUSED"))).toBe(true)
    expect(isUnexecuted(networkErr("ENOTFOUND"))).toBe(true)
    expect(isUnexecuted(networkErr("EAI_AGAIN"))).toBe(true)
    expect(isUnexecuted(networkErr("ECONNRESET"))).toBe(false)
    expect(isUnexecuted(networkErr(undefined, "unsent", "not-sent"))).toBe(true)
    expect(isUnexecuted(networkErr("CERT_HAS_EXPIRED", "expired", "not-sent"))).toBe(false)
    expect(isUnexecuted(timeoutErr())).toBe(false)
  })
})

describe("Effect operations", () => {
  test("ai.generate retries twice by default without double-retrying and returns last error", async () => {
    let attempts = 0
    const error = await runClock(
      withHttp(
        (input) => {
          attempts++
          return Effect.succeed(json(input, { error: { message: `boom ${attempts}` } }, { status: 429 }))
        },
        settle(ai.generate({ model: chatModel, prompt: "hi" }).pipe(Effect.flip), 60),
      ),
    )
    expect(attempts).toBe(3)
    expect(error).toBeInstanceOf(AIError)
    expect(error.message).toContain("boom 3")
  })

  test("ai.generate respects explicit retry: false and maxRetries: 0", async () => {
    let attempts = 0
    const run = (retry: false | { maxRetries: number }) =>
      runClock(
        withHttp(
          (input) => {
            attempts++
            return Effect.succeed(json(input, { error: { message: "boom" } }, { status: 500 }))
          },
          ai.generate({ model: chatModel, prompt: "hi" }, { retry }).pipe(Effect.flip),
        ),
      )
    await run(false)
    expect(attempts).toBe(1)
    await run({ maxRetries: 0 })
    expect(attempts).toBe(2)
  })

  test("ai.stream retries before first emitted event and stops retrying after", async () => {
    let beforeAttempts = 0
    const events = await runClock(
      withHttp(
        (input) => {
          beforeAttempts++
          if (beforeAttempts < 3) return Effect.succeed(json(input, { error: { message: "busy" } }, { status: 503 }))
          return Effect.succeed(input.respond(okSse("ok"), { headers: { "content-type": "text/event-stream" } }))
        },
        settle(Stream.runCollect(ai.stream({ model: chatModel, prompt: "hi" })), 60),
      ),
    )
    expect(beforeAttempts).toBe(3)
    expect(Array.from(events).filter((e) => e.type === "text-delta")).toHaveLength(1)

    let afterAttempts = 0
    const seen: string[] = []
    const err = await runClock(
      withHttp(
        (input) => {
          afterAttempts++
          const encoder = new TextEncoder()
          let sent = false
          const body = new ReadableStream({
            pull(controller) {
              if (!sent) {
                sent = true
                controller.enqueue(encoder.encode(`data: ${JSON.stringify(deltaChunk({ content: "part" }))}\n\n`))
                return
              }
              controller.error(systemError("ECONNRESET", "reset"))
            },
          })
          return Effect.succeed(input.respond(body, { headers: { "content-type": "text/event-stream" } }))
        },
        settle(
          ai.stream({ model: chatModel, prompt: "hi" }).pipe(
            Stream.tap((event) =>
              Effect.sync(() => {
                if (event.type === "text-delta") seen.push(event.text)
              }),
            ),
            Stream.runDrain,
            Effect.flip,
          ),
          60,
        ),
      ),
    )
    expect(afterAttempts).toBe(1)
    expect(seen).toEqual(["part"])
    expect(err.reason._tag).toBe("Network")
  })

  test("ai.loop gives each step its own retry budget without re-running tools", async () => {
    let requests = 0
    let toolRuns = 0
    const ping = tool({
      name: "ping",
      description: "ping",
      input: Schema.Struct({}),
      execute: () =>
        Effect.sync(() => {
          toolRuns++
          return "pong"
        }),
    })
    const events = await runClock(
      withHttp(
        (input) => {
          requests++
          // Step 1: 429, 429, then tool call. Step 2: 429, 429, then final answer.
          if (requests === 1 || requests === 2 || requests === 4 || requests === 5)
            return Effect.succeed(json(input, { error: { message: "rate limited" } }, { status: 429 }))
          if (requests === 3)
            return Effect.succeed(
              input.respond(sse(toolCallChunk("c1", "ping", "{}"), finishChunk("tool_calls")), {
                headers: { "content-type": "text/event-stream" },
              }),
            )
          return Effect.succeed(input.respond(okSse("done"), { headers: { "content-type": "text/event-stream" } }))
        },
        settle(Stream.runCollect(ai.loop({ model: chatModel, prompt: "go", tools: [ping] })), 60),
      ),
    )
    expect(requests).toBe(6)
    expect(toolRuns).toBe(1)
    const list = Array.from(events)
    expect(list.filter((e) => e.type === "step-start")).toHaveLength(2)
    const finish = list.find((e) => e.type === "finish")
    expect(finish?.type === "finish" && finish.message && Message.text(finish.message)).toBe("done")
  })

  test("billed image.generate retries 503 and ECONNREFUSED, not 500", async () => {
    let calls500 = 0
    await runClock(
      withHttp(
        (input) => {
          calls500++
          return Effect.succeed(json(input, { error: { message: "internal" } }, { status: 500 }))
        },
        settle(ai.image.generate({ model: imageModel, prompt: "cat" }).pipe(Effect.flip), 60),
      ),
    )
    expect(calls500).toBe(1)

    let calls503 = 0
    await runClock(
      withHttp(
        (input) => {
          calls503++
          if (calls503 === 1)
            return Effect.fail(
              new HttpClientError.HttpClientError({
                reason: new HttpClientError.TransportError({
                  request: input.request,
                  cause: systemError("ECONNREFUSED", "refused"),
                }),
              }),
            )
          if (calls503 === 2) return Effect.succeed(json(input, { error: { message: "busy" } }, { status: 503 }))
          return Effect.succeed(json(input, { data: [{ b64_json: "iVBORw0KGgo=" }] }))
        },
        settle(ai.image.generate({ model: imageModel, prompt: "cat" }), 60),
      ),
    )
    expect(calls503).toBe(3)
  })

  test("queued video.generate retries start on 503 but never resubmits when polling fails", async () => {
    let submits = 0
    let polls = 0
    const err = await runClock(
      withHttp(
        (input) => {
          if (input.request.method === "POST") {
            submits++
            if (submits === 1) return Effect.succeed(json(input, { error: "busy" }, { status: 503 }))
            return Effect.succeed(json(input, { request_id: "job_1" }))
          }
          polls++
          return Effect.succeed(json(input, { error: "poll busy" }, { status: 503 }))
        },
        settle(
          ai.video
            .generate({ model: videoModel, prompt: "wave" }, { poll: { interval: "1 second" } })
            .pipe(Effect.flip),
          60,
        ),
      ),
    )
    expect(submits).toBe(2)
    expect(polls).toBeGreaterThanOrEqual(1)
    expect(err.status).toBe(503)
  })

  test("interrupting during retry sleep cancels before the next attempt", async () => {
    let attempts = 0
    await runClock(
      Effect.gen(function* () {
        const watched = yield* watchSleeps(
          withHttp(
            (input) => {
              attempts++
              return Effect.succeed(json(input, { error: { message: "busy" } }, { status: 429 }))
            },
            ai.generate({ model: chatModel, prompt: "hi" }),
          ),
        )
        // Wait for the retry sleep (<= 5s; ignore the long header timeout sleep).
        while (true) {
          const slept = yield* Queue.take(watched.sleeps)
          if (Duration.toSeconds(slept) <= 5) break
        }
        yield* Fiber.interrupt(watched.fiber)
      }).pipe(Effect.provide(Layer.empty)),
    )
    expect(attempts).toBe(1)
  })
})

describe("Promise API", () => {
  test("per-call retry: false overrides client retry, and client retry: { maxDelay: 0 } retries", async () => {
    let attempts = 0
    const client = PromiseAI.make({
      retry: { maxRetries: 2, maxDelay: 0 },
      fetch: handlerFetch((input) => {
        attempts++
        if (attempts < 3) return Effect.succeed(json(input, { error: { message: "busy" } }, { status: 429 }))
        return Effect.succeed(input.respond(okSse("ok"), { headers: { "content-type": "text/event-stream" } }))
      }),
    })
    await expect(client.text({ model: chatModel, prompt: "hi" }, { retry: false })).rejects.toThrow()
    expect(attempts).toBe(1)

    attempts = 0
    expect(await client.text({ model: chatModel, prompt: "hi" })).toBe("ok")
    expect(attempts).toBe(3)
  })

  test("AbortSignal cancels during retry sleep", async () => {
    let attempts = 0
    const controller = new AbortController()
    const client = PromiseAI.make({
      retry: {
        maxRetries: 2,
        onRetry: () => controller.abort(new Error("cancelled")),
      },
      fetch: handlerFetch((input) => {
        attempts++
        return Effect.succeed(json(input, { error: { message: "busy" } }, { status: 429 }))
      }),
    })
    await expect(client.text({ model: chatModel, prompt: "hi" }, { signal: controller.signal })).rejects.toThrow(
      "cancelled",
    )
    expect(attempts).toBe(1)
  })
})
