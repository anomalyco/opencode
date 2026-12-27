import { internal } from "../src/api-internal.js"
import { describe, expect, test } from "bun:test"
import { Effect } from "effect"
import { ai, Message, ToolCallPart } from "../src/effect.js"
import { Auth } from "../src/route/auth.js"
import { compileRequest, prepareTransport } from "../src/route/client.js"
import { AnthropicMessages } from "../src/protocols/anthropic-messages.js"
import { OpenAIResponses } from "../src/protocols/openai-responses.js"
import { Gemini } from "../src/protocols/gemini.js"
import { Alibaba } from "../src/providers/alibaba.js"
import { AmazonBedrock } from "../src/providers/amazon-bedrock.js"
import { GoogleVertex } from "../src/providers/google-vertex.js"
import { Meta } from "../src/providers/meta.js"
import { OpenAI } from "../src/providers/openai.js"
import { OpenRouter } from "../src/providers/openrouter.js"
import { XAI } from "../src/providers/xai.js"
import { ZAICodingPlan } from "../src/providers/zai-coding-plan.js"
import { OpenResponses } from "../src/protocols/open-responses.js"
import { applyEffortUpdates } from "../src/effort-updates.js"
import { it, testEffect } from "./lib/effect.js"
import { dynamicResponse } from "./lib/http.js"
import { sseEvents } from "./lib/sse.js"
import { languageModel } from "./lib/model.js"

const anthropic = (id: string, updates?: boolean) =>
  languageModel({
    id,
    provider: "anthropic",
    api: AnthropicMessages.api.with({
      baseURL: "https://api.anthropic.test/v1/",
      auth: Auth.header("x-api-key", "test"),
    }),
    capabilities: updates === undefined ? undefined : { reasoning: { updates } },
  })

const openai = (id: string, updates?: boolean) =>
  languageModel({
    id,
    provider: "openai",
    api: OpenAIResponses.api.with({ baseURL: "https://api.openai.test/v1/", auth: Auth.bearer("test") }),
    capabilities: updates === undefined ? undefined : { reasoning: { updates } },
  })

const opus5 = anthropic("claude-opus-5")
const astra = openai("gpt-6-astra")

const lowFromHigh = Message.effort({ effort: "low", previous: "high" })
const conversation = [Message.user("Before."), lowFromHigh, Message.user("After.")]

const systemMessages = (body: AnthropicMessages.AnthropicMessagesBody) =>
  body.messages.filter((message) => message.role === "system")

const updates = (body: OpenAIResponses.OpenAIResponsesBody) =>
  body.input.filter((item) => "type" in item && item.type === "configuration_update")

describe("applyEffortUpdates", () => {
  test("keeps the request identity without markers and for protocols that lower them", () => {
    const plain = ai.request({ model: opus5, prompt: "hi" })
    expect(applyEffortUpdates(plain)).toBe(plain)

    const supported = ai.request({ model: opus5, messages: conversation, native: { effort: "low" } })
    expect(applyEffortUpdates(supported)).toBe(supported)
  })

  it.effect("compiles markers away for protocols without per-message effort", () =>
    Effect.gen(function* () {
      const model = languageModel({
        id: "gemini-3.5-flash",
        provider: "google",
        api: Gemini.api.with({
          baseURL: "https://generativelanguage.test/v1beta/",
          auth: Auth.header("x-goog-api-key", "test"),
        }),
      })
      const withMarkers = yield* compileRequest(ai.request({ model, messages: conversation }))
      const withoutMarkers = yield* compileRequest(
        ai.request({ model, messages: [Message.user("Before."), Message.user("After.")] }),
      )

      expect(withMarkers.body).toEqual(withoutMarkers.body)
    }),
  )
})

describe("cache policy", () => {
  it.effect("walks the tail breakpoint back past a trailing effort marker", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: opus5,
          messages: [Message.user("first"), Message.assistant("reply"), Message.user("latest"), lowFromHigh],
          native: { effort: "low" },
          cache: "auto",
        }),
      )

      expect(prepared.body.messages).toEqual([
        { role: "user", content: [{ type: "text", text: "first" }] },
        { role: "assistant", content: [{ type: "text", text: "reply" }] },
        { role: "user", content: [{ type: "text", text: "latest", cache_control: { type: "ephemeral" } }] },
        { role: "system", content: [], output_config: { effort: "low" } },
      ])
    }),
  )
})

