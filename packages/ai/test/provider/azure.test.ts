import { describe, expect } from "bun:test"
import { Effect } from "effect"
import { HttpClientRequest } from "effect/http"
import { ai } from "../../src/effect.js"
import { Azure } from "../../src/providers/azure.js"
import { it } from "../lib/effect.js"
import { dynamicResponse } from "../lib/http.js"

const send = (model: Parameters<typeof ai.request>[0]["model"], apiKey?: string) =>
  Effect.gen(function* () {
    const seen: Array<Request> = []
    yield* ai.generate(ai.request({ model, prompt: "Hi", apiKey })).pipe(
      Effect.provide(
        dynamicResponse((input) =>
          Effect.gen(function* () {
            seen.push(yield* HttpClientRequest.toWeb(input.request))
            return input.respond("", { headers: { "content-type": "text/event-stream" } })
          }),
        ),
      ),
      Effect.flip,
    )
    return seen[0]!
  })

describe("Azure Messages", () => {
  it.effect("sends Anthropic Messages to the Foundry resource with x-api-key", () =>
    Effect.gen(function* () {
      const request = yield* send(
        Azure.azure({ resourceName: "fixture", apiKey: "key" }).model("claude-haiku-4-5", { api: "messages" }),
      )

      expect(request.url).toBe("https://fixture.services.ai.azure.com/anthropic/v1/messages")
      expect(request.headers.get("x-api-key")).toBe("key")
      expect(request.headers.get("api-key")).toBeNull()
      expect(request.headers.get("anthropic-version")).toBe("2023-06-01")
    }),
  )

  it.effect("uses a configured baseURL as is", () =>
    Effect.gen(function* () {
      const request = yield* send(
        Azure.azure({ baseURL: "https://gateway.example/anthropic/v1/", apiKey: "key" }).model("claude", {
          api: "messages",
        }),
      )

      expect(request.url).toBe("https://gateway.example/anthropic/v1/messages")
    }),
  )

  it.effect("sends per-request apiKey in api-key or x-api-key instead of Authorization", () =>
    Effect.gen(function* () {
      const provider = Azure.azure({
        resourceName: "fixture",
        apiKey: "k1",
        headers: { authorization: "Bearer stale" },
      })
      const responses = yield* send(provider.model("gpt-5"), "k2")
      const chat = yield* send(provider.model("gpt-5", { api: "chat-completions" }), "k2")
      const messages = yield* send(provider.model("claude-haiku-4-5", { api: "messages" }), "k2")

      expect(responses.headers.get("api-key")).toBe("k2")
      expect(responses.headers.get("authorization")).toBeNull()
      expect(chat.headers.get("api-key")).toBe("k2")
      expect(chat.headers.get("authorization")).toBeNull()
      expect(messages.headers.get("x-api-key")).toBe("k2")
      expect(messages.headers.get("authorization")).toBeNull()
    }),
  )

  it.effect("keeps a configured Authorization header when apiKey is false", () =>
    Effect.gen(function* () {
      const provider = Azure.azure({
        resourceName: "fixture",
        apiKey: false,
        headers: { authorization: "Bearer identity" },
      })
      const responses = yield* send(provider.model("gpt-5"))
      const messages = yield* send(provider.model("claude-haiku-4-5", { api: "messages" }))

      expect(responses.headers.get("authorization")).toBe("Bearer identity")
      expect(responses.headers.get("api-key")).toBeNull()
      expect(messages.headers.get("authorization")).toBe("Bearer identity")
      expect(messages.headers.get("x-api-key")).toBeNull()
    }),
  )
})
