import { describe, expect } from "bun:test"
import { Effect } from "effect"
import { HttpClientRequest } from "effect/http"
import { ai } from "../../src/effect.js"
import { Azure } from "../../src/providers/azure.js"
import { compileRequest } from "../../src/route/client.js"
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
  it.effect("applies the cache policy to the last tool, system and message", () =>
    Effect.gen(function* () {
      const input = {
        model: Azure.azure({ resourceName: "fixture", apiKey: "key" }).model("claude-haiku-4-5", { api: "messages" }),
        tools: ["first", "last"].map((name) => ({
          name,
          description: name,
          inputSchema: { type: "object", properties: {} },
        })),
        system: "Sys",
        prompt: "Hi",
      }
      for (const cache of [undefined, { ttl: "1h" }] as const) {
        const prepared = yield* compileRequest(ai.request({ ...input, cache }))
        const marker = { type: "ephemeral", ...cache }
        expect(prepared.body).toMatchObject({
          tools: [{ name: "first" }, { name: "last", cache_control: marker }],
          system: [{ cache_control: marker }],
          messages: [{ content: [{ cache_control: marker }] }],
        })
        expect(prepared.body.tools?.[0]?.cache_control).toBeUndefined()
      }
      const disabled = yield* compileRequest(ai.request({ ...input, cache: "none" }))
      expect(JSON.stringify(disabled.body)).not.toContain("cache_control")
    }),
  )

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
})
