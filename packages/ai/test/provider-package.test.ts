import { internal } from "../src/api-internal.js"
import { describe, expect, test } from "bun:test"
import { Effect } from "effect"
import { model } from "@opencode/ai/providers/openai"
import { ai, type LanguageModel } from "../src/effect.js"
import { Endpoint } from "../src/route/endpoint.js"
import { inProcessEnv } from "./lib/env.js"

const configuration = (provider: string, message: string) =>
  expect.objectContaining({ reason: expect.objectContaining({ _tag: "ProviderConfiguration", provider, message }) })

// Making a model checks its settings and reads its base URL; a bad setting throws as a typed error.
const failure = (make: () => LanguageModel) => {
  try {
    make()
  } catch (error) {
    return error
  }
  throw new Error("expected the model to throw")
}

describe("provider package entrypoints", () => {
  test("maps Alibaba API entrypoints onto explicit regional routes", async () => {
    const modules = await Promise.all([
      import("@opencode/ai/providers/alibaba"),
      import("@opencode/ai/providers/alibaba/chat"),
      import("@opencode/ai/providers/alibaba/messages"),
      import("@opencode/ai/providers/alibaba/responses"),
    ])
    const settings = {
      region: "eu-central-1",
      workspaceID: "llm-fixture",
      apiKey: "fixture",
      headers: { "x-test": "fixture" },
      body: { extension: true },
    }
    const routes = ["chat-completions", "chat-completions", "messages", "responses"]
    modules.forEach((module, index) => {
      const model = module.model("qwen3.8-max", settings)
      expect(model.provider).toBe("alibaba")
      expect(model.api.name).toBe(routes[index])
      expect(model.api.baseURL).toBe(
        `https://llm-fixture.eu-central-1.maas.aliyuncs.com/${index === 2 ? "apps/anthropic/v1" : "compatible-mode/v1"}`,
      )
      expect(model.options?.http?.headers).toEqual(settings.headers)
      expect(model.options?.http?.body).toEqual(settings.body)
    })
  })

  test("maps Moonshot API entrypoints onto provider-owned routes", async () => {
    const modules = await Promise.all([
      import("@opencode/ai/providers/moonshot"),
      import("@opencode/ai/providers/moonshot/chat"),
      import("@opencode/ai/providers/moonshot/messages"),
      import("@opencode/ai/providers/moonshot/responses"),
    ])
    const settings = {
      apiKey: "fixture",
      baseURL: "https://gateway.example/v1",
      headers: { "x-application": "fixture" },
      body: { future_option: true },
    }
    const routes = ["chat-completions", "chat-completions", "messages", "responses"]
    modules.forEach((module, index) => {
      const selected = module.model("kimi-k3", settings)
      expect(selected.provider).toBe("moonshotai")
      expect(selected.api.name).toBe(routes[index])
      expect(selected.api.baseURL).toBe(settings.baseURL)
      expect(selected.options?.http?.headers).toEqual(settings.headers)
      expect(selected.options?.http?.body).toEqual(settings.body)
    })
  })

  test("maps OpenRouter, DigitalOcean and Venice Responses entrypoints onto provider-owned routes", async () => {
    const providers = [
      [
        "openrouter",
        "https://openrouter.ai/api/v1",
        "openrouter-responses",
        await import("@opencode/ai/providers/openrouter/responses"),
      ],
      [
        "digitalocean",
        "https://inference.do-ai.run/v1",
        "open-responses",
        await import("@opencode/ai/providers/digitalocean/responses"),
      ],
      [
        "venice",
        "https://api.venice.ai/api/v1",
        "open-responses",
        await import("@opencode/ai/providers/venice/responses"),
      ],
    ] as const
    const settings = {
      apiKey: "fixture",
      headers: { "x-test": "fixture" },
      body: { future_option: true },
      reasoningEffort: "low",
    }
    for (const [provider, baseURL, protocol, module] of providers) {
      const selected = module.model("gpt-5.4", settings)
      expect(selected.provider).toBe(provider)
      expect(selected.api.name).toBe("responses")
      expect(internal(selected.api).protocol.id).toBe(protocol)
      expect(internal(selected.api)).toMatchObject({ baseURL, path: "/responses" })
      expect(selected.options?.http?.headers).toEqual(settings.headers)
      expect(selected.options?.http?.body).toEqual(settings.body)
      expect(selected.options?.native).toEqual({
        reasoningEffort: "low",
        store: false,
        include: ["reasoning.encrypted_content"],
      })
      expect(module.model("gpt-5.4", { ...settings, baseURL: "https://gateway.test/v1" }).api.baseURL).toBe(
        "https://gateway.test/v1",
      )
    }
  })

  test("maps Cohere entrypoints onto native and compatibility routes", async () => {
    const modules = await Promise.all([
      import("@opencode/ai/providers/cohere"),
      import("@opencode/ai/providers/cohere/chat"),
    ])
    const settings = { apiKey: "fixture", headers: { "x-test": "fixture" }, body: { future_option: true } }
    const routes = [
      ["cohere-chat", "https://api.cohere.com/v2"],
      ["chat-completions", "https://api.cohere.ai/compatibility/v1"],
    ]
    modules.forEach((module, index) => {
      const selected = module.model("command-a-03-2025", settings)
      expect(selected.provider).toBe("cohere")
      expect([selected.api.name, selected.api.baseURL]).toEqual(routes[index])
      expect(selected.options?.http?.headers).toEqual(settings.headers)
      expect(selected.options?.http?.body).toEqual(settings.body)
    })
  })

  test("maps MiniMax API entrypoints onto provider-owned routes", async () => {
    const modules = await Promise.all([
      import("@opencode/ai/providers/minimax"),
      import("@opencode/ai/providers/minimax/messages"),
      import("@opencode/ai/providers/minimax/chat"),
      import("@opencode/ai/providers/minimax/responses"),
    ])
    const settings = {
      apiKey: "fixture",
      baseURL: "https://gateway.example/v1",
      headers: { "x-application": "opencode" },
      body: { service_tier: "priority" },
    }
    const routes = ["messages", "messages", "chat-completions", "responses"]
    modules.forEach((module, index) => {
      const selected = module.model("MiniMax-M3", settings)
      expect(selected.provider).toBe("minimax")
      expect(selected.api.name).toBe(routes[index])
      expect(selected.api.baseURL).toBe(settings.baseURL)
      expect(selected.options?.http?.headers).toEqual(settings.headers)
      expect(selected.options?.http?.body).toEqual(settings.body)
    })
  })

  test("maps ZAI and Coding Plan entrypoints onto distinct provider-owned routes", async () => {
    const modules = await Promise.all([
      import("@opencode/ai/providers/zai"),
      import("@opencode/ai/providers/zai/chat"),
      import("@opencode/ai/providers/zai-coding-plan"),
      import("@opencode/ai/providers/zai-coding-plan/chat"),
      import("@opencode/ai/providers/zai-coding-plan/messages"),
      import("@opencode/ai/providers/zai-coding-plan/responses"),
    ])
    const routes = [
      "chat-completions",
      "chat-completions",
      "chat-completions",
      "chat-completions",
      "messages",
      "responses",
    ]
    const settings = {
      apiKey: "fixture",
      baseURL: "https://gateway.example/custom",
      headers: { "x-test": "fixture" },
      body: { extension: true },
    }
    modules.forEach((module, index) => {
      const selected = module.model("glm-5.3", settings)
      expect(selected.provider).toBe(index < 2 ? "zai" : "zai-coding-plan")
      expect(selected.api.name).toBe(routes[index])
      expect(selected.api.baseURL).toBe(settings.baseURL)
      expect(selected.options?.http?.headers).toEqual(settings.headers)
      expect(selected.options?.http?.body).toEqual(settings.body)
    })
  })

  test("maps DeepInfra package settings onto its native executable model", async () => {
    const DeepInfra = await import("@opencode/ai/providers/deepinfra")
    const settings = {
      apiKey: "fixture",
      baseURL: "https://provider.example.test/v1/",
      headers: { "x-application": "opencode" },
      body: { service_tier: "priority" },
      reasoningEffort: "high" as const,
    }
    const deepinfra = DeepInfra.model("google/gemma-3-27b-it", settings)

    expect(deepinfra.api.name).toBe("chat-completions")
    expect(deepinfra.api.baseURL).toBe("https://provider.example.test/v1/openai")
    expect(deepinfra.options?.native).toEqual({ reasoningEffort: "high" })
    expect(deepinfra.options?.http?.headers).toEqual(settings.headers)
    expect(deepinfra.options?.http?.body).toEqual(settings.body)
  })

  test("maps Cloudflare package settings onto provider-owned models", async () => {
    const [gateway, workers] = await Promise.all([
      import("@opencode/ai/providers/cloudflare-ai-gateway"),
      import("@opencode/ai/providers/cloudflare-workers-ai"),
    ])
    const cases = [
      [gateway.model, gateway.cloudflareAIGateway],
      [workers.model, workers.cloudflareWorkersAI],
    ] as const
    for (const [entrypoint, provider] of cases) {
      const configured = provider({ accountId: "account", apiKey: "fixture" })
      const selected = entrypoint("provider-model", {
        accountId: "account",
        apiKey: "fixture",
        headers: { "x-application": "opencode" },
        body: { custom: true },
        reasoningEffort: "high",
      })
      expect(selected.provider).toBe(configured.id)
      expect(selected.api.baseURL).toBe(configured.model("provider-model").api.baseURL)
      expect(selected.options?.http?.headers).toMatchObject({ "x-application": "opencode" })
      expect(selected.options?.http?.body).toEqual({ custom: true })
      expect(selected.options?.native).toEqual({ reasoningEffort: "high" })
    }
  })

  test("maps OpenRouter and xAI package settings onto executable models", async () => {
    const OpenRouter = await import("@opencode/ai/providers/openrouter")
    const XAI = await import("@opencode/ai/providers/xai")
    const settings = {
      apiKey: "fixture",
      baseURL: "https://provider.example.test/v1",
      headers: { "x-application": "opencode" },
      body: { service_tier: "priority" },
    }
    const openrouter = OpenRouter.model("anthropic/claude-sonnet-4", {
      ...settings,
      usage: true,
    })
    const xai = XAI.model("grok-4", {
      ...settings,
      reasoningEffort: "high",
    })

    for (const selected of [openrouter, xai]) {
      expect(selected.api.baseURL).toBe(settings.baseURL)
      expect(selected.options?.http?.headers).toEqual(settings.headers)
      expect(selected.options?.http?.body).toEqual(settings.body)
    }
    expect(openrouter.options?.native).toEqual({ usage: true })
    expect(xai.options?.native).toMatchObject({ reasoningEffort: "high", store: false })
  })

  test("maps package settings onto the executable model", () => {
    const selected = model("gpt-5", {
      apiKey: "fixture",
      baseURL: "https://api.openai.test/v1",
      headers: { "x-application": "opencode" },
      body: { service_tier: "priority" },
      unrelatedInheritedSetting: true,
    })

    expect(selected.api.name).toBe("responses")
    expect(selected.options?.http?.headers).toEqual({ "x-application": "opencode" })
    expect(selected.options?.http?.body).toEqual({ service_tier: "priority" })
  })

  test("maps OpenAI-compatible Responses settings onto the executable model", async () => {
    const OpenAICompatibleResponses = await import("@opencode/ai/providers/openai-compatible/responses")
    const selected = OpenAICompatibleResponses.model("custom-model", {
      apiKey: "fixture",
      baseURL: "https://responses.example.test/v1",
      provider: "example",
      headers: { "x-application": "opencode" },
      body: { service_tier: "priority" },
      reasoningEffort: "low",
      store: true,
    })

    expect(String(selected.provider)).toBe("example")
    expect(selected.api.name).toBe("responses")
    expect(internal(selected.api)).toMatchObject({
      baseURL: "https://responses.example.test/v1",
      path: "/responses",
    })
    expect(selected.options?.http?.headers).toEqual({ "x-application": "opencode" })
    expect(selected.options?.http?.body).toEqual({ service_tier: "priority" })
    expect(selected.options?.native).toEqual({
      reasoningEffort: "low",
      store: true,
      include: ["reasoning.encrypted_content"],
    })
  })

  test("maps Anthropic-compatible settings onto the executable model", async () => {
    const AnthropicCompatible = await import("@opencode/ai/providers/anthropic-compatible")
    const selected = AnthropicCompatible.model("compatible-model", {
      apiKey: "fixture",
      baseURL: "https://messages.example.test/v1",
      provider: "example",
      headers: { "x-application": "opencode" },
      body: { metadata: { user_id: "user_1" } },
      effort: "low",
    })

    expect(String(selected.provider)).toBe("example")
    expect(selected.api.name).toBe("messages")
    expect(internal(selected.api).protocol.id).toBe("anthropic-messages")
    expect(selected.api.metadataKey).toBe("example")
    expect(internal(selected.api)).toMatchObject({
      baseURL: "https://messages.example.test/v1",
    })
    expect(
      Effect.runSync(
        Endpoint.render(internal(selected.api), {
          request: ai.request({ model: selected, prompt: "Hello" }),
          body: {},
        }),
      ).toString(),
    ).toBe("https://messages.example.test/v1/messages")
    expect(selected.options?.http?.headers).toEqual({ "x-application": "opencode" })
    expect(selected.options?.http?.body).toEqual({ metadata: { user_id: "user_1" } })
    expect(selected.options?.native).toEqual({ effort: "low" })
  })

  test("maps Anthropic provider options onto the executable model", async () => {
    const Anthropic = await import("@opencode/ai/providers/anthropic")
    const selected = Anthropic.model("claude-sonnet-4-6", {
      apiKey: "fixture",
      thinking: { type: "adaptive" },
    })

    expect(selected.api.name).toBe("messages")
    expect(selected.options?.native).toEqual({ thinking: { type: "adaptive" } })
  })

  test("requires an Anthropic-compatible base URL when the model is made", async () => {
    const AnthropicCompatible = await import("@opencode/ai/providers/anthropic-compatible")
    const selected = () =>
      // oxlint-disable-next-line no-restricted-globals -- This test intentionally bypasses static required-option checks.
      Reflect.apply(AnthropicCompatible.model, undefined, ["compatible-model", { apiKey: "fixture" }])
    expect(await failure(selected)).toEqual(
      configuration("anthropic-compatible", "Anthropic-compatible providers require a baseURL"),
    )
  })

  test("requires an OpenAI-compatible base URL when the model is made", async () => {
    const OpenAICompatible = await import("@opencode/ai/providers/openai-compatible")
    // oxlint-disable-next-line no-restricted-globals -- This test intentionally bypasses static required-option checks.
    const selected = () => Reflect.apply(OpenAICompatible.model, undefined, ["compatible-model", { apiKey: "fixture" }])
    expect(await failure(selected)).toEqual(
      configuration("openai-compatible", "OpenAI-compatible providers require a baseURL"),
    )
  })

  test("rejects conflicting Anthropic-compatible auth settings when the model is made", async () => {
    const Anthropic = await import("@opencode/ai/providers/anthropic")
    const AnthropicCompatible = await import("@opencode/ai/providers/anthropic-compatible")
    expect(
      await failure(() =>
        // oxlint-disable-next-line no-restricted-globals -- This test intentionally passes a statically invalid option combination.
        Reflect.apply(AnthropicCompatible.model, undefined, [
          "compatible-model",
          {
            apiKey: "fixture",
            authToken: "token",
            baseURL: "https://messages.example.test/v1",
          },
        ]),
      ),
    ).toEqual(configuration("anthropic-compatible", "Anthropic-compatible apiKey cannot be combined with authToken"))
    expect(
      await failure(() =>
        // oxlint-disable-next-line no-restricted-globals -- This test intentionally passes a statically invalid option combination.
        Reflect.apply(Anthropic.model, undefined, ["claude-sonnet-4-6", { apiKey: "fixture", authToken: "token" }]),
      ),
    ).toEqual(configuration("anthropic", "Anthropic apiKey cannot be combined with authToken"))
  })

  test("rejects an authToken that isn't a string when the model is made", async () => {
    const Anthropic = await import("@opencode/ai/providers/anthropic")
    expect(await failure(() => loose(Anthropic.model, "claude-sonnet-4-6", { authToken: 123 }))).toEqual(
      configuration("anthropic", "Anthropic authToken must be a string"),
    )
  })

  test("maps legacy OpenAI organization and project settings to headers", () => {
    const selected = model("gpt-5", {
      apiKey: "fixture",
      organization: "org_123",
      project: "proj_123",
    })

    expect(selected.options?.http?.headers).toMatchObject({
      "OpenAI-Organization": "org_123",
      "OpenAI-Project": "proj_123",
    })
  })

  test("selects Azure API entrypoints with the same model contract", async () => {
    const Azure = await import("@opencode/ai/providers/azure")
    const AzureChat = await import("@opencode/ai/providers/azure/chat")
    const AzureResponses = await import("@opencode/ai/providers/azure/responses")
    const settings = {
      apiKey: "fixture",
      resourceName: "opencode-test",
      headers: { "x-application": "opencode" },
      body: { service_tier: "priority" },
    }

    const responses = AzureResponses.model("deployment", settings)
    const chat = AzureChat.model("deployment", settings)

    expect(Azure.model("deployment", settings).api.name).toBe("responses")
    expect(responses.api.name).toBe("responses")
    expect(responses.api.baseURL).toBe("https://opencode-test.openai.azure.com/openai/v1")
    expect(responses.options?.http?.headers).toEqual({ "x-application": "opencode" })
    expect(responses.options?.http?.body).toEqual({ service_tier: "priority" })
    expect(chat.api.name).toBe("chat-completions")
  })

  test("constructs Azure deployment URLs and preserves custom gateway URLs", async () => {
    const Azure = await import("@opencode/ai/providers/azure")
    const deployment = Azure.model("custom-deployment", {
      apiKey: "fixture",
      resourceName: "opencode-test",
      apiVersion: "2025-01-01-preview",
      useDeploymentBasedUrls: true,
    })
    const gateway = Azure.model("gateway-model", {
      apiKey: "fixture",
      baseURL: "https://gateway.example/azure/",
    })

    expect(internal(deployment.api)).toMatchObject({
      baseURL: "https://opencode-test.openai.azure.com/openai/deployments/custom-deployment",
      query: { "api-version": "2025-01-01-preview" },
    })
    expect(
      Effect.runSync(
        Endpoint.render(internal(deployment.api), {
          request: ai.request({ model: deployment, prompt: "Hello" }),
          body: {},
        }),
      ).toString(),
    ).toBe(
      "https://opencode-test.openai.azure.com/openai/deployments/custom-deployment/responses?api-version=2025-01-01-preview",
    )
    expect(gateway.api.baseURL).toBe("https://gateway.example/azure")
    expect(internal(gateway.api).query).toBeUndefined()
  })

  test("maps Google package settings onto the Gemini model", async () => {
    const Google = await import("@opencode/ai/providers/google")
    const GoogleInteractions = await import("@opencode/ai/providers/google/interactions")
    const selected = Google.model("gemini-2.5-flash", {
      apiKey: "fixture",
      baseURL: "https://generativelanguage.test/v1beta",
      headers: { "x-application": "opencode" },
      body: { safetySettings: [] },
      thinkingConfig: { thinkingBudget: 1_024 },
    })

    expect(selected.api.name).toBe("generate-content")
    expect(selected.api.baseURL).toBe("https://generativelanguage.test/v1beta")
    expect(selected.options?.http?.headers).toEqual({ "x-application": "opencode" })
    expect(selected.options?.http?.body).toEqual({ safetySettings: [] })
    expect(selected.options?.native).toEqual({ thinkingConfig: { thinkingBudget: 1_024 } })
    const interactions = GoogleInteractions.model("gemini-3.8-flash", {
      apiKey: "fixture",
      baseURL: "https://generativelanguage.test/v1beta",
      thinkingLevel: "low",
      store: true,
    })
    expect(interactions.api.name).toBe("interactions")
    expect(interactions.api.baseURL).toBe("https://generativelanguage.test/v1beta")
    expect(interactions.options?.native).toEqual({ thinkingLevel: "low", store: true })
    expect(internal(Google.google().model("gemini-3.8-flash", { api: "interactions" }).api).protocol.id).toBe(
      "google-interactions",
    )
  })

  test("selects Vertex entrypoints with the same model contract", async () => {
    const GoogleVertex = await import("@opencode/ai/providers/google-vertex")
    const GoogleVertexChat = await import("@opencode/ai/providers/google-vertex/chat")
    const GoogleVertexResponses = await import("@opencode/ai/providers/google-vertex/responses")
    const GoogleVertexMessages = await import("@opencode/ai/providers/google-vertex/messages")
    const gemini = GoogleVertex.model("gemini-3.5-flash", {
      apiKey: "fixture",
      headers: { "x-application": "opencode" },
      body: { safetySettings: [] },
    })
    const messages = GoogleVertexMessages.model("claude-sonnet-4-6", {
      accessToken: "fixture",
      location: "global",
      project: "vertex-project",
    })
    const chat = GoogleVertexChat.model("deepseek-ai/deepseek-v3.2-maas", {
      accessToken: "fixture",
      location: "global",
      project: "vertex-project",
    })
    const responses = GoogleVertexResponses.model("xai/grok-4.20-reasoning", {
      accessToken: "fixture",
      location: "global",
      project: "vertex-project",
    })

    expect(gemini.api.name).toBe("generate-content")
    expect(internal(gemini.api).protocol.id).toBe("gemini")
    expect(gemini.api.baseURL).toBe("https://aiplatform.googleapis.com/v1/publishers/google")
    expect(gemini.options?.http?.headers).toEqual({ "x-application": "opencode" })
    expect(gemini.options?.http?.body).toEqual({ safetySettings: [] })
    expect(
      GoogleVertex.model("gemini-3.5-flash", {
        accessToken: "fixture",
        location: "eu",
        project: "vertex-project",
      }).api.baseURL,
    ).toBe("https://aiplatform.eu.rep.googleapis.com/v1beta1/projects/vertex-project/locations/eu/publishers/google")
    expect(messages.api.name).toBe("messages")
    expect(internal(messages.api).protocol.id).toBe("anthropic-messages")
    expect(messages.api.baseURL).toBe(
      "https://aiplatform.googleapis.com/v1/projects/vertex-project/locations/global/publishers/anthropic/models",
    )
    expect(chat.api.name).toBe("chat-completions")
    expect(internal(chat.api).protocol.id).toBe("openai-chat")
    expect(internal(chat.api)).toMatchObject({
      baseURL: "https://aiplatform.googleapis.com/v1/projects/vertex-project/locations/global/endpoints/openapi",
      path: "/chat/completions",
    })
    expect(responses.api.name).toBe("responses")
    expect(internal(responses.api).protocol.id).toBe("open-responses")
    expect(internal(responses.api)).toMatchObject({
      baseURL: "https://aiplatform.googleapis.com/v1/projects/vertex-project/locations/global/endpoints/openapi",
      path: "/responses",
    })
    expect(responses.options?.native).toEqual({
      store: false,
      include: ["reasoning.encrypted_content"],
    })
  })

  test("maps Vertex Interactions package settings onto the shared protocol", async () => {
    const GoogleVertexInteractions = await import("@opencode/ai/providers/google-vertex/interactions")
    const selected = GoogleVertexInteractions.model("gemini-3.8-flash", {
      accessToken: "fixture",
      project: "vertex-project",
      location: "global",
      headers: { "x-application": "opencode" },
      body: { generation_config: { temperature: 0.5 } },
      thinkingLevel: "low",
      store: false,
    })
    expect(selected.api.name).toBe("interactions")
    expect(internal(selected.api).protocol.id).toBe("google-interactions")
    expect(internal(selected.api)).toMatchObject({
      baseURL: "https://aiplatform.googleapis.com/v1beta1/projects/vertex-project/locations/global",
      path: "/interactions",
      query: { alt: "sse" },
    })
    expect(selected.options?.http?.headers).toEqual({ "x-application": "opencode" })
    expect(selected.options?.http?.body).toEqual({ generation_config: { temperature: 0.5 } })
    expect(selected.options?.native).toEqual({ thinkingLevel: "low", store: false })
  })

  test("rejects conflicting Vertex auth settings when the model is made", async () => {
    const GoogleVertex = await import("@opencode/ai/providers/google-vertex")
    const GoogleVertexChat = await import("@opencode/ai/providers/google-vertex/chat")
    const GoogleVertexMessages = await import("@opencode/ai/providers/google-vertex/messages")
    const GoogleVertexResponses = await import("@opencode/ai/providers/google-vertex/responses")
    const Providers = await import("@opencode/ai/providers")
    expect(
      await failure(() =>
        // oxlint-disable-next-line no-restricted-globals -- This test intentionally passes a statically invalid option combination.
        Reflect.apply(GoogleVertex.model, undefined, [
          "gemini-3.5-flash",
          { accessToken: "token", apiKey: "fixture", project: "vertex-project" },
        ]),
      ),
    ).toEqual(configuration("google-vertex", "Google Vertex apiKey cannot be combined with accessToken or auth"))
    expect(
      await failure(() =>
        // oxlint-disable-next-line no-restricted-globals -- This test intentionally passes an unsupported authentication option.
        Reflect.apply(GoogleVertexMessages.model, undefined, [
          "claude-sonnet-4-6",
          { apiKey: "fixture", project: "vertex-project" },
        ]),
      ),
    ).toEqual(configuration("google-vertex", "Google Vertex Messages does not support API keys"))
    expect(
      await failure(() =>
        // oxlint-disable-next-line no-restricted-globals -- This test intentionally passes an unsupported authentication option.
        Reflect.apply(Providers.googleVertex, undefined, [{ apiKey: "fixture", project: "vertex-project" }]).model(
          "claude-sonnet-4-6",
          { api: "messages" },
        ),
      ),
    ).toEqual(configuration("google-vertex", "Google Vertex Messages does not support API keys"))
    expect(
      await failure(() =>
        // oxlint-disable-next-line no-restricted-globals -- This test intentionally passes an unsupported authentication option.
        Reflect.apply(GoogleVertexChat.model, undefined, [
          "deepseek-ai/deepseek-v3.2-maas",
          { apiKey: "fixture", project: "vertex-project" },
        ]),
      ),
    ).toEqual(configuration("google-vertex", "Google Vertex Chat does not support API keys"))
    expect(
      await failure(() =>
        // oxlint-disable-next-line no-restricted-globals -- This test intentionally passes an unsupported authentication option.
        Reflect.apply(Providers.googleVertex, undefined, [{ apiKey: "fixture", project: "vertex-project" }]).model(
          "deepseek-ai/deepseek-v3.2-maas",
          { api: "chat-completions" },
        ),
      ),
    ).toEqual(configuration("google-vertex", "Google Vertex Chat does not support API keys"))
    expect(
      await failure(() =>
        // oxlint-disable-next-line no-restricted-globals -- This test intentionally passes an unsupported authentication option.
        Reflect.apply(GoogleVertexResponses.model, undefined, [
          "xai/grok-4.20-reasoning",
          { apiKey: "fixture", project: "vertex-project" },
        ]),
      ),
    ).toEqual(configuration("google-vertex", "Google Vertex Responses does not support API keys"))
    expect(
      await failure(() =>
        // oxlint-disable-next-line no-restricted-globals -- This test intentionally passes an unsupported authentication option.
        Reflect.apply(Providers.googleVertex, undefined, [{ apiKey: "fixture", project: "vertex-project" }]).model(
          "xai/grok-4.20-reasoning",
          { api: "responses" },
        ),
      ),
    ).toEqual(configuration("google-vertex", "Google Vertex Responses does not support API keys"))
  })
})

