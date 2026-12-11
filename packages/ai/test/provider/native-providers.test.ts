import { internal } from "../../src/api-internal.js"
import { describe, expect, test } from "bun:test"
import { ConfigProvider, Effect } from "effect"
import { HttpClientRequest } from "effect/http"
import { ai, Message, ToolDefinition } from "../../src/effect.js"
import { AmazonBedrock } from "../../src/providers/amazon-bedrock.js"
import { Anthropic } from "../../src/providers/anthropic.js"
import { AnthropicCompatible } from "../../src/providers/anthropic-compatible.js"
import { Azure } from "../../src/providers/azure.js"
import { Baseten } from "../../src/providers/baseten.js"
import { Cerebras } from "../../src/providers/cerebras.js"
import { CloudflareAIGateway } from "../../src/providers/cloudflare-ai-gateway.js"
import { CloudflareWorkersAI } from "../../src/providers/cloudflare-workers-ai.js"
import { DeepInfra } from "../../src/providers/deepinfra.js"
import { DeepSeek } from "../../src/providers/deepseek.js"
import { Fireworks } from "../../src/providers/fireworks.js"
import { Google } from "../../src/providers/google.js"
import { GoogleVertex } from "../../src/providers/google-vertex.js"
import { Groq } from "../../src/providers/groq.js"
import { OpenAI } from "../../src/providers/openai.js"
import { OpenAICompatible } from "../../src/providers/openai-compatible.js"
import { OpenAICompatibleResponses } from "../../src/providers/openai-compatible-responses.js"
import { OpenRouter } from "../../src/providers/openrouter.js"
import { TogetherAI } from "../../src/providers/togetherai.js"
import { XAI } from "../../src/providers/xai.js"
import { compileRequest } from "../../src/route/client.js"
import { it } from "../lib/effect.js"
import { dynamicResponse } from "../lib/http.js"
import { sseEvents } from "../lib/sse.js"

