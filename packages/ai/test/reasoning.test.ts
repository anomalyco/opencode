import { describe, expect, test } from "bun:test"
import { Effect } from "effect"
import { ai, Message, type Capabilities, type ReasoningEffort } from "../src/effect.js"
import { lowerReasoning } from "../src/reasoning.js"
import { amazonBedrock, anthropic, google, minimax, openai, openrouter } from "../src/providers.js"
import { compileRequest } from "../src/route/client.js"
import { it } from "./lib/effect.js"

const noKey = { apiKey: false as const }

describe("portable reasoning", () => {
  test("clamps up first, then down, from capabilities.reasoning", () => {
    const alwaysOn: Capabilities["reasoning"] = { supported: true, effort: ["low", "high", "max"] }
    expect(lowerReasoning("none", alwaysOn, "openai-chat", "")).toEqual({ reasoningEffort: "low" })
    expect(lowerReasoning("minimal", alwaysOn, "openai-chat", "")).toEqual({ reasoningEffort: "low" })
    expect(lowerReasoning("medium", alwaysOn, "openai-chat", "")).toEqual({ reasoningEffort: "high" })
    expect(lowerReasoning("xhigh", alwaysOn, "openai-chat", "")).toEqual({ reasoningEffort: "max" })

    const capped: Capabilities["reasoning"] = { supported: true, effort: ["low", "medium", "high"] }
    expect(lowerReasoning("max", capped, "openai-chat", "")).toEqual({ reasoningEffort: "high" })

    const toggleable: Capabilities["reasoning"] = { supported: true, toggle: true, effort: ["low", "high", "max"] }
    expect(lowerReasoning("none", toggleable, "anthropic-messages", "")).toEqual({ thinking: { type: "disabled" } })
    expect(lowerReasoning("medium", toggleable, "anthropic-messages", "")).toEqual({
      thinking: { type: "adaptive", display: "summarized" },
      effort: "high",
    })
    // Pre-4.6 Claude models such as claude-opus-4-5 do not support adaptive thinking.
    expect(lowerReasoning("medium", toggleable, "anthropic-messages", "claude-opus-4-5")).toEqual({ effort: "high" })
    expect(
      lowerReasoning("medium", toggleable, "bedrock-converse", "us.anthropic.claude-opus-4-5-20251101-v1:0"),
    ).toEqual({ effort: "high" })

    // Non-standard catalog effort values like "default" are ignored on the portable ladder.
    const withDefault: Capabilities["reasoning"] = {
      supported: true,
      effort: ["none", "default", "low", "medium", "high"],
    }
    expect(lowerReasoning("minimal", withDefault, "groq-chat", "")).toEqual({ reasoningEffort: "low" })
    expect(lowerReasoning("max", withDefault, "groq-chat", "")).toEqual({ reasoningEffort: "high" })

    // Non-reasoning model is a no-op; unset capabilities and unknown effort strings pass through unclamped.
    expect(lowerReasoning("high", { supported: false }, "openai-chat", "")).toBeUndefined()
    expect(lowerReasoning("future-effort", { supported: false }, "openai-chat", "")).toBeUndefined()
    expect(lowerReasoning("future-effort", capped, "openai-chat", "")).toEqual({ reasoningEffort: "future-effort" })
    expect(
      lowerReasoning("future-effort", { supported: true, budget: { min: 1024, max: 12000 } }, "anthropic-messages", ""),
    ).toEqual({ thinking: { type: "adaptive", display: "summarized" }, effort: "future-effort" })
    expect(lowerReasoning("future-effort", { supported: true, toggle: true }, "openai-chat", "")).toEqual({
      reasoningEffort: "future-effort",
    })
    expect(lowerReasoning("xhigh", undefined, "openai-chat", "")).toEqual({ reasoningEffort: "xhigh" })
    // Meta /v1/messages rejects `thinking: { type: "disabled" }`.
    expect(lowerReasoning("none", undefined, "meta-messages", "")).toBeUndefined()
  })

  test("lowers toggle-only models per protocol", () => {
    const cap: Capabilities["reasoning"] = { supported: true, toggle: true }
    const cases: ReadonlyArray<readonly [string, unknown, unknown, string?]> = [
      [
        "anthropic-messages",
        { thinking: { type: "disabled" } },
        { thinking: { type: "adaptive", display: "summarized" } },
      ],
      [
        "bedrock-converse",
        { thinking: { type: "disabled" } },
        { thinking: { type: "adaptive", display: "summarized" } },
        "us.anthropic.claude-sonnet-4-6",
      ],
      [
        "bedrock-converse",
        { reasoningConfig: { type: "disabled" } },
        { reasoningConfig: { type: "enabled" } },
        "amazon.nova-2-lite-v1:0",
      ],
      ["bedrock-converse", { effort: "none" }, { effort: "high" }, "deepseek.v3.2"],
      ["meta-messages", undefined, { thinking: { type: "adaptive" } }],
      ["alibaba-messages", { thinking: { type: "disabled" } }, { thinking: { type: "enabled" } }],
      ["zai-messages", { thinking: { type: "disabled" } }, { thinking: { type: "enabled" } }],
      ["alibaba-chat", { enableThinking: false }, { enableThinking: true }],
      ["alibaba-responses", { enableThinking: false }, { enableThinking: true }],
      ["zai-chat", { thinking: { type: "disabled" } }, { thinking: { type: "enabled" } }],
      ["moonshot-chat", { thinking: { type: "disabled" } }, { thinking: { type: "enabled" } }],
      ["minimax-chat", { thinking: { type: "disabled" } }, { thinking: { type: "adaptive" } }],
      ["cohere-chat", { thinking: { type: "disabled" } }, { thinking: { type: "enabled" } }],
      ["openrouter-chat", { reasoning: { enabled: false } }, { reasoning: { enabled: true } }],
      ["venice-chat", { reasoning: { enabled: false } }, { reasoning: { enabled: true } }],
      ["vercel-ai-gateway-chat", { thinking: { type: "disabled" } }, { thinking: { type: "adaptive" } }],
      ["vercel-ai-gateway-messages", { thinking: { type: "disabled" } }, { thinking: { type: "adaptive" } }],
      [
        "gemini",
        { thinkingConfig: { thinkingBudget: 0, includeThoughts: false } },
        { thinkingConfig: { thinkingBudget: -1 } },
      ],
      ["google-interactions", { thinkingLevel: "minimal" }, { thinkingLevel: "high", thinkingSummaries: "auto" }],
      ["openai-chat", { reasoningEffort: "none" }, undefined],
    ]
    for (const [protocol, off, on, modelID = ""] of cases) {
      expect(lowerReasoning("none", cap, protocol, modelID), `${protocol} ${modelID} none`).toEqual(off)
      expect(lowerReasoning("medium", cap, protocol, modelID), `${protocol} ${modelID} medium`).toEqual(on)
    }
  })

  test("enables summaries and encrypted content for Responses and Google Interactions effort", () => {
    for (const protocol of [
      "openai-responses",
      "open-responses",
      "openrouter-responses",
      "xai-responses",
      "meta-responses",
      "vercel-ai-gateway-responses",
    ]) {
      expect(lowerReasoning("none", undefined, protocol, ""), `${protocol} none`).toEqual({ reasoningEffort: "none" })
      expect(lowerReasoning("high", undefined, protocol, ""), `${protocol} high`).toEqual({
        reasoningEffort: "high",
        reasoningSummary: "auto",
        include: ["reasoning.encrypted_content"],
      })
    }
    expect(lowerReasoning("high", undefined, "alibaba-responses", "")).toEqual({ reasoningEffort: "high" })
    expect(lowerReasoning("none", undefined, "google-interactions", "")).toEqual({ thinkingLevel: "minimal" })
    expect(lowerReasoning("low", undefined, "google-interactions", "")).toEqual({
      thinkingLevel: "low",
      thinkingSummaries: "auto",
    })
  })

  test("lowers budget-only models with defaults clamped to [min, max]", () => {
    const cap: Capabilities["reasoning"] = { supported: true, toggle: true, budget: { min: 1024, max: 12000 } }
    const expected: ReadonlyArray<readonly [ReasoningEffort, unknown]> = [
      ["none", { thinking: { type: "disabled" } }],
      ["minimal", { thinking: { type: "enabled", budgetTokens: 1024 } }],
      ["low", { thinking: { type: "enabled", budgetTokens: 2048 } }],
      ["medium", { thinking: { type: "enabled", budgetTokens: 8192 } }],
      ["high", { thinking: { type: "enabled", budgetTokens: 12000 } }],
      ["xhigh", { thinking: { type: "enabled", budgetTokens: 12000 } }],
      ["max", { thinking: { type: "enabled", budgetTokens: 12000 } }],
    ]
    for (const [level, native] of expected) {
      expect(lowerReasoning(level, cap, "anthropic-messages", ""), level).toEqual(native)
    }
    expect(lowerReasoning("high", cap, "bedrock-converse", "deepseek.v3.2")).toBeUndefined()
    expect(lowerReasoning("high", cap, "bedrock-converse", "amazon.nova-2-lite-v1:0")).toBeUndefined()

    const alwaysOn: Capabilities["reasoning"] = { supported: true, budget: { min: 128, max: 32768 } }
    expect(lowerReasoning("none", alwaysOn, "gemini", "")).toEqual({ thinkingConfig: { thinkingBudget: 128 } })
    expect(lowerReasoning("max", alwaysOn, "gemini", "")).toEqual({ thinkingConfig: { thinkingBudget: 16384 } })
    expect(lowerReasoning("none", { supported: true, budget: { min: 0 } }, "gemini", "")).toEqual({
      thinkingConfig: { thinkingBudget: 0, includeThoughts: false },
    })
    expect(lowerReasoning("low", { supported: true, budget: {} }, "alibaba-chat", "")).toEqual({
      enableThinking: true,
      thinkingBudget: 2048,
    })
    expect(lowerReasoning("low", { supported: true, budget: { min: 1 } }, "cohere-chat", "")).toEqual({
      thinking: { type: "enabled", tokenBudget: 2048 },
    })
    expect(lowerReasoning("low", { supported: true, budget: {} }, "openrouter-chat", "")).toEqual({
      reasoning: { max_tokens: 2048 },
    })
  })

  it.effect("omitted and non-reasoning models are no-ops; budgets fit under maxTokens", () =>
    Effect.gen(function* () {
      const gpt = openai(noKey).model("gpt-4o-mini")
      const base = yield* compileRequest(ai.request({ model: gpt, prompt: "hi" }))
      const withHigh = yield* compileRequest(ai.request({ model: gpt, prompt: "hi", reasoning: "high" }))
      expect(withHigh.body).toEqual(base.body)

      const claude = anthropic(noKey).model("claude-opus-4-7")
      const omitted = yield* compileRequest(ai.request({ model: claude, prompt: "hi" }))
      expect((omitted.body as Record<string, unknown>).output_config).toBeUndefined()

      const mm = yield* compileRequest(
        ai.request({ model: minimax(noKey).model("MiniMax-M4"), prompt: "hi", reasoning: "none" }),
      )
      expect((mm.body as Record<string, unknown>).output_config).toMatchObject({ effort: "low" })

      const haiku = yield* compileRequest(
        ai.request({
          model: anthropic(noKey).model("claude-haiku-4-5"),
          prompt: "hi",
          reasoning: "high",
          maxTokens: 4096,
        }),
      )
      expect((haiku.body as Record<string, unknown>).thinking).toMatchObject({ type: "enabled", budget_tokens: 2048 })

      const gem = yield* compileRequest(
        ai.request({ model: google(noKey).model("gemini-2.5-flash"), prompt: "hi", reasoning: "none" }),
      )
      expect((gem.body as { generationConfig: { thinkingConfig: unknown } }).generationConfig.thinkingConfig).toEqual({
        thinkingBudget: 0,
        includeThoughts: false,
      })
    }),
  )

  it.effect("merges model.options.native < reasoning < request.native and composes sibling fields", () =>
    Effect.gen(function* () {
      const withDefault = openai({
        ...noKey,
        reasoningEffort: "low",
        include: ["web_search_call.results"],
      }).model("custom-model")
      const overDefault = yield* compileRequest(ai.request({ model: withDefault, prompt: "hi", reasoning: "high" }))
      expect(overDefault.body).toMatchObject({
        reasoning: { effort: "high", summary: "auto" },
        include: ["web_search_call.results", "reasoning.encrypted_content"],
      })
      const overReasoning = yield* compileRequest(
        ai.request({
          model: withDefault,
          prompt: "hi",
          reasoning: "high",
          native: { reasoningEffort: "medium", reasoningSummary: "concise", include: ["web_search_call.results"] },
        }),
      )
      expect(overReasoning.body).toMatchObject({
        reasoning: { effort: "medium", summary: "concise" },
        include: ["web_search_call.results"],
      })

      const composed = yield* compileRequest(
        ai.request({
          model: anthropic(noKey).model("claude-opus-4-7"),
          prompt: "hi",
          reasoning: "high",
          native: { thinking: { type: "adaptive", display: "omitted" } },
        }),
      )
      expect(composed.body).toMatchObject({
        output_config: { effort: "high" },
        thinking: { type: "adaptive", display: "omitted" },
      })

      const interactions = yield* compileRequest(
        ai.request({
          model: google(noKey).model("gemini-3.8-flash", { api: "interactions" }),
          prompt: "hi",
          reasoning: "high",
          native: { thinkingSummaries: "none" },
        }),
      )
      expect(interactions.body).toMatchObject({
        generation_config: { thinking_level: "high", thinking_summaries: "none" },
      })

      const orComposed = yield* compileRequest(
        ai.request({
          model: openrouter(noKey).model("custom/model"),
          prompt: "hi",
          reasoning: "high",
          native: { reasoning: { exclude: true } },
        }),
      )
      expect((orComposed.body as Record<string, unknown>).reasoning).toEqual({ effort: "high", exclude: true })
    }),
  )

  it.effect("feeds resolved reasoning into resolveEffortUpdates before fromRequest", () =>
    Effect.gen(function* () {
      const compiled = yield* compileRequest(
        ai.request({
          model: anthropic(noKey).model("claude-fable-5-1"),
          messages: [
            Message.user("Before."),
            Message.effort({ effort: "low", previous: "high" }),
            Message.user("After."),
          ],
          reasoning: "none",
          cache: "none",
        }),
      )
      expect((compiled.body as Record<string, unknown>).output_config).toMatchObject({ effort: "high" })
      expect((compiled.body as { messages: ReadonlyArray<unknown> }).messages[1]).toEqual({
        role: "system",
        content: [],
        output_config: { effort: "low" },
      })
    }),
  )

  it.effect("lowers Bedrock Converse reasoning toggles to each model family's field", () =>
    Effect.gen(function* () {
      const bedrock = amazonBedrock({ baseURL: "https://bedrock-runtime.test", apiKey: "test-bearer" })
      const fields = (model: ReturnType<typeof bedrock.model>, reasoning: ReasoningEffort) =>
        compileRequest(ai.request({ model, prompt: "hi", reasoning, cache: "none" })).pipe(
          Effect.map((prepared) => prepared.body.additionalModelRequestFields),
        )

      const claude = bedrock.model("us.anthropic.claude-sonnet-4-6")
      expect(yield* fields(claude, "none")).toEqual({ thinking: { type: "disabled" } })
      expect(yield* fields(claude, "high")).toEqual({
        thinking: { type: "adaptive", display: "summarized" },
        output_config: { effort: "high" },
      })

      const nova = bedrock.model("us.amazon.nova-2-lite-v1:0")
      expect(yield* fields(nova, "none")).toEqual({ reasoningConfig: { type: "disabled" } })
      expect(yield* fields(nova, "high")).toEqual({
        reasoningConfig: { type: "enabled", maxReasoningEffort: "high" },
      })
      const novaToggle = {
        ...bedrock.model("amazon.nova-2-lite-v1:0"),
        capabilities: { reasoning: { supported: true, toggle: true } },
      }
      expect(yield* fields(novaToggle, "high")).toEqual({ reasoningConfig: { type: "enabled" } })

      for (const id of ["deepseek.v3.2", "qwen.qwen3-32b-v1:0"]) {
        const model = bedrock.model(id)
        expect(yield* fields(model, "none"), `${id} none`).toEqual({ reasoning_effort: "none" })
        expect(yield* fields(model, "high"), `${id} high`).toEqual({ reasoning_effort: "high" })
      }
    }),
  )

  test("Promise ai.request exposes and preserves reasoning", async () => {
    const { ai: promise } = await import("../src/index.js")
    const req = promise.request({ model: openai(noKey).model("gpt-4o-mini"), prompt: "hi", reasoning: "medium" })
    expect(req.reasoning).toBe("medium")
  })
})