describe("Anthropic Messages effort updates", () => {
  it.effect("lowers markers to per-turn system messages and freezes the top-level effort", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({ model: opus5, messages: conversation, native: { effort: "low" }, cache: "none" }),
      )

      expect(prepared.body.output_config).toEqual({ effort: "high" })
      expect(prepared.body.messages).toEqual([
        { role: "user", content: [{ type: "text", text: "Before." }] },
        { role: "system", content: [], output_config: { effort: "low" } },
        { role: "user", content: [{ type: "text", text: "After." }] },
      ])
    }),
  )

  it.effect("omits the frozen effort for the model default and sends `high` for a switch back to it", () =>
    Effect.gen(function* () {
      const format = { type: "json_schema" as const, schema: { type: "object" } }
      const prepared = yield* compileRequest(
        ai.request({
          model: opus5,
          messages: [
            Message.user("One."),
            Message.effort({ effort: "low" }),
            Message.user("Two."),
            Message.effort({ previous: "low" }),
            Message.user("Three."),
          ],
          native: { output_config: { format } },
          cache: "none",
        }),
      )

      expect(prepared.body.output_config).toEqual({ format })
      expect(systemMessages(prepared.body)).toEqual([
        { role: "system", content: [], output_config: { effort: "low" } },
        { role: "system", content: [], output_config: { effort: "high" } },
      ])
    }),
  )

  it.effect("resets effort to the model default, preferring capabilities.reasoning.default", () =>
    Effect.gen(function* () {
      for (const [id, expected] of [
        ["claude-opus-5", "high"],
        ["claude-opus-5-5", "medium"],
        ["claude-opus-5-6", "medium"],
        ["claude-sonnet-5-5", "high"],
        ["claude-sonnet-5-6", "medium"],
        ["claude-haiku-5-5", "medium"],
        ["claude-fable-5-2", "high"],
      ] as const) {
        const prepared = yield* compileRequest(
          ai.request({
            model: anthropic(id),
            messages: [
              Message.user("One."),
              Message.effort({ effort: "low" }),
              Message.user("Two."),
              Message.effort({ previous: "low" }),
              Message.user("Three."),
            ],
            cache: "none",
          }),
        )
        expect(systemMessages(prepared.body)).toEqual([
          { role: "system", content: [], output_config: { effort: "low" } },
          { role: "system", content: [], output_config: { effort: expected } },
        ])
      }

      const overridden = yield* compileRequest(
        ai.request({
          model: {
            ...anthropic("claude-opus-5-6"),
            capabilities: { reasoning: { updates: true, default: { type: "effort", value: "high" } } },
          },
          messages: [
            Message.user("One."),
            Message.effort({ effort: "low" }),
            Message.user("Two."),
            Message.effort({ previous: "low" }),
            Message.user("Three."),
          ],
          cache: "none",
        }),
      )
      expect(systemMessages(overridden.body)).toEqual([
        { role: "system", content: [], output_config: { effort: "low" } },
        { role: "system", content: [], output_config: { effort: "high" } },
      ])
    }),
  )

  it.effect("requests the mid-conversation output config beta only when markers are sent", () =>
    Effect.gen(function* () {
      for (const [model, expected] of [
        [opus5, true],
        [anthropic("claude-sonnet-5"), false],
      ] as const) {
        const request = ai.request({
          model,
          messages: conversation,
          native: { effort: "low" },
          http: { headers: { "anthropic-beta": "existing-beta" } },
        })
        const compiled = yield* compileRequest(request)
        const prepared = yield* prepareTransport(internal(compiled.model.api), compiled.body, request)
        const betas = prepared.request.headers["anthropic-beta"]!.split(",")
        expect(betas).toContain("existing-beta")
        expect(betas.includes("mid-conversation-output-config-2026-07-01")).toBe(expected)
      }
    }),
  )

  it.effect("moves a marker between a tool call and its result after the result", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: opus5,
          messages: [
            Message.user("Weather?"),
            Message.assistant([ToolCallPart.make({ id: "call_1", name: "lookup", input: {} })]),
            lowFromHigh,
            Message.tool({ id: "call_1", name: "lookup", result: { temp: 72 } }),
          ],
          native: { effort: "low" },
          cache: "none",
        }),
      )

      expect(prepared.body.messages).toEqual([
        { role: "user", content: [{ type: "text", text: "Weather?" }] },
        { role: "assistant", content: [{ type: "tool_use", id: "call_1", name: "lookup", input: {} }] },
        { role: "user", content: [{ type: "tool_result", tool_use_id: "call_1", content: '{"temp":72}' }] },
        { role: "system", content: [], output_config: { effort: "low" } },
      ])
    }),
  )

  it.effect("releases a held system update next to an effort marker as one valid section", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: opus5,
          messages: [
            Message.user("Fix it."),
            Message.assistant("Done."),
            lowFromHigh,
            Message.system("Update."),
            Message.user("Next."),
          ],
          native: { effort: "low" },
          cache: "none",
        }),
      )

      expect(prepared.body.messages).toEqual([
        { role: "user", content: [{ type: "text", text: "Fix it." }] },
        { role: "assistant", content: [{ type: "text", text: "Done." }] },
        { role: "system", content: [], output_config: { effort: "low" } },
        { role: "user", content: [{ type: "text", text: "Next." }] },
        { role: "system", content: [{ type: "text", text: "Update.", cache_control: undefined }] },
      ])
    }),
  )

  it.effect("falls back to a plain top-level effort when history drifted from the current effort", () =>
    Effect.gen(function* () {
      const drifted = yield* compileRequest(
        ai.request({ model: opus5, messages: conversation, native: { effort: "medium" }, cache: "none" }),
      )
      const plain = yield* compileRequest(
        ai.request({
          model: opus5,
          messages: [Message.user("Before."), Message.user("After.")],
          native: { effort: "medium" },
          cache: "none",
        }),
      )

      expect(drifted.body).toEqual(plain.body)
      expect(drifted.body.output_config).toEqual({ effort: "medium" })
    }),
  )

  for (const [id, supported] of [
    ["claude-opus-5", true],
    ["claude-opus-5-20260901", true],
    ["anthropic/claude-opus-5", true],
    ["claude-fable-5-1", true],
    ["claude-mythos-5-1", true],
    ["claude-opus-5-5", true],
    ["claude-sonnet-5-5", true],
    ["anthropic/claude-sonnet-5-5", true],
    ["claude-sonnet-6", true],
    ["claude-haiku-6", true],
    ["claude-fable-5", false],
    ["claude-opus-4-8", false],
    ["claude-sonnet-5", false],
    ["claude-sonnet-5-20260801", false],
    ["kimi-k2.5", false],
  ] as const) {
    it.effect(`${supported ? "lowers" : "strips"} markers for ${id}`, () =>
      Effect.gen(function* () {
        const prepared = yield* compileRequest(
          ai.request({ model: anthropic(id), messages: conversation, native: { effort: "low" } }),
        )

        expect(systemMessages(prepared.body)).toHaveLength(supported ? 1 : 0)
        expect(prepared.body.output_config).toEqual({ effort: supported ? "high" : "low" })
      }),
    )
  }

  it.effect("honors the compatibility override in both directions", () =>
    Effect.gen(function* () {
      const enabled = yield* compileRequest(
        ai.request({
          model: anthropic("claude-sonnet-5", true),
          messages: conversation,
          native: { effort: "low" },
        }),
      )
      const disabled = yield* compileRequest(
        ai.request({
          model: anthropic("claude-opus-5", false),
          messages: conversation,
          native: { effort: "low" },
        }),
      )

      expect(systemMessages(enabled.body)).toHaveLength(1)
      expect(systemMessages(disabled.body)).toHaveLength(0)
    }),
  )

  it.effect("strips markers when thinking is disabled or between_tools", () =>
    Effect.gen(function* () {
      const sonnet = anthropic("claude-sonnet-5-5")
      const betweenTools = yield* compileRequest(
        ai.request({
          model: sonnet,
          messages: conversation,
          native: { thinking: { type: "between_tools" }, effort: "low" },
        }),
      )

      expect(systemMessages(betweenTools.body)).toHaveLength(0)
      expect(betweenTools.body.output_config).toEqual({ effort: "low" })
    }),
  )

  it.effect("strips markers for Opus 5.0 on Bedrock Mantle Messages while lowering Opus 5.5", () =>
    Effect.gen(function* () {
      const mantle = AmazonBedrock.amazonBedrock({ apiKey: "test", region: "us-east-1" })
      const opus50 = yield* compileRequest(
        ai.request({
          model: mantle.model("anthropic.claude-opus-5", { api: "messages" }),
          messages: conversation,
          native: { effort: "low" },
        }),
      )
      const opus55 = yield* compileRequest(
        ai.request({
          model: mantle.model("anthropic.claude-opus-5-5", { api: "messages" }),
          messages: conversation,
          native: { effort: "low" },
        }),
      )

      expect(systemMessages(opus50.body)).toHaveLength(0)
      expect(opus50.body.output_config).toEqual({ effort: "low" })
      expect(systemMessages(opus55.body)).toEqual([{ role: "system", content: [], output_config: { effort: "low" } }])
      expect(opus55.body.output_config).toEqual({ effort: "high" })
    }),
  )

  it.effect("lowers markers on the Vertex Anthropic route for models that support them", () =>
    Effect.gen(function* () {
      const vertex = GoogleVertex.googleVertex({ accessToken: "test", location: "global", project: "test" })
      const opus5 = yield* compileRequest(
        ai.request({
          model: vertex.model("claude-opus-5", { api: "messages" }),
          messages: conversation,
          native: { effort: "low" },
        }),
      )
      const opus48 = yield* compileRequest(
        ai.request({
          model: vertex.model("claude-opus-4-8", { api: "messages" }),
          messages: conversation,
          native: { effort: "low" },
        }),
      )

      expect(systemMessages(opus5.body)).toEqual([{ role: "system", content: [], output_config: { effort: "low" } }])
      expect(opus5.body.output_config).toEqual({ effort: "high" })
      expect(systemMessages(opus48.body)).toHaveLength(0)
      expect(opus48.body.output_config).toEqual({ effort: "low" })
    }),
  )
})