describe("native OpenAI-compatible providers", () => {
  test("assigns provider-owned metadata namespaces across native APIs", () => {
    const vertex = { project: "project", accessToken: "token" }
    const providers = [
      [OpenAI.openai({ apiKey: "test" }).model("model", { api: "chat-completions" }), "openai"],
      [OpenAI.openai({ apiKey: "test" }).model("model"), "openai"],
      [Azure.azure({ resourceName: "resource", apiKey: "test" }).model("model", { api: "chat-completions" }), "azure"],
      [Azure.azure({ resourceName: "resource", apiKey: "test" }).model("model"), "azure"],
      [AmazonBedrock.amazonBedrock({ apiKey: "test" }).model("model"), "bedrock"],
      [AmazonBedrock.amazonBedrock({ apiKey: "test" }).model("model", { api: "chat-completions" }), "mantle"],
      [AmazonBedrock.amazonBedrock({ apiKey: "test" }).model("model", { api: "messages" }), "mantle"],
      [AmazonBedrock.amazonBedrock({ apiKey: "test" }).model("model", { api: "responses" }), "mantle"],
      [Google.google({ apiKey: "test" }).model("model"), "google"],
      [GoogleVertex.googleVertex(vertex).model("model"), "vertex"],
      [GoogleVertex.googleVertex(vertex).model("model", { api: "chat-completions" }), "vertex"],
      [GoogleVertex.googleVertex(vertex).model("model", { api: "responses" }), "vertex"],
      [GoogleVertex.googleVertex(vertex).model("model", { api: "messages" }), "vertex"],
      [Anthropic.anthropic({ apiKey: "test" }).model("model"), "anthropic"],
      [
        AnthropicCompatible.anthropicCompatible({ baseURL: "https://example.test/v1", provider: "minimax" }).model(
          "model",
        ),
        "minimax",
      ],
      [
        OpenAICompatible.openaiCompatible({ baseURL: "https://example.test/v1", provider: "custom" }).model("model"),
        "custom",
      ],
      [
        OpenAICompatibleResponses.openaiCompatibleResponses({
          baseURL: "https://example.test/v1",
          provider: "custom",
        }).model("model"),
        "custom",
      ],
      [Cerebras.cerebras({ apiKey: "test" }).model("model"), "cerebras"],
      [Baseten.baseten({ apiKey: "test" }).model("model"), "baseten"],
      [DeepSeek.deepseek({ apiKey: "test" }).model("model"), "deepseek"],
      [Fireworks.fireworks({ apiKey: "test" }).model("model"), "fireworks"],
      [DeepInfra.deepinfra({ apiKey: "test" }).model("model"), "deepinfra"],
      [Groq.groq({ apiKey: "test" }).model("model"), "groq"],
      [TogetherAI.togetherai({ apiKey: "test" }).model("model"), "togetherai"],
      [CloudflareAIGateway.cloudflareAIGateway({ accountId: "account" }).model("model"), "cloudflare-ai-gateway"],
      [CloudflareWorkersAI.cloudflareWorkersAI({ accountId: "account" }).model("model"), "cloudflare-workers-ai"],
      [OpenRouter.openrouter({ apiKey: "test" }).model("model"), "openrouter"],
      [XAI.xai({ apiKey: "test" }).model("model", { api: "chat-completions" }), "xai"],
      [XAI.xai({ apiKey: "test" }).model("model"), "xai"],
    ] as const

    for (const [model, key] of providers) expect(model.api.metadataKey).toBe(key)
  })

  test("preserves native Together AI and Cerebras provider and API identities", () => {
    const together = TogetherAI.togetherai({ apiKey: "fixture" }).model("meta-llama/Llama-3.3-70B")
    const cerebras = Cerebras.cerebras({ apiKey: "fixture" }).model("qwen-3-235b-a22b")

    expect(together).toMatchObject({
      provider: "togetherai",
      compatibility: { maxTokensField: "max_tokens" },
      capabilities: { tools: { strict: false } },
    })
    expect(together.api.name).toBe("chat-completions")
    expect(together.api.metadataKey).toBe("togetherai")
    expect(internal(together.api).protocol.id).toBe("openai-chat")
    expect(together.api.baseURL).toBe("https://api.together.xyz/v1")
    expect(cerebras).toMatchObject({
      provider: "cerebras",
      compatibility: { maxTokensField: "max_tokens", reasoningField: "reasoning" },
    })
    expect(cerebras.api.name).toBe("chat-completions")
    expect(cerebras.api.metadataKey).toBe("cerebras")
    expect(internal(cerebras.api).protocol.id).toBe("openai-chat")
    expect(cerebras.api.baseURL).toBe("https://api.cerebras.ai/v1")
  })

  it.effect("preserves extracted providers' Chat requests and identity through custom endpoints", () =>
    Effect.gen(function* () {
      const settings = {
        apiKey: "fixture",
        baseURL: "https://gateway.example/v1",
        reasoningEffort: "high" as const,
      }
      const natives = [
        [Baseten.baseten(settings).model("test-model"), "baseten"],
        [DeepSeek.deepseek(settings).model("test-model"), "deepseek"],
        [Fireworks.fireworks(settings).model("test-model"), "fireworks"],
      ] as const
      for (const [selected, id] of natives) {
        expect(String(selected.provider)).toBe(id)
        expect(selected.api.name).toBe("chat-completions")
        expect(selected.api.metadataKey).toBe(id)
        expect(internal(selected.api).protocol.id).toBe("openai-chat")
        expect(selected.api.baseURL).toBe(settings.baseURL)
        const input = {
          prompt: "Use a tool.",
          maxTokens: 48,
          tools: [ToolDefinition.make({ name: "lookup", description: "Lookup data", inputSchema: { type: "object" } })],
        }
        const native = yield* compileRequest(ai.request({ ...input, model: selected }))
        const generic = yield* compileRequest(
          ai.request({
            ...input,
            model: OpenAICompatible.openaiCompatible({ ...settings, provider: id }).model("test-model"),
          }),
        )
        expect(generic.body).toEqual({ ...native.body, tool_choice: "auto" })
      }
    }),
  )

  test("preserves native DeepInfra provider and API identity", () => {
    const deepinfra = DeepInfra.deepinfra({ apiKey: "fixture" }).model("google/gemma-3-27b-it")
    expect(deepinfra).toMatchObject({
      provider: "deepinfra",
      compatibility: { maxTokensField: "max_tokens", reasoningField: "reasoning_content" },
    })
    expect(deepinfra.api.name).toBe("chat-completions")
    expect(deepinfra.api.metadataKey).toBe("deepinfra")
    expect(internal(deepinfra.api).protocol.id).toBe("openai-chat")
    expect(deepinfra.api.baseURL).toBe("https://api.deepinfra.com/v1/openai")
  })

  it.effect("applies native provider request defaults even with a custom gateway URL", () =>
    Effect.gen(function* () {
      const together = yield* compileRequest(
        ai.request({
          model: TogetherAI.model("llama", { apiKey: "fixture", baseURL: "https://gateway.example/v1" }),
          prompt: "Use a tool.",
          maxTokens: 32,
          tools: [
            ToolDefinition.make({ name: "lookup", description: "Look up data", inputSchema: { type: "object" } }),
          ],
          store: true,
        }),
      )

      expect(together.body).toMatchObject({
        max_tokens: 32,
        stream_options: { include_usage: true },
        tools: [{ function: { name: "lookup" } }],
      })
      expect(together.body).not.toHaveProperty("max_completion_tokens")
      expect(together.body).not.toHaveProperty("store")
      expect(together.body.tools?.[0]?.function).not.toHaveProperty("strict")

      const cerebras = yield* compileRequest(
        ai.request({
          model: Cerebras.model("qwen", { apiKey: "fixture", baseURL: "https://gateway.example/v1" }),
          maxTokens: 48,
          messages: [
            Message.user("Think first."),
            Message.assistant([
              { type: "reasoning", text: "A deliberate thought." },
              { type: "text", text: "An answer." },
            ]),
            Message.user("Continue."),
          ],
          store: true,
        }),
      )

      expect(cerebras.body).toMatchObject({
        max_tokens: 48,
        messages: [
          { role: "user", content: "Think first." },
          { role: "assistant", content: "An answer.", reasoning: "A deliberate thought." },
          { role: "user", content: "Continue." },
        ],
      })
      expect(cerebras.body).not.toHaveProperty("max_completion_tokens")
      expect(cerebras.body).not.toHaveProperty("store")
      expect(cerebras.body.messages[1]).not.toHaveProperty("reasoning_content")
    }),
  )

  test("normalizes DeepInfra API roots without duplicating the OpenAI path", () => {
    for (const baseURL of [
      "https://gateway.example/v1",
      "https://gateway.example/v1/",
      "https://gateway.example/v1/openai",
      "https://gateway.example/v1/openai/",
    ]) {
      expect(DeepInfra.deepinfra({ apiKey: "fixture", baseURL }).model("gemma").api.baseURL).toBe(
        "https://gateway.example/v1/openai",
      )
    }
  })

  test("maps package settings onto native executable models", () => {
    for (const native of [Baseten, Cerebras, DeepSeek, Fireworks, TogetherAI]) {
      const selected = native.model("provider-model", {
        apiKey: "fixture",
        baseURL: "https://gateway.example/v1",
        headers: { "x-application": "opencode" },
        body: { service_tier: "priority" },
        reasoningEffort: "high",
      })

      expect(selected.api.baseURL).toBe("https://gateway.example/v1")
      expect(selected.options?.http?.headers).toEqual({ "x-application": "opencode" })
      expect(selected.options?.http?.body).toEqual({ service_tier: "priority" })
      expect(selected.options?.native).toEqual({ reasoningEffort: "high" })
    }
  })

  it.effect("resolves provider environment credentials and preserves deprecated Together credentials", () =>
    Effect.gen(function* () {
      const scenarios = [
        {
          model: Baseten.baseten().model("model"),
          env: { BASETEN_API_KEY: "baseten-secret" },
          token: "baseten-secret",
          url: "https://inference.baseten.co/v1/chat/completions",
        },
        {
          model: DeepSeek.deepseek().model("deepseek-chat"),
          env: { DEEPSEEK_API_KEY: "deepseek-secret" },
          token: "deepseek-secret",
          url: "https://api.deepseek.com/v1/chat/completions",
        },
        {
          model: Fireworks.fireworks().model("model"),
          env: { FIREWORKS_API_KEY: "fireworks-secret" },
          token: "fireworks-secret",
          url: "https://api.fireworks.ai/inference/v1/chat/completions",
        },
        {
          model: TogetherAI.togetherai().model("llama"),
          env: { TOGETHER_API_KEY: "together-primary", TOGETHER_AI_API_KEY: "together-legacy" },
          token: "together-primary",
          url: "https://api.together.xyz/v1/chat/completions",
        },
        {
          model: TogetherAI.togetherai().model("llama"),
          env: { TOGETHER_AI_API_KEY: "together-legacy" },
          token: "together-legacy",
          url: "https://api.together.xyz/v1/chat/completions",
        },
        {
          model: Cerebras.cerebras().model("qwen"),
          env: { CEREBRAS_API_KEY: "cerebras-secret" },
          token: "cerebras-secret",
          url: "https://api.cerebras.ai/v1/chat/completions",
        },
        {
          model: DeepInfra.deepinfra().model("gemma"),
          env: { DEEPINFRA_API_KEY: "deepinfra-secret" },
          token: "deepinfra-secret",
          url: "https://api.deepinfra.com/v1/openai/chat/completions",
        },
        {
          model: Groq.groq().model("llama"),
          env: { GROQ_API_KEY: "groq-secret" },
          token: "groq-secret",
          url: "https://api.groq.com/openai/v1/chat/completions",
        },
      ]

      yield* Effect.forEach(scenarios, (scenario) =>
        ai.generate(ai.request({ model: scenario.model, prompt: "Say hello." })).pipe(
          Effect.provide(
            dynamicResponse((input) =>
              Effect.gen(function* () {
                const request = yield* HttpClientRequest.toWeb(input.request).pipe(Effect.orDie)
                expect(request.url).toBe(scenario.url)
                expect(request.headers.get("authorization")).toBe(`Bearer ${scenario.token}`)
                return input.respond(
                  sseEvents(
                    { id: "chatcmpl_fixture", choices: [{ delta: { content: "Hello" }, finish_reason: null }] },
                    { id: "chatcmpl_fixture", choices: [{ delta: {}, finish_reason: "stop" }] },
                  ),
                  { headers: { "content-type": "text/event-stream" } },
                )
              }),
            ),
          ),
          Effect.provide(ConfigProvider.layer(ConfigProvider.fromEnv({ env: scenario.env }))),
          Effect.tap((response) => Effect.sync(() => expect(Message.text(response.message)).toBe("Hello"))),
        ),
      )
    }),
  )
})
