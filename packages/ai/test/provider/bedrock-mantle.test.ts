import { describe, expect } from "bun:test"
import { Effect } from "effect"
import { HttpClientRequest } from "effect/http"
import { AI, ai, StreamEvent, Message, ToolDefinition } from "../../src/effect.js"
import { AmazonBedrock } from "../../src/providers/amazon-bedrock.js"
import { OpenResponses } from "../../src/protocols/open-responses.js"
import { compileRequest } from "../../src/route/client.js"
import { it } from "../lib/effect.js"
import { withProcessEnv } from "../lib/env.js"
import { dynamicResponse, fixedResponse } from "../lib/http.js"
import { sseEvents } from "../lib/sse.js"
import { recordedTests } from "../recorded-test.js"
import { generateResponse } from "../lib/response.js"

const credentials = {
  region: "us-east-2",
  accessKeyId: "AKIAIOSFODNN7EXAMPLE",
  secretAccessKey: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
}

describe("Amazon Bedrock Mantle provider", () => {
  it.effect("exposes Mantle Responses, Chat and Messages", () =>
    Effect.gen(function* () {
      const provider = AmazonBedrock.amazonBedrock({ credentials })
      expect(provider.model("openai.gpt-oss-120b", { api: "responses" }).api.transport).toBe(
        OpenResponses.httpTransport,
      )
      const chat = yield* compileRequest(
        ai.request({ model: provider.model("openai.gpt-oss-120b", { api: "chat-completions" }), prompt: "Hi" }),
      )
      const messages = yield* compileRequest(
        ai.request({
          model: provider.model("anthropic.claude-opus-4-8", { api: "messages" }),
          prompt: "Hi",
          cache: "none",
        }),
      )
      const responses = yield* compileRequest(
        ai.request({ model: provider.model("openai.gpt-oss-120b", { api: "responses" }), prompt: "Hi" }),
      )

      expect(chat).toMatchObject({
        api: "chat-completions",
        protocol: "openai-chat",
        body: { model: "openai.gpt-oss-120b" },
      })
      expect(messages).toMatchObject({
        api: "messages",
        protocol: "anthropic-messages",
        body: { model: "anthropic.claude-opus-4-8", stream: true },
      })
      expect(responses).toMatchObject({
        api: "responses",
        protocol: "open-responses",
        body: { model: "openai.gpt-oss-120b", store: false },
      })
      expect(provider.model("openai.gpt-oss-120b", { api: "responses" }).api.metadataKey).toBe("mantle")
      expect(provider.model("openai.gpt-oss-120b", { api: "chat-completions" }).api.metadataKey).toBe("mantle")
      expect(provider.model("anthropic.claude-opus-4-8", { api: "messages" }).api.metadataKey).toBe("mantle")
    }),
  )

  it.effect("preserves configured top-p generation defaults for Chat, Messages, and Responses", () =>
    Effect.gen(function* () {
      const settings = { apiKey: "test-key", topP: 0.8 }
      const chat = yield* compileRequest(
        ai.request({
          model: AmazonBedrock.amazonBedrock(settings).model("openai.gpt-oss-safeguard-20b", {
            api: "chat-completions",
          }),
          prompt: "Hi",
        }),
      )
      const messages = yield* compileRequest(
        ai.request({
          model: AmazonBedrock.amazonBedrock(settings).model("anthropic.claude-opus-4-8", { api: "messages" }),
          prompt: "Hi",
        }),
      )
      const responses = yield* compileRequest(
        ai.request({
          model: AmazonBedrock.amazonBedrock(settings).model("openai.gpt-oss-120b", { api: "responses" }),
          prompt: "Hi",
        }),
      )

      expect(chat.body.top_p).toBe(0.8)
      expect(messages.body.top_p).toBe(0.8)
      expect(responses.body.top_p).toBe(0.8)
    }),
  )

  it.effect("uses the Mantle endpoint and signing service across Responses and Messages", () =>
    Effect.gen(function* () {
      const seen: Array<{ readonly url: string; readonly authorization: string | undefined }> = []
      const configured = AmazonBedrock.amazonBedrock({ credentials, region: "us-west-1" })
      for (const selected of [
        configured.model("openai.gpt-oss-120b", { api: "responses" }),
        configured.model("anthropic.claude-opus-4-8", { api: "messages" }),
      ]) {
        yield* AI.generate(ai.request({ model: selected, prompt: "Hi" })).pipe(
          Effect.provide(
            dynamicResponse((input) =>
              Effect.gen(function* () {
                const request = yield* HttpClientRequest.toWeb(input.request)
                seen.push({ url: request.url, authorization: request.headers.get("authorization") ?? undefined })
                return input.respond("", { headers: { "content-type": "text/event-stream" } })
              }),
            ),
          ),
          Effect.flip,
        )
      }

      expect(seen.map((item) => item.url)).toEqual([
        "https://bedrock-mantle.us-west-1.api.aws/v1/responses",
        "https://bedrock-mantle.us-west-1.api.aws/anthropic/v1/messages",
      ])
      expect(seen.every((item) => item.authorization?.includes("/us-west-1/bedrock-mantle/aws4_request"))).toBe(true)
    }).pipe(withProcessEnv({ AWS_BEARER_TOKEN_BEDROCK: undefined })),
  )

  it.effect("applies inline cache breakpoints on Mantle Messages", () =>
    Effect.gen(function* () {
      const model = AmazonBedrock.amazonBedrock({ apiKey: "test-key" }).model("anthropic.claude-opus-4-8", {
        api: "messages",
      })
      const prepared = yield* compileRequest(
        ai.request({
          model,
          system: "You are concise.",
          messages: [Message.user("Hello")],
          cache: "auto",
        }),
      )

      expect(prepared.body.system).toEqual([
        { type: "text", text: "You are concise.", cache_control: { type: "ephemeral" } },
      ])
      expect(prepared.body.messages).toEqual([
        { role: "user", content: [{ type: "text", text: "Hello", cache_control: { type: "ephemeral" } }] },
      ])
    }),
  )

  it.effect("signs with the Mantle service using default-chain credentials", () =>
    Effect.gen(function* () {
      const seen: Array<string | undefined> = []
      const model = AmazonBedrock.amazonBedrock({ region: "us-west-1" }).model("openai.gpt-oss-120b", {
        api: "responses",
      })
      yield* AI.generate(ai.request({ model, prompt: "Hi" })).pipe(
        Effect.provide(
          dynamicResponse((input) =>
            Effect.gen(function* () {
              const request = yield* HttpClientRequest.toWeb(input.request)
              seen.push(request.headers.get("authorization") ?? undefined)
              return input.respond("", { headers: { "content-type": "text/event-stream" } })
            }),
          ),
        ),
        Effect.flip,
      )

      expect(seen[0]).toContain("Credential=AKIACHAINEXAMPLE/")
      expect(seen[0]).toContain("/us-west-1/bedrock-mantle/aws4_request")
    }).pipe(
      withProcessEnv({
        AWS_BEARER_TOKEN_BEDROCK: undefined,
        AWS_PROFILE: undefined,
        AWS_ACCESS_KEY_ID: "AKIACHAINEXAMPLE",
        AWS_SECRET_ACCESS_KEY: "chain-secret",
        AWS_SESSION_TOKEN: undefined,
      }),
    ),
  )

  it.effect("supports bearer authentication and custom base URLs", () =>
    Effect.gen(function* () {
      const seen: Array<{ readonly url: string; readonly authorization: string | undefined }> = []
      const model = AmazonBedrock.amazonBedrock({
        apiKey: "test-key",
        baseURL: "https://mantle.test/v1",
      }).model("openai.gpt-oss-safeguard-20b", { api: "chat-completions" })
      yield* AI.generate(ai.request({ model, prompt: "Hi" })).pipe(
        Effect.provide(
          dynamicResponse((input) =>
            Effect.gen(function* () {
              const request = yield* HttpClientRequest.toWeb(input.request)
              seen.push({ url: request.url, authorization: request.headers.get("authorization") ?? undefined })
              return input.respond(sseEvents({ choices: [{ delta: {}, finish_reason: "stop" }] }), {
                headers: { "content-type": "text/event-stream" },
              })
            }),
          ),
        ),
      )

      expect(seen).toEqual([{ url: "https://mantle.test/v1/chat/completions", authorization: "Bearer test-key" }])
    }),
  )

  it.effect("replays reasoning with Mantle's message-prefixed item ids", () =>
    Effect.gen(function* () {
      const model = AmazonBedrock.amazonBedrock({ apiKey: "test-key" }).model("openai.gpt-oss-120b", {
        api: "responses",
      })
      const item = { type: "reasoning", id: "msg_95d4d0af4350432a", encrypted_content: "mantle-state" }
      const response = yield* generateResponse(ai.request({ model, prompt: "Think." })).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              { type: "response.output_item.added", item },
              { type: "response.reasoning_summary_text.delta", item_id: item.id, delta: "Considering." },
              { type: "response.output_item.done", item },
              { type: "response.completed", response: { id: "resp_1" } },
            ),
          ),
        ),
      )

      const prepared = yield* compileRequest(
        ai.request({ model, messages: [response.message, Message.user("Continue.")] }),
      )

      expect(response.message.content.find((part) => part.type === "reasoning")?.providerMetadata).toEqual({
        mantle: { itemId: "msg_95d4d0af4350432a", reasoningEncryptedContent: "mantle-state" },
      })
      expect(prepared.body.input).toEqual([
        {
          type: "reasoning",
          id: "msg_95d4d0af4350432a",
          summary: [{ type: "summary_text", text: "Considering." }],
          encrypted_content: "mantle-state",
        },
        { type: "message", role: "user", content: [{ type: "input_text", text: "Continue." }] },
      ])
    }),
  )
})

