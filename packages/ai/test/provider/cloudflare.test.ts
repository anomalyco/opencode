import { describe, expect } from "bun:test"
import { ConfigProvider, Effect, Schema } from "effect"
import { HttpClientRequest } from "effect/http"
import { ai, StreamEvent, Message, ToolCallPart, ToolResultPart } from "../../src/effect.js"
import { CloudflareAIGateway } from "../../src/providers/cloudflare-ai-gateway.js"
import { CloudflareWorkersAI } from "../../src/providers/cloudflare-workers-ai.js"
import { compileRequest } from "../../src/route/client.js"
import { it } from "../lib/effect.js"
import { dynamicResponse } from "../lib/http.js"
import { sseEvents } from "../lib/sse.js"
import { generateResponse } from "../lib/response.js"

const Json = Schema.fromJsonString(Schema.Unknown)
const decodeJson = Schema.decodeUnknownSync(Json)
const withEnv = (env: Record<string, string>) => Effect.provide(ConfigProvider.layer(ConfigProvider.fromEnv({ env })))

const deltaChunk = (delta: object, finishReason: string | null = null) => ({
  id: "chatcmpl_fixture",
  choices: [{ delta, finish_reason: finishReason }],
  usage: null,
})

describe("Cloudflare", () => {
  it.effect("selects native AI Gateway protocols by model ID", () =>
    Effect.gen(function* () {
      const gateway = (modelID: string) =>
        CloudflareAIGateway.model(modelID, {
          accountId: "test-account",
          gatewayId: "test-gateway",
          apiKey: "test-token",
        })
      const responses = yield* compileRequest(ai.request({ model: gateway("openai/gpt-5.4"), prompt: "Say hello." }))
      const messages = yield* compileRequest(
        ai.request({ model: gateway("anthropic/claude-haiku-4.5"), prompt: "Say hello." }),
      )
      const chat = yield* compileRequest(ai.request({ model: gateway("xai/grok-4.6"), prompt: "Say hello." }))
      const workers = yield* compileRequest(
        ai.request({ model: gateway("workers-ai/@cf/meta/llama-3.3-70b-instruct"), prompt: "Say hello." }),
      )

      expect(responses.api).toBe("responses")
      expect(responses.model.api.baseURL).toBe("https://gateway.ai.cloudflare.com/v1/test-account/test-gateway/openai")
      expect(responses.body).toMatchObject({ model: "gpt-5.4", stream: true })
      expect(messages.api).toBe("messages")
      expect(messages.model.api.baseURL).toBe(
        "https://gateway.ai.cloudflare.com/v1/test-account/test-gateway/anthropic/v1",
      )
      expect(messages.body).toMatchObject({ model: "claude-haiku-4-5" })
      expect(chat.model.api.baseURL).toBe("https://api.cloudflare.com/client/v4/accounts/test-account/ai/v1")
      expect(chat.api).toBe("chat-completions")
      expect(chat.body).toMatchObject({ model: "xai/grok-4.6", stream: true })
      expect(workers.api).toBe("chat-completions")
      expect(workers.body).toMatchObject({
        model: "@cf/meta/llama-3.3-70b-instruct",
        messages: [{ role: "user", content: "Say hello." }],
        stream: true,
      })
    }),
  )

  it.effect("posts to the Cloudflare REST API with gateway options", () =>
    Effect.gen(function* () {
      const response = yield* ai
        .generate(
          ai.request({
            model: CloudflareAIGateway.model("xai/grok-4.6", {
              accountId: "test-account",
              gatewayId: "test-gateway",
              apiKey: "test-token",
              cacheKey: "cache-key",
              cacheTtl: 300,
              collectLog: false,
              metadata: { invoked_by: "test" },
              skipCache: true,
            }),
            prompt: "Say hello.",
          }),
        )
        .pipe(
          Effect.provide(
            dynamicResponse((input) =>
              Effect.gen(function* () {
                const web = yield* HttpClientRequest.toWeb(input.request).pipe(Effect.orDie)
                expect(web.url).toBe(
                  "https://api.cloudflare.com/client/v4/accounts/test-account/ai/v1/chat/completions",
                )
                expect(web.headers.get("authorization")).toBe("Bearer test-token")
                expect(web.headers.get("cf-aig-gateway-id")).toBe("test-gateway")
                expect(web.headers.get("cf-aig-cache-key")).toBe("cache-key")
                expect(web.headers.get("cf-aig-cache-ttl")).toBe("300")
                expect(web.headers.get("cf-aig-collect-log")).toBe("false")
                expect(web.headers.get("cf-aig-metadata")).toBe('{"invoked_by":"test"}')
                expect(web.headers.get("cf-aig-skip-cache")).toBe("true")
                expect(decodeJson(input.text)).toMatchObject({
                  model: "xai/grok-4.6",
                  stream: true,
                  messages: [{ role: "user", content: "Say hello." }],
                })
                return input.respond(
                  sseEvents(deltaChunk({ role: "assistant", content: "Hello" }), deltaChunk({}, "stop")),
                  { headers: { "content-type": "text/event-stream" } },
                )
              }),
            ),
          ),
        )

      expect(Message.text(response.message)).toBe("Hello")
    }),
  )

  it.effect("posts Claude and OpenAI models to the provider-native gateway endpoints", () =>
    Effect.gen(function* () {
      const gateway = (modelID: string) =>
        CloudflareAIGateway.model(modelID, { accountId: "test-account", apiKey: "test-token", cacheTtl: 300 })
      const requests: Array<Request> = []
      const capture = dynamicResponse((input) =>
        Effect.gen(function* () {
          requests.push(yield* HttpClientRequest.toWeb(input.request).pipe(Effect.orDie))
          return input.respond("", { status: 500 })
        }),
      )
      yield* ai
        .generate(ai.request({ model: gateway("anthropic/claude-sonnet-4.6"), prompt: "Hi" }))
        .pipe(Effect.provide(capture), Effect.ignore)
      yield* ai
        .generate(ai.request({ model: gateway("openai/gpt-5-nano"), prompt: "Hi" }))
        .pipe(Effect.provide(capture), Effect.ignore)

      expect(requests.map((request) => request.url)).toEqual([
        "https://gateway.ai.cloudflare.com/v1/test-account/default/anthropic/v1/messages",
        "https://gateway.ai.cloudflare.com/v1/test-account/default/openai/responses",
      ])
      requests.forEach((request) => {
        expect(request.headers.get("cf-aig-authorization")).toBe("Bearer test-token")
        expect(request.headers.get("authorization")).toBeNull()
        expect(request.headers.get("x-api-key")).toBeNull()
        expect(request.headers.get("cf-aig-gateway-id")).toBeNull()
        expect(request.headers.get("cf-aig-cache-ttl")).toBe("300")
      })
    }),
  )

  it.effect("sends per-request apiKey in cf-aig-authorization on native gateway endpoints", () =>
    Effect.gen(function* () {
      const provider = CloudflareAIGateway.cloudflareAIGateway({
        accountId: "test-account",
        gatewayApiKey: "k1",
      })
      const requests: Array<Request> = []
      const capture = dynamicResponse((input) =>
        Effect.gen(function* () {
          requests.push(yield* HttpClientRequest.toWeb(input.request).pipe(Effect.orDie))
          return input.respond("", { status: 400 })
        }),
      )
      yield* ai
        .generate(ai.request({ model: provider.model("gpt-5", { api: "responses" }), prompt: "Hi", apiKey: "k2" }))
        .pipe(Effect.provide(capture), Effect.ignore)
      yield* ai
        .generate(
          ai.request({ model: provider.model("claude-sonnet-4-6", { api: "messages" }), prompt: "Hi", apiKey: "k2" }),
        )
        .pipe(Effect.provide(capture), Effect.ignore)

      expect(requests).toHaveLength(2)
      requests.forEach((request) => {
        expect(request.headers.get("cf-aig-authorization")).toBe("Bearer k2")
        expect(request.headers.get("authorization")).toBeNull()
      })
    }),
  )

  it.effect("sends the default gateway ID to the REST API", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: CloudflareAIGateway.model("workers-ai/@cf/meta/llama-3.3-70b-instruct", {
            accountId: "test-account",
            apiKey: "test-token",
          }),
          prompt: "Say hello.",
        }),
      )

      expect(prepared.model.options?.http?.headers).toMatchObject({ "cf-aig-gateway-id": "default" })
    }),
  )

  it.effect("preserves reasoning details for AI Gateway continuation", () =>
    Effect.gen(function* () {
      const model = CloudflareAIGateway.model("xai/grok-4.6", {
        accountId: "test-account",
        gatewayId: "test-gateway",
        apiKey: "test-token",
      })
      const details = [
        { type: "reasoning.text", text: "Think", format: "anthropic-claude-v1", index: 0 },
        { type: "reasoning.text", text: "ing", format: "anthropic-claude-v1", index: 0 },
        { type: "reasoning.text", signature: "signed", format: "anthropic-claude-v1", index: 0 },
      ]
      const merged = [
        {
          type: "reasoning.text",
          text: "Thinking",
          signature: "signed",
          format: "anthropic-claude-v1",
          index: 0,
        },
      ]
      const response = yield* generateResponse(ai.request({ model, prompt: "Say hello." })).pipe(
        Effect.provide(
          dynamicResponse((input) =>
            Effect.succeed(
              input.respond(
                sseEvents(
                  deltaChunk({ reasoning: "Think", reasoning_details: [details[0]] }),
                  deltaChunk({ reasoning: "ing", reasoning_details: [details[1]] }),
                  deltaChunk({ reasoning_details: [details[2]] }),
                  deltaChunk({ content: "Hello" }),
                  deltaChunk({}, "stop"),
                ),
                { headers: { "content-type": "text/event-stream" } },
              ),
            ),
          ),
        ),
      )

      expect(response.reasoning).toBe("Thinking")
      expect(response.events.filter((event) => event.type === "reasoning-delta")).toHaveLength(2)
      expect(response.message.content.find((part) => part.type === "reasoning")?.native).toEqual({
        "cloudflare-ai-gateway": { reasoningField: "reasoning", reasoningDetails: merged },
      })

      const replay = yield* compileRequest(ai.request({ model, messages: [response.message] }))
      expect(replay.body.messages).toEqual([
        { role: "assistant", content: "Hello", reasoning: "Thinking", reasoning_details: merged },
      ])
    }),
  )

  it.effect("allows a fully configured baseURL override", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: CloudflareAIGateway.model("anthropic/claude-sonnet-4.6", {
            baseURL: "https://gateway.proxy.test/v1",
            apiKey: "test-token",
          }),
          prompt: "Say hello.",
        }),
      )

      expect(prepared.model.api.baseURL).toBe("https://gateway.proxy.test/v1")
      expect(prepared.body).toMatchObject({ model: "anthropic/claude-sonnet-4.6" })
    }),
  )

  it.effect("prepares direct Workers AI models through the OpenAI-compatible Chat protocol", () =>
    Effect.gen(function* () {
      const model = CloudflareWorkersAI.cloudflareWorkersAI({
        accountId: "test-account",
        apiKey: "test-token",
      }).model("@cf/meta/llama-3.1-8b-instruct")

      expect(model).toMatchObject({
        id: "@cf/meta/llama-3.1-8b-instruct",
        provider: "cloudflare-workers-ai",
        api: { name: "chat-completions" },
      })
      expect(model.api.baseURL).toBe("https://api.cloudflare.com/client/v4/accounts/test-account/ai/v1")

      const prepared = yield* compileRequest(ai.request({ model, prompt: "Say hello." }))

      expect(prepared.api).toBe("chat-completions")
      expect(prepared.body).toMatchObject({
        model: "@cf/meta/llama-3.1-8b-instruct",
        messages: [{ role: "user", content: "Say hello." }],
        stream: true,
      })
    }),
  )

  it.effect("replays tool-call-only assistant messages with empty content", () =>
    Effect.gen(function* () {
      const workers = CloudflareWorkersAI.cloudflareWorkersAI({ accountId: "test-account", apiKey: "test-token" })
      const gateway = CloudflareAIGateway.cloudflareAIGateway({
        accountId: "test-account",
        gatewayId: "test-gateway",
        apiKey: "test-token",
      })
      const content = (model: ReturnType<typeof workers.model>) =>
        compileRequest(
          ai.request({
            model,
            messages: [
              Message.user("Weather?"),
              Message.assistant([ToolCallPart.make({ id: "call_1", name: "weather", input: {} })]),
              Message.tool(ToolResultPart.make({ id: "call_1", name: "weather", result: "sunny" })),
            ],
          }),
        ).pipe(Effect.map((prepared) => (prepared.body.messages as Array<{ content: unknown }>)[1]?.content))

      const packaged = CloudflareAIGateway.model("workers-ai/@cf/openai/gpt-oss-120b", {
        accountId: "test-account",
        apiKey: "test-token",
      })
      expect(packaged.compatibility?.requireAssistantContent).toBe(true)
      expect(yield* content(packaged)).toBe("")
      expect(yield* content(workers.model("@cf/qwen/qwen3.8-27b"))).toBe("")
      expect(yield* content(gateway.model("workers-ai/@cf/openai/gpt-oss-120b"))).toBe("")
      expect(yield* content(gateway.model("xai/grok-4.6"))).toBeNull()
    }),
  )

  it.effect("posts direct Workers AI requests to the account endpoint with bearer auth", () =>
    Effect.gen(function* () {
      const response = yield* ai
        .generate(
          ai.request({
            model: CloudflareWorkersAI.cloudflareWorkersAI({
              accountId: "test-account",
              apiKey: "test-token",
            }).model("@cf/meta/llama-3.1-8b-instruct"),
            prompt: "Say hello.",
          }),
        )
        .pipe(
          Effect.provide(
            dynamicResponse((input) =>
              Effect.gen(function* () {
                const web = yield* HttpClientRequest.toWeb(input.request).pipe(Effect.orDie)
                expect(web.url).toBe(
                  "https://api.cloudflare.com/client/v4/accounts/test-account/ai/v1/chat/completions",
                )
                expect(web.headers.get("authorization")).toBe("Bearer test-token")
                expect(decodeJson(input.text)).toMatchObject({
                  model: "@cf/meta/llama-3.1-8b-instruct",
                  stream: true,
                  messages: [{ role: "user", content: "Say hello." }],
                })
                return input.respond(
                  sseEvents(deltaChunk({ role: "assistant", content: "Hello" }), deltaChunk({}, "stop")),
                  { headers: { "content-type": "text/event-stream" } },
                )
              }),
            ),
          ),
        )

      expect(Message.text(response.message)).toBe("Hello")
    }),
  )

  it.effect("supports direct Workers AI token aliases through auth config", () =>
    Effect.gen(function* () {
      yield* Effect.forEach(["CLOUDFLARE_WORKERS_AI_TOKEN", "CLOUDFLARE_API_TOKEN"], (name) =>
        ai
          .generate(
            ai.request({
              model: CloudflareWorkersAI.cloudflareWorkersAI({
                accountId: "test-account",
              }).model("@cf/meta/llama-3.1-8b-instruct"),
              prompt: "Say hello.",
            }),
          )
          .pipe(
            withEnv({
              CLOUDFLARE_API_KEY: undefined,
              CLOUDFLARE_WORKERS_AI_TOKEN: name === "CLOUDFLARE_WORKERS_AI_TOKEN" ? "test-token" : undefined,
              CLOUDFLARE_API_TOKEN: name === "CLOUDFLARE_API_TOKEN" ? "test-token" : undefined,
            }),
            Effect.provide(
              dynamicResponse((input) =>
                Effect.gen(function* () {
                  const web = yield* HttpClientRequest.toWeb(input.request).pipe(Effect.orDie)
                  expect(web.headers.get("authorization")).toBe("Bearer test-token")
                  return input.respond(
                    sseEvents(deltaChunk({ role: "assistant", content: "Hello" }), deltaChunk({}, "stop")),
                    { headers: { "content-type": "text/event-stream" } },
                  )
                }),
              ),
            ),
          ),
      )
    }),
  )
})
