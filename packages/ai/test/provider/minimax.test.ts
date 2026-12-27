import { resolve } from "../../src/route/credential.js"
import { internal } from "../../src/api-internal.js"
import { describe, expect, test } from "bun:test"
import { ConfigProvider, Effect } from "effect"
import { Headers } from "effect/http"
import { ai } from "../../src/effect.js"
import { MiniMax } from "../../src/providers/minimax.js"
import { AnthropicMessages } from "../../src/protocols/anthropic-messages.js"
import { OpenResponses } from "../../src/protocols/open-responses.js"
import { Auth } from "../../src/route/auth.js"
import { compileRequest } from "../../src/route/client.js"
import { it } from "../lib/effect.js"
import { languageModel } from "../lib/model.js"

describe("MiniMax provider", () => {
  test("composes the baseline Messages and Responses protocols", () => {
    const minimax = MiniMax.minimax()
    expect(minimax.model("MiniMax-M3").api.name).toBe("messages")
    expect(internal(minimax.model("MiniMax-M3").api).protocol.body).toBe(AnthropicMessages.protocol.body)
    expect(internal(minimax.model("MiniMax-M3", { api: "responses" }).api).protocol.body).toBe(
      OpenResponses.protocol.body,
    )
  })

  it.effect("owns API endpoints, provider identity and environment bearer authentication", () =>
    Effect.gen(function* () {
      const minimax = MiniMax.minimax()
      for (const item of [
        { model: minimax.model("MiniMax-M3"), base: "/anthropic/v1", path: "/messages" },
        { model: minimax.model("MiniMax-M3", { api: "chat-completions" }), base: "/v1", path: "/chat/completions" },
        { model: minimax.model("MiniMax-M3", { api: "responses" }), base: "/v1", path: "/responses" },
      ]) {
        const request = ai.request({ model: item.model, prompt: "Hello" })
        yield* compileRequest(request)
        expect(item.model.provider).toBe("minimax")
        expect(item.model.api.metadataKey).toBe("minimax")
        expect(item.model.api.baseURL).toBe(`https://api.minimax.io${item.base}`)
        const url = `${item.model.api.baseURL}${item.path}`
        const headers = yield* resolve(internal(item.model.api).auth, item.model.auth).apply({
          request,
          method: "POST",
          url,
          body: "{}",
          headers: Headers.empty,
        })
        expect(headers.authorization).toBe("Bearer fixture-key")
        expect(headers["x-api-key"]).toBeUndefined()
      }
    }).pipe(Effect.provide(ConfigProvider.layer(ConfigProvider.fromEnv({ env: { MINIMAX_API_KEY: "fixture-key" } })))),
  )

  it.effect("honors explicit auth and custom API bases", () =>
    Effect.gen(function* () {
      const base = MiniMax.minimax({ baseURL: "https://gateway.example/anthropic/v1" }).model("custom-model")
      const model = languageModel({
        ...base,
        auth: undefined,
        api: base.api.with({ auth: Auth.header("x-api-key", "gateway-key") }),
      })
      const request = ai.request({ model, prompt: "Hello" })
      yield* compileRequest(request)
      expect(model.api.baseURL).toBe("https://gateway.example/anthropic/v1")
      expect(internal(model.api).headers?.({ request })).toEqual({ "anthropic-version": "2023-06-01" })
      const headers = yield* resolve(internal(model.api).auth, model.auth).apply({
        request,
        method: "POST",
        url: "https://gateway.example/anthropic/v1/messages",
        body: "{}",
        headers: Headers.empty,
      })
      expect(headers["x-api-key"]).toBe("gateway-key")
      expect(headers.authorization).toBeUndefined()
    }),
  )

  it.effect("keeps thinking controls native to the selected API", () =>
    Effect.gen(function* () {
      const minimax = MiniMax.minimax({ apiKey: "fixture" })
      const messages = yield* compileRequest(
        ai.request({
          model: minimax.model("MiniMax-M3"),
          prompt: "Hello",
          native: { thinking: { type: "adaptive" } },
        }),
      )
      expect(messages.body.thinking).toEqual({ type: "adaptive" })
      expect(messages.body.output_config).toBeUndefined()
      const chat = yield* compileRequest(
        ai.request({
          model: minimax.model("MiniMax-M3", { api: "chat-completions" }),
          prompt: "Hello",
          maxTokens: 128,
          native: { thinking: { type: "disabled" }, reasoningSplit: false },
        }),
      )
      expect(chat.body).toMatchObject({
        thinking: { type: "disabled" },
        reasoning_split: false,
        max_completion_tokens: 128,
        stream_options: { include_usage: true },
      })
      expect(chat.body.store).toBeUndefined()
      const responses = yield* compileRequest(
        ai.request({
          model: minimax.model("MiniMax-M3", { api: "responses" }),
          prompt: "Hello",
          native: { reasoningEffort: "minimal" },
        }),
      )
      expect(responses.body.reasoning).toEqual({ effort: "minimal" })
      expect(responses.body.include).toBeUndefined()
    }),
  )
})
