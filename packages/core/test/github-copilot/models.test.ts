import { expect, test } from "bun:test"
import { CopilotModels } from "@opencode/core/github-copilot/models"
import { Effect } from "effect"
import { FetchHttpClient, HttpClient } from "effect/http"
import { Model } from "@opencode/core/model"
import { Provider } from "@opencode/core/provider"

const run = <A, E>(effect: (http: HttpClient.HttpClient) => Effect.Effect<A, E>) =>
  Effect.runPromise(HttpClient.HttpClient.pipe(Effect.flatMap(effect), Effect.provide(FetchHttpClient.layer)))

test.each([404, 405])("offers standard Auto tiers when metadata discovery is unsupported (%s)", async (status) => {
  const server = Bun.serve({ port: 0, fetch: () => new Response(null, { status }) })
  try {
    expect(await run((http) => CopilotModels.loadTiers(http, server.url.origin, {}))).toEqual([
      "efficiency",
      "balance",
      "intelligence",
    ])
  } finally {
    await server.stop(true)
  }
})

test("keeps the readable enabled Auto tiers when metadata has entries it can't read", async () => {
  const server = Bun.serve({
    port: 0,
    fetch: () =>
      Response.json({
        auto: {
          tiers: [
            { id: "efficiency", type: "auto", status: { enabled: true } },
            { id: "balance", type: "auto", status: "enabled" },
            { id: "intelligence", type: "auto", status: { enabled: true } },
            { id: "manual", type: "manual", status: { enabled: true } },
          ],
        },
      }),
  })
  try {
    expect(await run((http) => CopilotModels.loadTiers(http, server.url.origin, {}))).toEqual([
      "efficiency",
      "intelligence",
    ])
  } finally {
    await server.stop(true)
  }
})

test("defensively syncs advertised Copilot models", async () => {
  const server = Bun.serve({
    port: 0,
    fetch: () =>
      Response.json({
        data: [
          {
            model_picker_enabled: true,
            id: "gpt-5",
            name: "GPT-5 remote",
            version: "gpt-5-2026-06-01",
            supported_endpoints: ["/responses"],
            billing: {
              token_prices: {
                batch_size: 0,
                default: { input_price: 10, output_price: 20, cache_price: 5 },
              },
            },
            capabilities: {
              family: "gpt",
              limits: {
                max_context_window_tokens: 200000,
                max_output_tokens: 16384,
                max_prompt_tokens: 180000,
                vision: {
                  max_prompt_image_size: 10000000,
                  max_prompt_images: 10,
                  supported_media_types: ["image/png", "application/pdf"],
                },
              },
              supports: { tool_calls: true, vision: true, reasoning_effort: ["low", "high"] },
            },
          },
          {
            model_picker_enabled: true,
            id: "claude-sonnet",
            name: "Claude Sonnet",
            version: "claude-sonnet-2026-06-01",
            supported_endpoints: ["/v1/messages"],
            capabilities: {
              family: "claude",
              limits: { max_output_tokens: 16384, max_prompt_tokens: 180000 },
              supports: { tool_calls: true },
            },
          },
          {
            model_picker_enabled: true,
            id: "vision-only",
            name: "Vision only",
            version: "vision-only-2026-06-01",
            capabilities: {
              family: "vision",
              limits: {
                max_output_tokens: 16384,
                max_prompt_tokens: 180000,
                vision: {
                  max_prompt_image_size: 10000000,
                  max_prompt_images: 10,
                  supported_media_types: ["image/png"],
                },
              },
              supports: { tool_calls: true, vision: true },
            },
          },
          {
            model_picker_enabled: false,
            id: "utility",
            name: "Utility",
            version: "utility-2026-06-01",
            capabilities: {
              family: "utility",
              limits: { max_output_tokens: 1000, max_prompt_tokens: 8000 },
              supports: { tool_calls: false },
            },
          },
          { model_picker_enabled: true, id: "incomplete" },
        ],
      }),
  })

  try {
    const existing = Model.Info.make({
      ...Model.Info.default(Provider.ID.githubCopilot, Model.ID.make("gpt-5")),
      modelID: Model.ID.make("gpt-5"),
      name: "GPT-5 local",
      compatibility: { supportsEffortUpdates: true },
    })
    const stale = Model.Info.make({
      ...Model.Info.default(Provider.ID.githubCopilot, Model.ID.make("stale")),
      modelID: Model.ID.make("stale"),
    })
    const models = await run((http) => CopilotModels.get(http, server.url.origin, {}, [existing, stale]))
    const model = models.get(Model.ID.make("gpt-5"))

    expect(model?.name).toBe("GPT-5 local")
    // Copilot's list has no field for mid-conversation effort changes, so the models.dev model's flag is kept.
    expect(model?.compatibility).toEqual({ supportsEffortUpdates: true })
    expect(model?.package).toBe("@opencode/ai/providers/openai-compatible-responses")
    expect(model?.settings).toEqual({ baseURL: server.url.origin })
    expect(model?.cost[0]).toMatchObject({ input: 0, output: 0, cache: { read: 0, write: 0 } })
    expect(model?.variants.map((variant) => variant.id)).toEqual([
      Model.VariantID.make("low"),
      Model.VariantID.make("high"),
    ])
    expect(model?.capabilities.input).toEqual(["text", "image", "pdf"])
    expect(models.get(Model.ID.make("claude-sonnet"))?.package).toBe("@opencode/ai/providers/anthropic")
    expect(models.get(Model.ID.make("claude-sonnet"))?.settings).toEqual({ baseURL: `${server.url.origin}/v1` })
    expect(models.get(Model.ID.make("vision-only"))?.capabilities.input).toEqual(["text", "image"])
    expect(models.get(Model.ID.make("utility"))?.enabled).toBe(false)
    expect(models.has(Model.ID.make("stale"))).toBe(false)
    expect(models.has(Model.ID.make("incomplete"))).toBe(false)
  } finally {
    await server.stop(true)
  }
})