// Package settings arrive from JSON config, so these tests pass values the TypeScript settings types reject.
const loose = (entrypoint: unknown, modelID: string, settings: Record<string, unknown>): LanguageModel =>
  // oxlint-disable-next-line no-restricted-globals -- Config JSON reaches package entrypoints untyped.
  Reflect.apply(entrypoint as (...args: ReadonlyArray<unknown>) => LanguageModel, undefined, [modelID, settings])

const cloudEnv = {
  AWS_REGION: undefined,
  AWS_DEFAULT_REGION: undefined,
  AWS_BEARER_TOKEN_BEDROCK: undefined,
  GOOGLE_VERTEX_PROJECT: undefined,
  GOOGLE_CLOUD_PROJECT: undefined,
  GCP_PROJECT: undefined,
  GCLOUD_PROJECT: undefined,
  GOOGLE_VERTEX_LOCATION: undefined,
  GOOGLE_CLOUD_LOCATION: undefined,
  VERTEX_LOCATION: undefined,
  GOOGLE_VERTEX_API_KEY: undefined,
}

const baseURL = (make: () => LanguageModel, env: Record<string, string | undefined> = {}) =>
  inProcessEnv({ ...cloudEnv, ...env }, make).api.baseURL

const failureIn = (make: () => LanguageModel, env: Record<string, string | undefined> = {}) =>
  inProcessEnv({ ...cloudEnv, ...env }, () => failure(make))