describe("OpenAI Responses effort updates", () => {
  it.effect("lowers markers to configuration_update items and freezes reasoning.effort", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({ model: astra, messages: conversation, native: { reasoningEffort: "low" } }),
      )

      expect(prepared.body.reasoning).toEqual({ effort: "high" })
      expect(prepared.body.input).toEqual([
        { type: "message", role: "user", content: [{ type: "input_text", text: "Before." }] },
        { type: "configuration_update", reasoning: { effort: "low" } },
        { type: "message", role: "user", content: [{ type: "input_text", text: "After." }] },
      ])
    }),
  )

  it.effect("coalesces consecutive updates so the newest wins", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: astra,
          messages: [
            Message.user("Before."),
            Message.effort({ effort: "low", previous: "medium" }),
            Message.effort({ effort: "xhigh", previous: "low" }),
            Message.user("After."),
          ],
          native: { reasoningEffort: "xhigh" },
        }),
      )

      expect(prepared.body.reasoning).toEqual({ effort: "medium" })
      expect(prepared.body.input).toEqual([
        { type: "message", role: "user", content: [{ type: "input_text", text: "Before." }] },
        { type: "configuration_update", reasoning: { effort: "xhigh" } },
        { type: "message", role: "user", content: [{ type: "input_text", text: "After." }] },
      ])
    }),
  )

  it.effect("omits reasoning.effort for the model default and sends `medium` for a switch back to it", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: astra,
          messages: [
            Message.user("One."),
            Message.effort({ effort: "low" }),
            Message.user("Two."),
            Message.effort({ previous: "low" }),
            Message.user("Three."),
          ],
        }),
      )

      expect(prepared.body.reasoning).toBeUndefined()
      expect(updates(prepared.body)).toEqual([
        { type: "configuration_update", reasoning: { effort: "low" } },
        { type: "configuration_update", reasoning: { effort: "medium" } },
      ])
    }),
  )

  it.effect("falls back to a plain top-level effort when history drifted from the current effort", () =>
    Effect.gen(function* () {
      const drifted = yield* compileRequest(
        ai.request({ model: astra, messages: conversation, native: { reasoningEffort: "xhigh" } }),
      )
      const plain = yield* compileRequest(
        ai.request({
          model: astra,
          messages: [Message.user("Before."), Message.user("After.")],
          native: { reasoningEffort: "xhigh" },
        }),
      )

      expect(drifted.body).toEqual(plain.body)
      expect(drifted.body.reasoning).toEqual({ effort: "xhigh" })
    }),
  )

  it.effect("strips markers when automatic context management is enabled", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: astra,
          messages: conversation,
          native: { reasoningEffort: "low", contextManagement: [{ type: "compaction" }] },
        }),
      )

      expect(updates(prepared.body)).toEqual([])
      expect(prepared.body.reasoning).toEqual({ effort: "low" })
      expect(prepared.body.context_management).toEqual([{ type: "compaction" }])
    }),
  )

  it.effect("strips markers when the body overlay selects pro reasoning mode", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: OpenAI.openai({ apiKey: "fixture", body: { reasoning: { mode: "pro" } } }).model("gpt-6-sol"),
          messages: conversation,
          native: { reasoningEffort: "low" },
        }),
      )

      expect(updates(prepared.body)).toEqual([])
      expect(prepared.body.reasoning).toEqual({ effort: "low" })
    }),
  )

  it.effect("strips markers when provider options select pro reasoning mode", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: OpenAI.openai({ apiKey: "fixture" }).model("gpt-6-sol"),
          messages: conversation,
          native: { reasoningEffort: "low", reasoningMode: "pro" },
        }),
      )

      expect(updates(prepared.body)).toEqual([])
      expect(prepared.body.reasoning).toEqual({ effort: "low", mode: "pro" })
    }),
  )

  for (const [id, supported] of [
    ["gpt-6-astra", true],
    ["openai/gpt-6-astra", true],
    ["gpt-6-sol", true],
    ["openai/gpt-6-sol", true],
    ["gpt-6-luna", true],
    ["openai/gpt-6-luna", true],
    ["gpt-6", true],
    ["gpt-6.1-sol", true],
    ["openai/gpt-6.1-sol", true],
    ["GPT-6.1-SOL", true],
    ["gpt-6-astra-2026-09-01", true],
    ["gpt-6-sol-pro", true],
    ["gpt-6-luna-pro", true],
    ["gpt-6-sol-fast", true],
    ["gpt-7", true],
    ["openai/gpt-7.2-new-family", true],
    ["gpt-10.1", true],
    ["gpt-5", false],
    ["gpt-5.6-sol", false],
    ["gpt-5.10", false],
    ["not-gpt-6-sol", false],
    ["gpt-6foo", false],
    ["gpt-6.x-sol", false],
    ["future-model", false],
  ] as const) {
    it.effect(`${supported ? "lowers" : "strips"} markers for ${id}`, () =>
      Effect.gen(function* () {
        const prepared = yield* compileRequest(
          ai.request({ model: openai(id), messages: conversation, native: { reasoningEffort: "low" } }),
        )

        expect(updates(prepared.body)).toHaveLength(supported ? 1 : 0)
        expect(prepared.body.reasoning).toEqual({ effort: supported ? "high" : "low" })
      }),
    )
  }

  it.effect("honors the compatibility override in both directions", () =>
    Effect.gen(function* () {
      const enabled = yield* compileRequest(
        ai.request({
          model: openai("gpt-5.5", true),
          messages: conversation,
          native: { reasoningEffort: "low" },
        }),
      )
      const disabled = yield* compileRequest(
        ai.request({
          model: openai("gpt-6-astra", false),
          messages: conversation,
          native: { reasoningEffort: "low" },
        }),
      )

      expect(updates(enabled.body)).toHaveLength(1)
      expect(updates(disabled.body)).toHaveLength(0)
    }),
  )

  const checkpoint = { type: "compaction", id: "cmp_1", encrypted_content: "opaque" }
  const compactRequest = ai.request({
    model: OpenAI.openai({ apiKey: "fixture" }).model("gpt-6-astra"),
    messages: conversation,
    native: { reasoningEffort: "low" },
  })

  testEffect(
    dynamicResponse(({ text, respond }) =>
      Effect.sync(() => {
        const body = JSON.parse(text)
        expect(body.reasoning).toEqual({ effort: "high" })
        expect(body.input).toEqual([
          { type: "message", role: "user", content: [{ type: "input_text", text: "Before." }] },
          { type: "configuration_update", reasoning: { effort: "low" } },
          { type: "message", role: "user", content: [{ type: "input_text", text: "After." }] },
          { type: "compaction_trigger" },
        ])
        return respond(sseEvents({ type: "response.completed", response: { id: "resp_1", output: [checkpoint] } }), {
          headers: { "content-type": "text/event-stream" },
        })
      }),
    ),
  ).effect("keeps configuration updates in the checkpoint body", () =>
    Effect.gen(function* () {
      const result = yield* ai.compact(compactRequest, { mechanism: "trigger" })
      expect(result.checkpoint.encrypted).toBe("opaque")
    }),
  )

  testEffect(
    dynamicResponse(({ request, text, respond }) =>
      Effect.sync(() => {
        expect(new URL(request.url).pathname).toEndWith("/responses/compact")
        expect(JSON.parse(text).input).toEqual([
          { type: "message", role: "user", content: [{ type: "input_text", text: "Before." }] },
          { type: "message", role: "user", content: [{ type: "input_text", text: "After." }] },
        ])
        return respond(JSON.stringify({ object: "response.compaction", output: [checkpoint] }))
      }),
    ),
  ).effect("drops markers from the compaction endpoint body", () =>
    Effect.gen(function* () {
      const result = yield* ai.compact(compactRequest, { mechanism: "endpoint" })
      expect(result.replacement.map((message) => message.content[0]?.type)).toEqual(["compaction"])
    }),
  )
})