test("offers PDF input only on the Copilot APIs that accept PDF parts", async () => {
  const item = (id: string, endpoint: string) => ({
    model_picker_enabled: true,
    id,
    name: id,
    version: `${id}-2026-08-01`,
    supported_endpoints: [endpoint],
    capabilities: {
      family: id,
      limits: {
        max_output_tokens: 1000,
        max_prompt_tokens: 8000,
        vision: {
          max_prompt_image_size: 10000000,
          max_prompt_images: 10,
          supported_media_types: ["image/png", "application/pdf"],
        },
      },
      supports: { tool_calls: true, vision: true },
    },
  })
  const server = Bun.serve({
    port: 0,
    fetch: () =>
      Response.json({
        data: [item("gemini", "/chat/completions"), item("claude", "/v1/messages"), item("gpt", "/responses")],
      }),
  })

  try {
    const models = await run((http) => CopilotModels.get(http, server.url.origin, {}, []))
    expect(models.get(Model.ID.make("gemini"))?.capabilities.input).toEqual(["text", "image"])
    expect(models.get(Model.ID.make("claude"))?.capabilities.input).toEqual(["text", "image", "pdf"])
    expect(models.get(Model.ID.make("gpt"))?.capabilities.input).toEqual(["text", "image", "pdf"])
  } finally {
    await server.stop(true)
  }
})

test("prices cache reads from either token price spelling", async () => {
  // API version 2026-08-01 renamed cache_price to cache_read_price; older payloads still use cache_price.
  const item = (id: string, prices: Record<string, number>) => ({
    model_picker_enabled: true,
    id,
    name: id,
    version: `${id}-2026-08-01`,
    supported_endpoints: ["/chat/completions"],
    billing: { token_prices: { batch_size: 1_000_000, default: { input_price: 250, output_price: 1500, ...prices } } },
    capabilities: {
      family: "gpt",
      limits: { max_output_tokens: 1000, max_prompt_tokens: 8000 },
      supports: { tool_calls: true },
    },
  })
  const server = Bun.serve({
    port: 0,
    fetch: () =>
      Response.json({
        data: [
          item("renamed", { cache_read_price: 25, cache_write_price: 0 }),
          item("legacy", { cache_price: 25 }),
          item("unpriced", {}),
        ],
      }),
  })

  try {
    const models = await run((http) => CopilotModels.get(http, server.url.origin, {}, []))
    expect(models.get(Model.ID.make("renamed"))?.cost[0]).toMatchObject({
      input: 2.5,
      output: 15,
      cache: { read: 0.25 },
    })
    expect(models.get(Model.ID.make("legacy"))?.cost[0]).toMatchObject({
      input: 2.5,
      output: 15,
      cache: { read: 0.25 },
    })
    expect(models.get(Model.ID.make("unpriced"))?.cost[0]).toMatchObject({ cache: { read: 0 } })
  } finally {
    await server.stop(true)
  }
})

test("sends a thinking budget only from Copilot Messages variants", async () => {
  const item = (id: string, endpoint: string) => ({
    model_picker_enabled: true,
    id,
    name: id,
    version: `${id}-2026-08-01`,
    supported_endpoints: [endpoint],
    capabilities: {
      family: id,
      limits: { max_output_tokens: 1000, max_prompt_tokens: 8000 },
      supports: { tool_calls: true, max_thinking_budget: 10000 },
    },
  })
  const server = Bun.serve({
    port: 0,
    fetch: () => Response.json({ data: [item("messages", "/v1/messages"), item("chat", "/chat/completions")] }),
  })
  try {
    const models = await run((http) => CopilotModels.get(http, server.url.origin, {}, []))

    expect(models.get(Model.ID.make("messages"))?.variants).toEqual([
      { id: Model.VariantID.make("max"), settings: { thinking: { type: "enabled", budgetTokens: 9999 } } },
      { id: Model.VariantID.make("high"), settings: { thinking: { type: "enabled", budgetTokens: 5000 } } },
    ])
    expect(models.get(Model.ID.make("chat"))?.variants).toEqual([
      { id: Model.VariantID.make("max"), settings: {} },
      { id: Model.VariantID.make("high"), settings: {} },
    ])
  } finally {
    await server.stop(true)
  }
})