const recorded = recordedTests({
  prefix: "bedrock-mantle",
  provider: "amazon-bedrock",
  protocol: "open-responses",
  requires: ["AWS_BEARER_TOKEN_BEDROCK"],
  metadata: { model: "openai.gpt-oss-120b" },
})

describe("Amazon Bedrock Mantle recorded", () => {
  recorded.effect("streams text", () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(
        ai.request({
          model: AmazonBedrock.amazonBedrock({
            apiKey: process.env.AWS_BEARER_TOKEN_BEDROCK ?? "fixture",
            region: "us-east-1",
          }).model("openai.gpt-oss-120b", { api: "responses" }),
          prompt: "Reply with exactly: hello",
          maxTokens: 256,
          temperature: 0,
        }),
      )

      expect(response.text.trim().toLowerCase()).toBe("hello")
    }),
  )
})

const recordedMessages = recordedTests({
  prefix: "bedrock-mantle-messages",
  provider: "amazon-bedrock",
  protocol: "anthropic-messages",
  requires: ["AWS_BEARER_TOKEN_BEDROCK"],
  options: { redact: { allowRequestHeaders: ["anthropic-version", "anthropic-beta"] } },
})

const mantleMessages = (modelID: string) =>
  AmazonBedrock.amazonBedrock({
    apiKey: process.env.AWS_BEARER_TOKEN_BEDROCK ?? "fixture",
    region: "us-east-1",
  }).model(modelID, { api: "messages" })