describe("Open Responses effort updates", () => {
  const compatible = (updates?: boolean) =>
    languageModel({
      id: "gpt-6.2-sol",
      provider: "github-copilot",
      api: OpenResponses.api.with({
        baseURL: "https://api.githubcopilot.test",
        auth: Auth.bearer("test"),
      }),
      capabilities: updates === undefined ? undefined : { reasoning: { updates } },
    })

  it.effect("lowers markers to configuration_update items and freezes reasoning.effort for opted-in models", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({ model: compatible(true), messages: conversation, native: { reasoningEffort: "low" } }),
      )

      expect(prepared.body.reasoning).toEqual({ effort: "high" })
      expect(prepared.body.input).toEqual([
        { type: "message", role: "user", content: [{ type: "input_text", text: "Before." }] },
        { type: "configuration_update", reasoning: { effort: "low" } },
        { type: "message", role: "user", content: [{ type: "input_text", text: "After." }] },
      ])
    }),
  )

  it.effect("strips markers unless the model opts in", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({ model: compatible(), messages: conversation, native: { reasoningEffort: "low" } }),
      )

      expect(updates(prepared.body)).toEqual([])
      expect(prepared.body.reasoning).toEqual({ effort: "low" })
    }),
  )
})

describe("APIs built on the Anthropic Messages and Open Responses formats", () => {
  // Each of these APIs makes its own protocol from a shared body; the effort update support must come along.
  const settings = { baseURL: "https://api.example.test/v1", apiKey: "test" }
  const wrapped = [
    Alibaba.alibaba(settings).model("test-model", { api: "messages" }),
    Alibaba.alibaba(settings).model("test-model", { api: "responses" }),
    Meta.meta(settings).model("test-model", { api: "messages" }),
    Meta.meta(settings).model("test-model", { api: "responses" }),
    OpenRouter.openrouter(settings).model("test-model", { api: "responses" }),
    XAI.xai(settings).model("test-model", { api: "responses" }),
    ZAICodingPlan.zaiCodingPlan(settings).model("test-model", { api: "messages" }),
    ZAICodingPlan.zaiCodingPlan(settings).model("test-model", { api: "responses" }),
  ]

  test("covers every wrapping API", () => {
    expect(wrapped.map((base) => `${base.provider}/${base.api.name}`).toSorted()).toEqual([
      "alibaba/messages",
      "alibaba/responses",
      "meta/messages",
      "meta/responses",
      "openrouter/responses",
      "xai/responses",
      "zai-coding-plan/messages",
      "zai-coding-plan/responses",
    ])
  })

  for (const base of wrapped) {
    const label = `${base.provider}/${base.api.name}`
    const model = (updates?: boolean) =>
      languageModel({
        id: "test-model",
        provider: base.provider,
        api: base.api.with({ baseURL: "https://api.example.test/v1", auth: Auth.bearer("test") }),
        capabilities: updates === undefined ? undefined : { reasoning: { updates } },
      })
    const messages = base.api.name === "messages"

    it.effect(`${label} sends effort updates only for models that opt in`, () =>
      Effect.gen(function* () {
        const send = (updates?: boolean) =>
          compileRequest(
            ai.request({
              model: model(updates),
              messages: conversation,
              native: messages ? { effort: "low" } : { reasoningEffort: "low" },
              cache: "none",
            }),
          ).pipe(
            Effect.map((prepared) => {
              const body = prepared.body as { messages?: Array<{ role: string }>; input?: Array<{ type?: string }> }
              return messages
                ? (body.messages ?? []).some((message) => message.role === "system")
                : (body.input ?? []).some((item) => item.type === "configuration_update")
            }),
          )
        expect(yield* send(true)).toBe(true)
        expect(yield* send()).toBe(false)
      }),
    )
  }
})
