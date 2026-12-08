import { describe, expect } from "bun:test"
import { Effect } from "effect"
import { ai } from "../../src/effect.js"
import { Anthropic } from "../../src/providers/anthropic.js"
import { Google } from "../../src/providers/google.js"
import { OpenAI } from "../../src/providers/openai.js"
import { it } from "../lib/effect.js"
import { fixedResponse } from "../lib/http.js"
import { sseEvents } from "../lib/sse.js"
import { session, through } from "../lib/websocket.js"

describe("provider error retention", () => {
  const options = { apiKey: "test", baseURL: "https://provider.test" }
  const cases = [
    {
      name: "Anthropic",
      model: Anthropic.anthropic(options).model("claude"),
      event: { type: "error", error: { type: "rate_limit_error", message: "Slow down", details: { opaque: [1, 2] } } },
    },
    {
      name: "OpenAI Chat",
      model: OpenAI.openai(options).model("gpt", { api: "chat-completions" }),
      event: { error: { code: "rate_limit_exceeded", message: "Slow down", details: { opaque: [1, 2] } } },
    },
    {
      name: "OpenAI Responses",
      model: OpenAI.openai(options).model("gpt"),
      event: {
        type: "response.failed",
        response: {
          id: "resp_error",
          error: { code: "rate_limit_exceeded", message: "Slow down", details: { opaque: [1, 2] } },
          opaque: { upstream: true },
        },
      },
    },
    {
      name: "Gemini",
      model: Google.google(options).model("gemini"),
      event: { error: { code: 429, status: "RESOURCE_EXHAUSTED", message: "Slow down", details: { opaque: [1, 2] } } },
    },
  ]

  for (const entry of cases) {
    it.effect(`retains the complete ${entry.name} event and HTTP context`, () =>
      Effect.gen(function* () {
        const body = JSON.stringify({ ...entry.event, trace: { opaque: "outer" } })
        const error = yield* ai.generate(ai.request({ model: entry.model, prompt: "hello" })).pipe(
          Effect.provide(
            fixedResponse(sseEvents(body), {
              headers: { "content-type": "text/event-stream", "x-provider-trace": "trace-1" },
            }),
          ),
          Effect.flip,
        )
        expect(error.message).toContain("Slow down")
        expect(error.reason._tag).toBe("RateLimit")
        expect(error.reason.body).toBe(body)
        expect(error.reason.http).toMatchObject({ status: 200, headers: { "x-provider-trace": "trace-1" } })
        expect(error.reason.http?.url).toStartWith("https://provider.test/")
        expect(error.reason.cause).toBeUndefined()
        expect(error.cause).toBe(error.reason)
      }),
    )
  }

  it.effect("classifies a message-less Gemini 429 and retains its event and HTTP context", () =>
    Effect.gen(function* () {
      const body = JSON.stringify({
        error: { code: 429, status: "RESOURCE_EXHAUSTED", details: { opaque: [1, 2] } },
        trace: { opaque: "outer" },
      })
      const error = yield* ai
        .generate(ai.request({ model: Google.google(options).model("gemini"), prompt: "hello" }))
        .pipe(
          Effect.provide(
            fixedResponse(sseEvents(body), {
              headers: { "content-type": "text/event-stream", "x-provider-trace": "trace-1" },
            }),
          ),
          Effect.flip,
        )

      expect(error.message).toBe("RESOURCE_EXHAUSTED")
      expect(error.reason._tag).toBe("RateLimit")
      expect(error.reason.body).toBe(body)
      expect(error.reason.http).toMatchObject({ status: 200, headers: { "x-provider-trace": "trace-1" } })
      expect(error.reason.http?.url).toStartWith("https://provider.test/")
    }),
  )

  it.effect("rejects a malformed non-record Gemini error", () =>
    Effect.gen(function* () {
      const body = JSON.stringify({ error: "RESOURCE_EXHAUSTED", trace: { opaque: "outer" } })
      const error = yield* ai
        .generate(ai.request({ model: Google.google(options).model("gemini"), prompt: "hello" }))
        .pipe(Effect.provide(fixedResponse(sseEvents(body))), Effect.flip)

      expect(error.reason._tag).toBe("InvalidProviderOutput")
      expect(error.message).toContain("Invalid google/generate-content stream event")
      expect(error.reason.body).toBe(body)
      expect(error.reason.http?.status).toBe(200)
    }),
  )

  it.effect("rejects and retains an explicit null Gemini error", () =>
    Effect.gen(function* () {
      const body = JSON.stringify({ error: null, trace: { opaque: "outer" } })
      const error = yield* ai
        .generate(ai.request({ model: Google.google(options).model("gemini"), prompt: "hello" }))
        .pipe(
          Effect.provide(fixedResponse(sseEvents(body), { headers: { "x-provider-trace": "trace-null" } })),
          Effect.flip,
        )

      expect(error.reason._tag).toBe("InvalidProviderOutput")
      expect(error.reason.body).toBe(body)
      expect(error.reason.http).toMatchObject({ status: 200, headers: { "x-provider-trace": "trace-null" } })
      expect(error.reason.http?.url).toStartWith("https://provider.test/")
    }),
  )

  it.effect("retains malformed provider frames and the original decode cause", () =>
    Effect.gen(function* () {
      const body = '{"type":"error","error":{"message":42,"opaque":{"nested":true}},"trace":"outer"}'
      const error = yield* ai
        .generate(ai.request({ model: Anthropic.anthropic(options).model("claude"), prompt: "hello" }))
        .pipe(Effect.provide(fixedResponse(sseEvents(body))), Effect.flip)
      expect(error.reason._tag).toBe("InvalidProviderOutput")
      expect(error.reason.body).toBe(body)
      expect(error.reason.cause).toBeInstanceOf(Error)
      expect(error.reason.http?.status).toBe(200)
    }),
  )

  it.effect("retains the HTTP response context when a channel falls back", () =>
    Effect.gen(function* () {
      const body = '{"type":"error","error":{"code":"rate_limit_exceeded","message":"Slow down","extra":42}}'
      const error = yield* ai
        .generate(ai.request({ model: OpenAI.openai(options).model("gpt"), prompt: "hello" }), {
          webSocket: session,
        })
        .pipe(
          Effect.provideContext(
            through({ execute: (exchange) => Effect.succeed({ frames: exchange.fallback(), complete: Effect.void }) }),
          ),
          Effect.provide(fixedResponse(sseEvents(body), { headers: { "x-provider-trace": "fallback-1" } })),
          Effect.flip,
        )

      expect(error.reason._tag).toBe("RateLimit")
      expect(error.reason.body).toBe(body)
      expect(error.reason.http).toMatchObject({
        url: "https://provider.test/responses",
        status: 200,
        headers: { "x-provider-trace": "fallback-1" },
      })
    }),
  )
})