const weatherTool = ToolDefinition.make({
  name: "get_weather",
  description: "Get the current weather in a city",
  inputSchema: {
    type: "object",
    properties: { city: { type: "string", enum: ["Paris"] } },
    required: ["city"],
    additionalProperties: false,
  },
})

describe("Amazon Bedrock Mantle Messages recorded", () => {
  recordedMessages.effect.with(
    "replays signed thinking through a tool loop and native system update",
    { tags: ["tool", "tool-loop", "reasoning", "system-update"], metadata: { model: "anthropic.claude-opus-4-8" } },
    () =>
      Effect.gen(function* () {
        const model = mantleMessages("anthropic.claude-opus-4-8")
        const initial = ai.request({
          model,
          system: "You are a concise assistant.",
          prompt:
            "First calculate 37 * 43. Then call get_weather for Paris. After receiving the tool result, state both the product and the weather.",
          tools: [weatherTool],
          providerOptions: {
            thinking: { type: "adaptive", display: "summarized" },
            effort: "medium",
          },
          maxTokens: 2048,
        })
        const first = yield* generateResponse(initial)
        expect(first.finish.reason).toBe("tool-calls")
        expect(first.toolCalls).toMatchObject([{ name: "get_weather", input: { city: "Paris" } }])
        expect(first.reasoning.length).toBeGreaterThan(0)
        expect(first.events.some((event) => event.type === "tool-input-delta")).toBe(true)
        const reasoningPart = first.message.content.find((part) => part.type === "reasoning")
        const signature = (reasoningPart?.providerMetadata?.mantle as { readonly signature?: unknown } | undefined)
          ?.signature
        expect(typeof signature).toBe("string")

        const followUp = {
          ...initial,
          messages: [
            ...initial.messages,
            first.message,
            ...first.toolCalls.map((call) =>
              Message.tool({ id: call.id, name: call.name, result: { condition: "sunny", temperatureC: 18 } }),
            ),
            Message.system("Reply in French in one short sentence."),
          ],
        }
        const compiled = yield* compileRequest(followUp)
        expect(compiled.body.messages[1]?.content[0]).toEqual({
          type: "thinking",
          thinking: first.reasoning,
          signature: signature as string,
        })
        expect(compiled.body.messages.at(-1)).toEqual({
          role: "system",
          content: [
            { type: "text", text: "Reply in French in one short sentence.", cache_control: { type: "ephemeral" } },
          ],
        })

        const second = yield* generateResponse(followUp)
        expect(second.finish.reason).toBe("stop")
        expect(second.text).toContain("1591")
        expect(second.text).toContain("18")
      }),
    120_000,
  )

  recordedMessages.effect.with(
    "lowers system updates to wrapped user text on Haiku 4.5 with budget thinking",
    { tags: ["reasoning", "system-update"], metadata: { model: "anthropic.claude-haiku-4-5" } },
    () =>
      Effect.gen(function* () {
        const request = ai.request({
          model: mantleMessages("anthropic.claude-haiku-4-5"),
          messages: [Message.user("What is 19 multiplied by 23?"), Message.system("Reply with only the integer.")],
          providerOptions: {
            thinking: { type: "enabled", budgetTokens: 1024 },
          },
          maxTokens: 2048,
        })
        const compiled = yield* compileRequest(request)
        expect(compiled.body.thinking).toEqual({ type: "enabled", budget_tokens: 1024 })
        expect(compiled.body.messages.some((message) => message.role === "system")).toBe(false)

        const response = yield* generateResponse(request)
        expect(response.finish.reason).toBe("stop")
        expect(response.reasoning.length).toBeGreaterThan(0)
        expect(response.text.trim()).toContain("437")
      }),
    120_000,
  )

  recordedMessages.effect.with(
    "applies mid-conversation effort updates and thinking block binding on Opus 5.5",
    { tags: ["reasoning", "effort-update"], metadata: { model: "anthropic.claude-opus-5-5" } },
    () =>
      Effect.gen(function* () {
        const model = mantleMessages("anthropic.claude-opus-5-5")
        const firstRequest = ai.request({
          model,
          prompt: "Compute 37 * 43 step by step, then reply with only the integer.",
          providerOptions: {
            thinking: { type: "adaptive", display: "summarized" },
            effort: "high",
          },
          maxTokens: 2048,
        })
        const firstCompiled = yield* compileRequest(firstRequest)
        expect(firstCompiled.body.thinking).toEqual({
          type: "adaptive",
          display: "summarized",
          block_binding: { prefix_mismatch_behavior: "drop_block" },
        })

        const first = yield* generateResponse(firstRequest)
        expect(first.finish.reason).toBe("stop")
        expect(first.reasoning.length).toBeGreaterThan(0)
        expect(first.text.replaceAll(",", "")).toContain("1591")

        const secondRequest = ai.request({
          model,
          messages: [
            ...firstRequest.messages,
            first.message,
            Message.effort({ effort: "low", previous: "high" }),
            Message.user("Add 9 to that result. Reply with only the integer."),
          ],
          providerOptions: {
            thinking: { type: "adaptive", display: "summarized" },
            effort: "low",
          },
          maxTokens: 2048,
        })
        const secondCompiled = yield* compileRequest(secondRequest)
        expect(secondCompiled.body.output_config).toEqual({ effort: "high" })
        expect(secondCompiled.body.messages.filter((message) => message.role === "system")).toEqual([
          { role: "system", content: [], output_config: { effort: "low" } },
        ])

        const second = yield* generateResponse(secondRequest)
        expect(second.finish.reason).toBe("stop")
        expect(second.text.replaceAll(",", "")).toContain("1600")
      }),
    120_000,
  )

  recordedMessages.effect.with(
    "strips unsupported mid-conversation effort updates on Opus 5.0",
    { tags: ["reasoning", "effort-update"], metadata: { model: "anthropic.claude-opus-5" } },
    () =>
      Effect.gen(function* () {
        const request = ai.request({
          model: mantleMessages("anthropic.claude-opus-5"),
          messages: [
            Message.user("What is 12 + 30?"),
            Message.assistant("42"),
            Message.effort({ effort: "low", previous: "high" }),
            Message.user("Add 8 to that result. Reply with only the integer."),
          ],
          providerOptions: {
            thinking: { type: "adaptive", display: "summarized" },
            effort: "low",
          },
          maxTokens: 1024,
        })
        const compiled = yield* compileRequest(request)
        expect(compiled.body.output_config).toEqual({ effort: "low" })
        expect(compiled.body.messages.some((message) => message.role === "system")).toBe(false)

        const response = yield* generateResponse(request)
        expect(response.finish.reason).toBe("stop")
        expect(response.text.trim()).toContain("50")
      }),
    120_000,
  )
})