const keys = { accessKeyId: "AKIDEXAMPLE", secretAccessKey: "secret" }

describe("provider package settings", () => {
  test("reads Bedrock regions from settings, then credentials, then the environment", async () => {
    const Bedrock = await import("@opencode/ai/providers/amazon-bedrock")
    const Mantle = await import("@opencode/ai/providers/amazon-bedrock/mantle/chat")
    const converse = (settings: Record<string, unknown>) =>
      loose(Bedrock.model, "anthropic.claude-sonnet-4-6", settings)
    const runtime = (region: string) => `https://bedrock-runtime.${region}.amazonaws.com`

    expect(
      await baseURL(() => converse({ region: "eu-west-1", credentials: { ...keys, region: "ap-south-1" } }), {
        AWS_REGION: "us-west-2",
      }),
    ).toBe(runtime("eu-west-1"))
    expect(
      await baseURL(() => converse({ credentials: { ...keys, region: "ap-south-1" } }), { AWS_REGION: "us-west-2" }),
    ).toBe(runtime("ap-south-1"))
    // Core passes AI SDK credentials without a region and relies on AWS_REGION.
    expect(await baseURL(() => converse({ credentials: keys }), { AWS_REGION: "us-west-2" })).toBe(runtime("us-west-2"))
    expect(
      await baseURL(() => loose(Mantle.model, "openai.gpt-oss-120b", { credentials: keys }), {
        AWS_REGION: "us-west-2",
      }),
    ).toBe("https://bedrock-mantle.us-west-2.api.aws/v1")
    expect(await baseURL(() => converse({}), { AWS_DEFAULT_REGION: "eu-north-1" })).toBe(runtime("eu-north-1"))
    expect(await baseURL(() => converse({}))).toBe(runtime("us-east-1"))
    // A null region or baseURL is treated as omitted.
    expect(await baseURL(() => converse({ region: null, baseURL: null }), { AWS_REGION: "us-west-2" })).toBe(
      runtime("us-west-2"),
    )
    expect(await baseURL(() => converse({ baseURL: "https://bedrock.example.test", region: "eu-west-1" }))).toBe(
      "https://bedrock.example.test",
    )
  })

  test("checks Bedrock auth modes against apiKey and AWS_BEARER_TOKEN_BEDROCK", async () => {
    const Bedrock = await import("@opencode/ai/providers/amazon-bedrock")
    const Mantle = await import("@opencode/ai/providers/amazon-bedrock/mantle")
    const converse = (settings: Record<string, unknown>) =>
      loose(Bedrock.model, "anthropic.claude-sonnet-4-6", settings)

    expect(await failureIn(() => converse({ auth: "sigv4", apiKey: "k" }))).toEqual(
      configuration("amazon-bedrock", "Amazon Bedrock SigV4 auth does not accept apiKey"),
    )
    expect(await failureIn(() => converse({ auth: "bearer", region: "us-east-1" }))).toEqual(
      configuration("amazon-bedrock", "Amazon Bedrock bearer auth requires apiKey"),
    )
    expect(await failureIn(() => loose(Mantle.model, "openai.gpt-5.4", { auth: "bearer" }))).toEqual(
      configuration("amazon-bedrock", "Amazon Bedrock Mantle bearer auth requires apiKey"),
    )
    expect(await baseURL(() => converse({ auth: "bearer" }), { AWS_BEARER_TOKEN_BEDROCK: "token" })).toBe(
      "https://bedrock-runtime.us-east-1.amazonaws.com",
    )
    // A null key from JSON config behaves like an omitted key in both modes.
    expect(await failureIn(() => converse({ auth: "bearer", apiKey: null }))).toEqual(
      configuration("amazon-bedrock", "Amazon Bedrock bearer auth requires apiKey"),
    )
    expect(await baseURL(() => converse({ auth: "sigv4", apiKey: null }))).toBe(
      "https://bedrock-runtime.us-east-1.amazonaws.com",
    )
    // Settings that are only loosely typed still build: dev never validated their types.
    expect(converse({ topP: "0.5", auth: false, profile: 1 }).options?.topP).toBe("0.5")
  })

  test("reads Vertex projects, locations and Express Mode keys with the previous precedence", async () => {
    const Vertex = await import("@opencode/ai/providers/google-vertex")
    const gemini = (settings: Record<string, unknown>) => loose(Vertex.model, "gemini-3.5-flash", settings)
    const publisher = (host: string, project: string, location: string) =>
      `https://${host}/v1beta1/projects/${project}/locations/${location}/publishers/google`
    const express = "https://aiplatform.googleapis.com/v1/publishers/google"

    expect(
      await baseURL(() => gemini({ accessToken: "t" }), {
        GOOGLE_VERTEX_PROJECT: "vertex-project",
        GOOGLE_CLOUD_PROJECT: "cloud-project",
        GOOGLE_CLOUD_LOCATION: "europe-west4",
        VERTEX_LOCATION: "us-east5",
      }),
    ).toBe(publisher("europe-west4-aiplatform.googleapis.com", "vertex-project", "europe-west4"))
    expect(
      await baseURL(() => gemini({ accessToken: "t" }), { GCLOUD_PROJECT: "gcloud-project", VERTEX_LOCATION: "us" }),
    ).toBe(publisher("aiplatform.us.rep.googleapis.com", "gcloud-project", "us"))
    expect(
      await baseURL(() => gemini({ accessToken: "t", project: "p", location: "eu" }), {
        GOOGLE_VERTEX_PROJECT: "vertex-project",
        GOOGLE_VERTEX_LOCATION: "us-central1",
      }),
    ).toBe(publisher("aiplatform.eu.rep.googleapis.com", "p", "eu"))
    // GOOGLE_VERTEX_API_KEY applies only when no credentials, project or location are configured.
    expect(await baseURL(() => gemini({}), { GOOGLE_VERTEX_API_KEY: "key" })).toBe(express)
    expect(await baseURL(() => gemini({ project: "p" }), { GOOGLE_VERTEX_API_KEY: "key" })).toBe(
      publisher("aiplatform.googleapis.com", "p", "global"),
    )
    expect(
      await baseURL(() => gemini({ accessToken: "t" }), {
        GOOGLE_VERTEX_API_KEY: "key",
        GOOGLE_VERTEX_PROJECT: "env-project",
      }),
    ).toBe(publisher("aiplatform.googleapis.com", "env-project", "global"))
    // An empty key is still a key for auth, but keeps the project URL.
    expect(await baseURL(() => gemini({ apiKey: "", project: "p" }))).toBe(
      publisher("aiplatform.googleapis.com", "p", "global"),
    )
    expect(await baseURL(() => gemini({ accessToken: "t", project: "p", baseURL: null }))).toBe(
      publisher("aiplatform.googleapis.com", "p", "global"),
    )
    expect(await failureIn(() => gemini({ accessToken: "t" }))).toEqual(
      configuration("google-vertex", "Google Vertex requires a project when baseURL is not configured"),
    )
    expect(await baseURL(() => gemini({ accessToken: "t", baseURL: "https://vertex.example.test/v1" }))).toBe(
      "https://vertex.example.test/v1",
    )
  })

  test("keeps the previous connection keys", async () => {
    const Groq = await import("@opencode/ai/providers/groq")
    const OpenAI = await import("@opencode/ai/providers/openai")
    const Alibaba = await import("@opencode/ai/providers/alibaba")
    const Bedrock = await import("@opencode/ai/providers/amazon-bedrock")

    // Only apiKey, baseURL, headers and body are connection settings; a "query" key is a provider option.
    const groq = loose(Groq.model, "llama-3.3-70b", { apiKey: "k", query: { q: "1" } })
    expect(internal(groq.api).query).toBeUndefined()
    expect(groq.options?.native).toEqual({ query: { q: "1" } })
    expect(internal(OpenAI.model("gpt-5.4", { apiKey: "k", queryParams: { a: "b" } }).api).query).toEqual({ a: "b" })
    expect(
      internal(OpenAI.openai({ queryParams: { a: "b" } }).model("gpt-5.4", { api: "chat-completions" }).api).query,
    ).toEqual({
      a: "b",
    })
    // Null overlays and base URLs are treated as omitted.
    expect(loose(Bedrock.model, "m", { region: "us-east-1", headers: null, body: null }).options?.http).toBeUndefined()
    expect(await baseURL(() => loose(Alibaba.model, "qwen3-max", { region: "us-east-1", baseURL: null }))).toBe(
      "https://dashscope-us.aliyuncs.com/compatible-mode/v1",
    )
  })
})