test("loads Copilot image models with /v1 routing and skips chat-only requirements", async () => {
  const server = Bun.serve({
    port: 0,
    fetch: () =>
      Response.json({
        data: [
          {
            model_picker_enabled: false,
            auto: true,
            id: "gpt-image-2.5-flare",
            name: "GPT Image 2.5 Flare",
            version: "gpt-image-2.5-flare",
            supported_endpoints: ["/v1/images/generations", "/v1/images/edits"],
            billing: {
              auto_discount: 0.1,
              token_prices: {
                batch_size: 1_000_000,
                default: { input_price: 500, output_price: 0, cache_read_price: 0 },
              },
            },
            capabilities: {
              type: "image",
              family: "gpt-image-2.5-flare",
              limits: { max_prompt_tokens: 32_000 },
              supports: {},
            },
          },
          {
            model_picker_enabled: false,
            id: "gen-only-image",
            name: "Gen Only",
            version: "gen-only-image",
            supported_endpoints: ["/v1/images/generations"],
            capabilities: {
              type: "image",
              family: "gen-only-image",
              supports: {},
            },
          },
          {
            model_picker_enabled: false,
            id: "disabled-image",
            name: "Disabled",
            version: "disabled-image",
            policy: { state: "disabled" },
            supported_endpoints: ["/v1/images/generations"],
            capabilities: { type: "image", family: "disabled", supports: {} },
          },
          {
            model_picker_enabled: false,
            id: "edit-only-image",
            name: "Edit Only",
            version: "edit-only-image",
            supported_endpoints: ["/v1/images/edits"],
            capabilities: { type: "image", family: "edit-only", supports: {} },
          },
          {
            model_picker_enabled: false,
            id: "no-endpoint-image",
            name: "No Endpoint",
            version: "no-endpoint-image",
            supported_endpoints: ["/chat/completions"],
            capabilities: {
              type: "image",
              family: "no-endpoint",
              limits: { max_output_tokens: 1000, max_prompt_tokens: 8000 },
              supports: { tool_calls: false },
            },
          },
          {
            model_picker_enabled: false,
            id: "gpt-6-luna-decisions",
            name: "GPT-6 Luna Decisions",
            version: "gpt-6-luna-decisions",
            supported_endpoints: ["/v1/decisions"],
            capabilities: { type: "decisions", family: "gpt-6-luna", supports: {} },
          },
        ],
      }),
  })

  try {
    const existing = Model.Info.make({
      ...Model.Info.default(Provider.ID.githubCopilot, Model.ID.make("gpt-image-2.5-flare")),
      type: "image",
      family: Model.Family.make("gpt-image"),
      time: { released: Date.parse("2026-09-08") },
      headers: { "X-Custom": "1" },
    })
    const snapshot = await run((http) => CopilotModels.load(http, server.url.origin, {}))
    expect(CopilotModels.autoModel(server.url.origin, snapshot)).toBeUndefined()

    const models = CopilotModels.derive(server.url.origin, snapshot, [existing])
    const flare = models.get(Model.ID.make("gpt-image-2.5-flare"))
    expect(flare?.type).toBe("image")
    expect(flare?.enabled).toBe(true)
    expect(flare?.family).toBe(Model.Family.make("gpt-image"))
    expect(flare?.time.released).toBe(Date.parse("2026-09-08"))
    expect(flare?.package).toBe("@opencode/ai/providers/openai-compatible/images")
    expect(flare?.settings).toEqual({ baseURL: `${server.url.origin}/v1` })
    expect(flare?.headers).toEqual({ "X-Custom": "1" })
    expect(flare?.capabilities).toEqual({ tools: false, input: ["text", "image"], output: ["image"] })
    expect(flare?.variants).toEqual([])
    expect(flare?.limit).toEqual({ context: 32_000, input: 32_000, output: 0 })
    expect(flare?.cost[0]).toMatchObject({ input: 5, output: 0, cache: { read: 0, write: 0 } })

    const genOnly = models.get(Model.ID.make("gen-only-image"))
    expect(genOnly?.type).toBe("image")
    expect(genOnly?.enabled).toBe(true)
    expect(genOnly?.capabilities).toEqual({ tools: false, input: ["text"], output: ["image"] })
    expect(genOnly?.limit).toEqual({ context: 0, output: 0 })

    expect(models.has(Model.ID.make("disabled-image"))).toBe(false)
    expect(models.has(Model.ID.make("edit-only-image"))).toBe(false)
    expect(models.has(Model.ID.make("no-endpoint-image"))).toBe(false)
    expect(models.get(Model.ID.make("gpt-6-luna-decisions"))?.type).toBe("decision")
  } finally {
    await server.stop(true)
  }
})
