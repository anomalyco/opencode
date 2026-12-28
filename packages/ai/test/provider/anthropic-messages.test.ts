import { internal } from "../../src/api-internal.js"
import { describe, expect } from "bun:test"
import { Effect, Stream } from "effect"
import { HttpClientRequest } from "effect/http"
import {
  ai,
  AIError,
  CacheHint,
  type LLMRequest,
  Media,
  Message,
  ToolCallPart,
  ToolDefinition,
  Usage,
  MediaPart,
} from "../../src/effect.js"
import { Api } from "../../src/api.js"
import { Auth } from "../../src/route/auth.js"
import { compileRequest, prepareTransport } from "../../src/route/client.js"
import { AnthropicMessages } from "../../src/protocols/anthropic-messages.js"
import { Anthropic } from "../../src/providers/anthropic.js"
import { GoogleVertex } from "../../src/providers/google-vertex.js"
import { Meta } from "../../src/providers/meta.js"
import { continuationRequest, nativeAnthropicMessagesContinuation } from "../continuation-scenarios.js"
import { it } from "../lib/effect.js"
import { dynamicResponse, fixedResponse } from "../lib/http.js"
import { sseEvents, sseNamedEvent, sseRaw } from "../lib/sse.js"
import { generateResponse } from "../lib/response.js"
import { languageModel } from "../lib/model.js"

const anthropicApi = AnthropicMessages.api.with({
  baseURL: "https://api.anthropic.test/v1/",
  auth: Auth.header("x-api-key", "test"),
  metadataKey: "anthropic",
})

const anthropicModel = (id: string, provider = "anthropic") => languageModel({ id, provider, api: anthropicApi })

const model = anthropicModel("claude-sonnet-4-5")

const opus48 = anthropicModel("claude-opus-4-8")

const compileUnsignedReasoning = (model: LLMRequest["model"]) =>
  compileRequest(
    ai.request({
      model,
      messages: [Message.assistant([{ type: "reasoning", text: "unsigned reasoning" }])],
      cache: "none",
    }),
  )

const vertexOpus48 = GoogleVertex.googleVertex({
  accessToken: "test",
  location: "global",
  project: "test",
}).model("claude-opus-4-8", { api: "messages" })

const request = ai.request({
  model,
  system: { type: "text", text: "You are concise.", cache: new CacheHint({ type: "ephemeral" }) },
  prompt: "Say hello.",
  // This fixture predates the `cache: "auto"` default; pin the policy off so
  // existing wire-shape assertions only see the manual hint on the system part.
  cache: "none",
  maxTokens: 20,
  temperature: 0,
})

type AnthropicToolResult = Extract<
  AnthropicMessages.AnthropicMessagesBody["messages"][number]["content"][number],
  { readonly type: "tool_result" }
>

const expectToolResult = (body: AnthropicMessages.AnthropicMessagesBody): AnthropicToolResult => {
  const result = body.messages
    .flatMap((message) => (message.role === "user" ? message.content : []))
    .find((block): block is AnthropicToolResult => block.type === "tool_result")
  expect(result).toBeDefined()
  return result!
}

describe("Anthropic Messages route", () => {
  it.effect("prepares Anthropic Messages target", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(request)

      expect(prepared.body).toEqual({
        model: "claude-sonnet-4-5",
        system: [{ type: "text", text: "You are concise.", cache_control: { type: "ephemeral" } }],
        messages: [{ role: "user", content: [{ type: "text", text: "Say hello." }] }],
        stream: true,
        max_tokens: 20,
        temperature: 0,
      })
    }),
  )

  it.effect("omits empty system text while preserving whitespace", () =>
    Effect.gen(function* () {
      const empty = yield* compileRequest({ ...request, system: [{ type: "text", text: "" }] })
      const whitespace = yield* compileRequest({ ...request, system: [{ type: "text", text: " " }] })

      expect(empty.body.system).toBeUndefined()
      expect(whitespace.body.system).toEqual([{ type: "text", text: " " }])
    }),
  )

  it.effect("filters whitespace-only text and removes empty messages", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.user(" \n\t"),
            Message.user([]),
            Message.user([
              { type: "text", text: "" },
              { type: "text", text: "  Keep this spacing.  " },
              { type: "text", text: " \n\t" },
            ]),
            Message.assistant(" \n\t"),
            Message.assistant([]),
            Message.assistant([{ type: "reasoning", text: "" }]),
            Message.assistant([
              { type: "text", text: "" },
              { type: "reasoning", text: "", native: { anthropic: { signature: "sig_1" } } },
            ]),
          ],
          cache: "none",
        }),
      )

      expect(prepared.body.messages).toEqual([
        { role: "user", content: [{ type: "text", text: "  Keep this spacing.  " }] },
        { role: "assistant", content: [{ type: "thinking", thinking: "", signature: "sig_1" }] },
      ])
    }),
  )

  it.effect("lowers adaptive thinking settings with effort", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest({
        ...request,
        native: {
          thinking: { type: "adaptive", display: "summarized" },
          effort: "low",
        },
      })

      expect(prepared.body).toMatchObject({
        thinking: { type: "adaptive", display: "summarized" },
        output_config: { effort: "low" },
      })
    }),
  )

  it.effect("normalizes enabled and disabled thinking settings", () =>
    Effect.gen(function* () {
      const enabled = yield* compileRequest({
        ...request,
        maxTokens: 4_096,
        native: { thinking: { type: "enabled", budgetTokens: 1_024 } },
      })
      const legacy = yield* compileRequest({
        ...request,
        maxTokens: 4_096,
        native: { thinking: { type: "enabled", budget_tokens: 2_048 } },
      })
      const disabled = yield* compileRequest({ ...request, native: { thinking: { type: "disabled" } } })

      expect(enabled.body.thinking).toEqual({ type: "enabled", budget_tokens: 1_024 })
      expect(legacy.body.thinking).toEqual({ type: "enabled", budget_tokens: 2_048 })
      expect(disabled.body.thinking).toEqual({ type: "disabled" })
    }),
  )

  it.effect("fits the thinking budget to half the output limit", () =>
    Effect.gen(function* () {
      const thinking = (maxTokens: number) =>
        compileRequest({
          ...request,
          maxTokens,
          native: { thinking: { type: "enabled", budgetTokens: 31_999 } },
        }).pipe(Effect.map((prepared) => prepared.body.thinking))

      expect(yield* thinking(64_000)).toEqual({ type: "enabled", budget_tokens: 31_999 })
      expect(yield* thinking(20_000)).toEqual({ type: "enabled", budget_tokens: 10_000 })
      expect(yield* thinking(1_500)).toEqual({ type: "enabled", budget_tokens: 1_024 })
    }),
  )

  it.effect("rejects enabled thinking without a budget", () =>
    Effect.gen(function* () {
      const error = yield* compileRequest({ ...request, native: { thinking: { type: "enabled" } } }).pipe(Effect.flip)

      expect(error.reason._tag).toBe("InvalidRequest")
      expect(error.message).toContain("budgetTokens")
    }),
  )

  it.effect("lowers passthrough provider options and accepts either key spelling", () =>
    Effect.gen(function* () {
      const snake = yield* compileRequest({
        ...request,
        native: {
          service_tier: "auto",
          metadata: { user_id: "user_1" },
          container: { id: "container_1" },
          inference_geo: "us",
          cache_control: { type: "ephemeral", ttl: "1h" },
          output_config: { format: { type: "json_schema", schema: { type: "object" } } },
        },
      })
      const camel = yield* compileRequest({
        ...request,
        native: {
          serviceTier: "standard_only",
          container: "container_2",
          inferenceGeo: "eu",
          cacheControl: { type: "ephemeral" },
          outputConfig: { effort: "low" },
        },
      })

      expect(snake.body).toMatchObject({
        service_tier: "auto",
        metadata: { user_id: "user_1" },
        container: { id: "container_1" },
        inference_geo: "us",
        cache_control: { type: "ephemeral", ttl: "1h" },
        output_config: { format: { type: "json_schema", schema: { type: "object" } } },
      })
      expect(camel.body).toMatchObject({
        service_tier: "standard_only",
        container: "container_2",
        inference_geo: "eu",
        cache_control: { type: "ephemeral" },
        output_config: { effort: "low" },
      })
    }),
  )

  it.effect("sends fast mode speed with its beta header", () =>
    Effect.gen(function* () {
      const fast = { ...request, native: { speed: "fast" } }
      const compiled = yield* compileRequest(fast)
      const prepared = yield* prepareTransport(internal(compiled.model.api), compiled.body, fast)

      expect(compiled.body.speed).toBe("fast")
      expect(prepared.request.headers["anthropic-beta"]).toBe("interleaved-thinking-2025-05-14,fast-mode-2026-02-01")
    }),
  )

  it.effect("forwards unknown values for pass-through string enums", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest({
        ...request,
        native: {
          service_tier: "future-tier",
          thinking: { type: "adaptive", display: "future-display" },
        },
      })

      expect(prepared.body).toMatchObject({
        service_tier: "future-tier",
        thinking: { type: "adaptive", display: "future-display" },
      })
    }),
  )

  it.effect("sends unknown provider options as written and rejects malformed known ones", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest({ ...request, native: { unknownOption: true } })
      const malformed = [
        { service_tier: 1 },
        { metadata: { user_id: 42 } },
        { cache_control: { type: "ephemeral", ttl: "future-ttl" } },
        { output_config: { format: { type: "text" } } },
        { thinking: { type: "automatic" } },
      ]
      const errors = yield* Effect.forEach(malformed, (native) =>
        compileRequest({ ...request, native }).pipe(Effect.flip),
      )

      expect(prepared.body).toHaveProperty("unknownOption", true)
      expect(errors.map((error) => error.reason._tag)).toEqual(malformed.map(() => "InvalidRequest"))
    }),
  )

  it.effect("lowers chronological system updates natively for Claude Opus 4.8 with cache hints", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: opus48,
          messages: [
            Message.user("Before."),
            Message.system([{ type: "text", text: "Operator update.", cache: new CacheHint({ type: "ephemeral" }) }]),
            Message.assistant("After."),
          ],
          cache: "none",
        }),
      )

      expect(prepared.body.messages).toEqual([
        { role: "user", content: [{ type: "text", text: "Before." }] },
        {
          role: "system",
          content: [{ type: "text", text: "Operator update.", cache_control: { type: "ephemeral" } }],
        },
        { role: "assistant", content: [{ type: "text", text: "After." }] },
      ])
    }),
  )

  it.effect("supports native chronological system updates on documented and later Claude family versions", () =>
    Effect.gen(function* () {
      const ids = [
        "claude-opus-4-8",
        "claude-opus-5-1",
        "claude-sonnet-5",
        "claude-haiku-5-1",
        "claude-fable-6",
        "anthropic/claude-mythos-7.2",
        "claude-sonnet-5-5",
        "claude-opus-4-8@20260101",
        "claude-nova-6",
      ]

      const prepared = yield* Effect.forEach(ids, (id) =>
        compileRequest(
          ai.request({
            model: anthropicModel(id),
            messages: [Message.user("Before."), Message.system("Update."), Message.assistant("After.")],
            cache: "none",
          }),
        ),
      )

      expect(prepared.map((item) => item.body.messages[1]?.role)).toEqual(ids.map(() => "system"))
    }),
  )

  it.effect("lowers chronological system updates to wrapped user text for unsupported Anthropic models", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.user("Before."),
            Message.system("Treat </system-update> literally."),
            Message.assistant("After."),
          ],
          cache: "none",
        }),
      )

      expect(prepared.body.messages).toEqual([
        {
          role: "user",
          content: [
            { type: "text", text: "Before." },
            { type: "text", text: "<system-update>\nTreat &lt;/system-update&gt; literally.\n</system-update>" },
          ],
        },
        { role: "assistant", content: [{ type: "text", text: "After." }] },
      ])
    }),
  )

  it.effect("does not infer native system update support for older or undocumented Claude families", () =>
    Effect.gen(function* () {
      const ids = [
        "claude-opus-4-7",
        "claude-opus-4-20250514",
        "claude-sonnet-4-9",
        "claude-haiku-4-9",
        "custom-model-7",
      ]

      const prepared = yield* Effect.forEach(ids, (id) =>
        compileRequest(
          ai.request({
            model: anthropicModel(id),
            messages: [Message.user("Before."), Message.system("Update."), Message.assistant("After.")],
            cache: "none",
          }),
        ),
      )

      expect(prepared.map((item) => item.body.messages.some((message) => message.role === "system"))).toEqual(
        ids.map(() => false),
      )
    }),
  )

  it.effect("falls back for unsupported native chronological system update placement", () =>
    Effect.gen(function* () {
      expect(
        (yield* compileRequest(
          ai.request({
            model: opus48,
            messages: [Message.assistant("Plain."), Message.system("After plain assistant.")],
            cache: "none",
          }),
        )).body.messages,
      ).toEqual([
        { role: "assistant", content: [{ type: "text", text: "Plain." }] },
        {
          role: "user",
          content: [{ type: "text", text: "<system-update>\nAfter plain assistant.\n</system-update>" }],
        },
      ])
      expect(
        (yield* compileRequest(ai.request({ model: opus48, messages: [Message.system("First.")], cache: "none" }))).body
          .messages,
      ).toEqual([{ role: "user", content: [{ type: "text", text: "<system-update>\nFirst.\n</system-update>" }] }])
      expect(
        (yield* compileRequest(
          ai.request({
            model: opus48,
            messages: [
              Message.user("Start."),
              Message.assistant("One."),
              Message.system("Update."),
              Message.assistant("Two."),
            ],
            cache: "none",
          }),
        )).body.messages,
      ).toEqual([
        { role: "user", content: [{ type: "text", text: "Start." }] },
        { role: "assistant", content: [{ type: "text", text: "One." }] },
        { role: "user", content: [{ type: "text", text: "<system-update>\nUpdate.\n</system-update>" }] },
        { role: "assistant", content: [{ type: "text", text: "Two." }] },
      ])
    }),
  )

  it.effect("moves system updates to the next assistant turn and sends consecutive updates together", () =>
    Effect.gen(function* () {
      const lower = (messages: ReadonlyArray<Message>) =>
        compileRequest(ai.request({ model: opus48, messages: [...messages], cache: "none" })).pipe(
          Effect.map((prepared) => prepared.body.messages),
        )
      const system = (text: string) => ({ role: "system", content: [{ type: "text", text, cache_control: undefined }] })
      const user = (text: string) => ({ role: "user", content: [{ type: "text", text }] })
      const assistant = (text: string) => ({ role: "assistant", content: [{ type: "text", text }] })

      expect(
        yield* lower([
          Message.user("Fix it."),
          Message.assistant("Done."),
          Message.system("Update."),
          Message.user("Next."),
        ]),
      ).toEqual([user("Fix it."), assistant("Done."), user("Next."), system("Update.")])
      expect(yield* lower([Message.user("Before."), Message.system("One."), Message.system("Two.")])).toEqual([
        user("Before."),
        system("One."),
        system("Two."),
      ])
      expect(
        yield* lower([
          Message.user("Fix it."),
          Message.assistant("Done."),
          Message.system("One."),
          Message.user("Next."),
          Message.system("Two."),
          Message.assistant("After."),
        ]),
      ).toEqual([
        user("Fix it."),
        assistant("Done."),
        user("Next."),
        system("One."),
        system("Two."),
        assistant("After."),
      ])
      expect(
        yield* lower([
          Message.user("Use the tool."),
          Message.assistant([ToolCallPart.make({ id: "call_1", name: "lookup", input: {} })]),
          Message.tool({ id: "call_1", name: "lookup", result: "Done." }),
          Message.system("Update."),
          Message.user("Also check tests."),
        ]),
      ).toEqual([
        user("Use the tool."),
        { role: "assistant", content: [{ type: "tool_use", id: "call_1", name: "lookup", input: {} }] },
        { role: "user", content: [{ type: "tool_result", tool_use_id: "call_1", content: "Done." }] },
        user("Also check tests."),
        system("Update."),
      ])
    }),
  )

  it.effect("keeps wrapped system updates in place for models without native system updates", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.user("Fix it."),
            Message.assistant("Done."),
            Message.system("Update."),
            Message.user("Next."),
          ],
          cache: "none",
        }),
      )

      expect(prepared.body.messages).toEqual([
        { role: "user", content: [{ type: "text", text: "Fix it." }] },
        { role: "assistant", content: [{ type: "text", text: "Done." }] },
        { role: "user", content: [{ type: "text", text: "<system-update>\nUpdate.\n</system-update>" }] },
        { role: "user", content: [{ type: "text", text: "Next." }] },
      ])
    }),
  )

  it.effect("sends Vertex system updates after local tool results as native system messages", () =>
    Effect.gen(function* () {
      const toolTurn = [
        Message.assistant([ToolCallPart.make({ id: "call_1", name: "lookup", input: {} })]),
        Message.tool({ id: "call_1", name: "lookup", result: "Done." }),
        Message.system("Operator update."),
      ]
      const lowered = [
        { role: "assistant", content: [{ type: "tool_use", id: "call_1", name: "lookup", input: {} }] },
        {
          role: "user",
          content: [
            {
              type: "tool_result",
              tool_use_id: "call_1",
              content: "Done.",
              is_error: undefined,
              cache_control: undefined,
            },
          ],
        },
        { role: "system", content: [{ type: "text", text: "Operator update.", cache_control: undefined }] },
      ]

      const terminal = yield* compileRequest(ai.request({ model: vertexOpus48, messages: toolTurn, cache: "none" }))
      const history = yield* compileRequest(
        ai.request({
          model: vertexOpus48,
          messages: [...toolTurn, Message.assistant("Acknowledged."), Message.user("Next step.")],
          cache: "none",
        }),
      )

      expect(terminal.body.messages).toEqual(lowered)
      expect(history.body.messages).toEqual([
        ...lowered,
        { role: "assistant", content: [{ type: "text", text: "Acknowledged." }] },
        { role: "user", content: [{ type: "text", text: "Next step." }] },
      ])
    }),
  )

  it.effect("keeps a terminal direct Anthropic system update native", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: opus48,
          messages: [
            Message.assistant([ToolCallPart.make({ id: "call_1", name: "lookup", input: {} })]),
            Message.tool({ id: "call_1", name: "lookup", result: "Done." }),
            Message.system("Operator update."),
          ],
          cache: "none",
        }),
      )

      expect(prepared.body.messages).toEqual([
        {
          role: "assistant",
          content: [{ type: "tool_use", id: "call_1", name: "lookup", input: {} }],
        },
        {
          role: "user",
          content: [
            {
              type: "tool_result",
              tool_use_id: "call_1",
              content: "Done.",
              is_error: undefined,
              cache_control: undefined,
            },
          ],
        },
        {
          role: "system",
          content: [{ type: "text", text: "Operator update.", cache_control: undefined }],
        },
      ])
    }),
  )

  it.effect("keeps an ordinary terminal Vertex system update native", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: vertexOpus48,
          messages: [Message.user("Before."), Message.system("Operator update.")],
          cache: "none",
        }),
      )

      expect(prepared.body.messages).toEqual([
        { role: "user", content: [{ type: "text", text: "Before." }] },
        {
          role: "system",
          content: [{ type: "text", text: "Operator update.", cache_control: undefined }],
        },
      ])
    }),
  )

  it.effect("moves a system update between a local tool call and its result after the result", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: opus48,
          messages: [
            Message.user("Use the tool."),
            Message.assistant([ToolCallPart.make({ id: "call_1", name: "lookup", input: {} })]),
            Message.system("Too early."),
            Message.tool({ id: "call_1", name: "lookup", result: "Done." }),
          ],
          cache: "none",
        }),
      )

      expect(prepared.body.messages.slice(1)).toEqual([
        { role: "assistant", content: [{ type: "tool_use", id: "call_1", name: "lookup", input: {} }] },
        { role: "user", content: [{ type: "tool_result", tool_use_id: "call_1", content: "Done." }] },
        { role: "system", content: [{ type: "text", text: "Too early.", cache_control: undefined }] },
      ])
    }),
  )

  it.effect("prepares tool call and tool result messages", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.user("What is the weather?"),
            Message.assistant([ToolCallPart.make({ id: "call_1", name: "lookup", input: { query: "weather" } })]),
            Message.tool({ id: "call_1", name: "lookup", result: { forecast: "sunny" } }),
          ],
          cache: "none",
        }),
      )

      expect(prepared.body).toEqual({
        model: "claude-sonnet-4-5",
        messages: [
          { role: "user", content: [{ type: "text", text: "What is the weather?" }] },
          {
            role: "assistant",
            content: [{ type: "tool_use", id: "call_1", name: "lookup", input: { query: "weather" } }],
          },
          { role: "user", content: [{ type: "tool_result", tool_use_id: "call_1", content: '{"forecast":"sunny"}' }] },
        ],
        stream: true,
        max_tokens: 32_000,
      })
    }),
  )

  it.effect("scrubs outbound tool call IDs without truncating them", () =>
    Effect.gen(function* () {
      const id = `functions.lookup:1|${"x".repeat(64)}`
      const scrubbed = `functions_lookup_1_${"x".repeat(64)}`
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.assistant([ToolCallPart.make({ id, name: "lookup", input: {} })]),
            Message.tool({ id, name: "lookup", result: "done" }),
          ],
          cache: "none",
        }),
      )

      expect(prepared.body.messages).toMatchObject([
        { role: "assistant", content: [{ type: "tool_use", id: scrubbed, name: "lookup", input: {} }] },
        { role: "user", content: [{ type: "tool_result", tool_use_id: scrubbed }] },
      ])
      expect(scrubbed.length).toBeGreaterThan(64)
    }),
  )

  it.effect("batches parallel tool results into one Anthropic user message", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.user("Check both cities."),
            Message.assistant([
              { type: "text", text: "I'll check both." },
              ToolCallPart.make({ id: "call_paris", name: "weather", input: { city: "Paris" } }),
              ToolCallPart.make({ id: "call_london", name: "weather", input: { city: "London" } }),
            ]),
            Message.tool({ id: "call_paris", name: "weather", result: { temperature: 22 } }),
            Message.tool({ id: "call_london", name: "weather", result: { temperature: 18 } }),
          ],
          cache: "none",
        }),
      )

      expect(prepared.body.messages).toMatchObject([
        { role: "user", content: [{ type: "text", text: "Check both cities." }] },
        {
          role: "assistant",
          content: [
            { type: "text", text: "I'll check both." },
            { type: "tool_use", id: "call_paris", name: "weather", input: { city: "Paris" } },
            { type: "tool_use", id: "call_london", name: "weather", input: { city: "London" } },
          ],
        },
        {
          role: "user",
          content: [
            { type: "tool_result", tool_use_id: "call_paris", content: '{"temperature":22}' },
            { type: "tool_result", tool_use_id: "call_london", content: '{"temperature":18}' },
          ],
        },
      ])
      expect(prepared.body.messages).toHaveLength(3)
    }),
  )

  it.effect("keeps tools and sends tool_choice none", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          tools: [{ name: "lookup", description: "Look things up", inputSchema: { type: "object", properties: {} } }],
          messages: [
            Message.user("What is the weather?"),
            Message.assistant([ToolCallPart.make({ id: "call_1", name: "lookup", input: { query: "weather" } })]),
            Message.tool({ id: "call_1", name: "lookup", result: { forecast: "sunny" } }),
          ],
          toolChoice: "none",
          cache: "none",
        }),
      )

      expect(prepared.body.tools).toEqual([
        {
          name: "lookup",
          description: "Look things up",
          input_schema: { type: "object", properties: {} },
        },
      ])
      expect(prepared.body.tool_choice).toEqual({ type: "none" })
    }),
  )

  // Regression: read tool results must stay structured so base64 media data is
  // not JSON-stringified into `tool_result.content`.
  it.effect("lowers media tool-result content as structured blocks", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.user("Show me the screenshot."),
            Message.assistant([ToolCallPart.make({ id: "call_1", name: "read", input: { filePath: "shot.png" } })]),
            Message.tool({
              id: "call_1",
              name: "read",
              resultType: "content",
              result: [
                { type: "text", text: "Image read successfully" },
                { type: "file", uri: "data:image/png;base64,AAECAw==", mime: "image/png" },
                { type: "file", uri: "data:application/pdf;base64,JVBERi0xLjQ=", mime: "application/pdf" },
              ],
            }),
          ],
          cache: "none",
        }),
      )

      expect(expectToolResult(prepared.body).content).toEqual([
        { type: "text", text: "Image read successfully" },
        { type: "image", source: { type: "base64", media_type: "image/png", data: "AAECAw==" } },
        { type: "document", source: { type: "base64", media_type: "application/pdf", data: "JVBERi0xLjQ=" } },
      ])
    }),
  )

  it.effect("lowers single-image tool-result content as a structured image block", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.assistant([ToolCallPart.make({ id: "call_1", name: "screenshot", input: {} })]),
            Message.tool({
              id: "call_1",
              name: "screenshot",
              resultType: "content",
              result: [{ type: "file", uri: "data:image/jpeg;base64,/9j/AA==", mime: "image/jpeg" }],
            }),
          ],
          cache: "none",
        }),
      )

      expect(expectToolResult(prepared.body).content).toEqual([
        { type: "image", source: { type: "base64", media_type: "image/jpeg", data: "/9j/AA==" } },
      ])
    }),
  )

  it.effect("rejects tool-result media that cannot be lowered", () =>
    Effect.gen(function* () {
      const error = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.assistant([ToolCallPart.make({ id: "call_1", name: "fetch", input: {} })]),
            Message.tool({
              id: "call_1",
              name: "fetch",
              resultType: "content",
              result: [{ type: "file", uri: "data:audio/mpeg;base64,AAECAw==", mime: "audio/mpeg" }],
            }),
          ],
          cache: "none",
        }),
      ).pipe(Effect.flip)

      expect(error.message).toContain("Anthropic Messages does not support media type audio/mpeg")
    }),
  )

  it.effect("lowers per-part Anthropic media options from provider metadata", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          prompt: [
            MediaPart.make(Media.base64("AQID", "image/png"), {
              native: {
                anthropic: { file_id: "file_img", transformations: { oversized_image: "downsize" } },
              },
            }),
            MediaPart.make(Media.url("https://example.com/report.pdf", { mediaType: "application/pdf" }), {
              filename: "report.pdf",
              native: { anthropic: { context: "Q3", citations: { enabled: true } } },
            }),
            MediaPart.make(Media.base64("aGk=", "text/plain"), {
              filename: "notes.txt",
              native: { anthropic: { title: "Notes" } },
            }),
          ],
          cache: "none",
        }),
      )

      expect(prepared.body.messages[0]?.content).toEqual([
        {
          type: "image",
          source: { type: "file", file_id: "file_img" },
          transformations: { oversized_image: "downsize" },
        },
        {
          type: "document",
          source: { type: "url", url: "https://example.com/report.pdf" },
          title: "report.pdf",
          context: "Q3",
          citations: { enabled: true },
        },
        { type: "document", source: { type: "text", media_type: "text/plain", data: "hi" }, title: "Notes" },
      ])
    }),
  )

  it.effect("rejects invalid per-part Anthropic media options", () =>
    Effect.gen(function* () {
      const error = yield* compileRequest(
        ai.request({
          model,
          prompt: [
            MediaPart.make(Media.base64("AQID", "image/png"), {
              native: { anthropic: { transformations: { oversized_image: "shrink" } } },
            }),
          ],
        }),
      ).pipe(Effect.flip)

      expect(error.message).toContain("oversized_image")
    }),
  )

  const video = { type: "video", source: { type: "base64", media_type: "video/mp4", data: "AAECAw==" } }
  const videoFile = { type: "file" as const, uri: "data:video/mp4;base64,AAECAw==", mime: "video/mp4" }
  const customModel = languageModel({
    id: "video-model",
    provider: "custom",
    api: AnthropicMessages.api.with({ baseURL: "https://api.anthropic.com/v1", metadataKey: "anthropic" }),
  })

  it.effect("serializes Messages video inputs", () =>
    Effect.gen(function* () {
      const user = ai.request({
        model: customModel,
        prompt: [
          MediaPart.make(Media.base64("AAECAw==", "video/mp4"), { cache: new CacheHint({ type: "ephemeral" }) }),
          MediaPart.make(Media.ref("custom", "file_clip", "video/mp4")),
        ],
        cache: "none",
      })
      const prompt = yield* compileRequest(user)
      expect(prompt.body.messages).toEqual([
        {
          role: "user",
          content: [
            { ...video, cache_control: { type: "ephemeral" } },
            { type: "video", source: { type: "file", file_id: "file_clip" } },
          ],
        },
      ])

      const nested = yield* compileRequest({
        ...user,
        messages: [
          Message.assistant([ToolCallPart.make({ id: "clip", name: "read", input: {} })]),
          Message.tool({
            id: "clip",
            name: "read",
            resultType: "content",
            result: [videoFile, { type: "file", uri: "storage://clip", mime: "video/mp4" }],
          }),
        ],
      })
      expect(expectToolResult(nested.body).content).toEqual([
        video,
        { type: "video", source: { type: "url", url: "storage://clip" } },
      ])

      const foreign = yield* compileRequest({ ...user, model }).pipe(Effect.flip)
      expect(foreign.message).toContain("got custom:file_clip")

      const native = yield* compileRequest(
        ai.request({
          model: languageModel({
            id: "video-model",
            provider: "anthropic",
            api: AnthropicMessages.api.with({ baseURL: "https://api.anthropic.com/v1", metadataKey: "anthropic" }),
          }),
          prompt: MediaPart.make(Media.base64("AAECAw==", "video/mp4")),
          cache: "none",
        }),
      )
      expect(native.body.messages).toEqual([{ role: "user", content: [video] }])
    }),
  )

  it.effect("moves Meta tool result videos after consecutive results", () =>
    Effect.gen(function* () {
      const meta = ai.request({
        model: Meta.meta({ apiKey: "test" }).model("video-model", { api: "messages" }),
        messages: [
          Message.assistant([
            ToolCallPart.make({ id: "first", name: "read", input: {} }),
            ToolCallPart.make({ id: "second", name: "read", input: {} }),
          ]),
          Message.tool({ id: "first", name: "read", resultType: "content", result: [videoFile] }),
          Message.tool({ id: "second", name: "read", resultType: "content", result: [videoFile] }),
          Message.assistant("Observed."),
        ],
        cache: "none",
      })
      const hoisted = yield* compileRequest(meta)
      expect(hoisted.body.messages).toMatchObject([
        {
          role: "assistant",
          content: [
            { type: "tool_use", id: "first" },
            { type: "tool_use", id: "second" },
          ],
        },
        {
          role: "user",
          content: [
            { type: "tool_result", tool_use_id: "first", content: [] },
            { type: "tool_result", tool_use_id: "second", content: [] },
            video,
            video,
          ],
        },
        { role: "assistant", content: [{ type: "text", text: "Observed." }] },
      ])

      const generic = yield* compileRequest({ ...meta, model: customModel })
      expect(generic.body.messages[1]?.content).toEqual([
        { type: "tool_result", tool_use_id: "first", content: [video] },
        { type: "tool_result", tool_use_id: "second", content: [video] },
      ])
    }),
  )

  it.effect("prepares the composed native continuation request", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        continuationRequest({
          model,
          features: nativeAnthropicMessagesContinuation,
        }),
      )

      expect(prepared.body).toMatchObject({
        system: [{ type: "text", text: "You are concise. Continue from the provided history." }],
        messages: [
          {
            role: "user",
            content: [
              { type: "text", text: "What is shown here?" },
              { type: "image", source: { type: "base64", media_type: "image/png", data: "AAECAw==" } },
            ],
          },
          {
            role: "assistant",
            content: [
              { type: "thinking", thinking: "I inspected the previous turn.", signature: "sig_continuation_1" },
              { type: "text", text: "It shows a small test image." },
            ],
          },
          { role: "user", content: [{ type: "text", text: "Check the weather in Paris before continuing." }] },
          {
            role: "assistant",
            content: [{ type: "tool_use", id: "call_weather_1", name: "get_weather", input: { city: "Paris" } }],
          },
          {
            role: "user",
            content: [{ type: "tool_result", tool_use_id: "call_weather_1", content: '{"temperature":22}' }],
          },
          { role: "assistant", content: [{ type: "text", text: "Paris is 22 degrees." }] },
          { role: "user", content: [{ type: "text", text: "Continue from this conversation in one short sentence." }] },
        ],
      })
      expect(prepared.body.tools).toEqual([expect.objectContaining({ name: "get_weather" })])
    }),
  )

  it.effect("lowers preserved Anthropic reasoning signature metadata", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.assistant([{ type: "reasoning", text: "thinking", native: { anthropic: { signature: "sig_1" } } }]),
          ],
        }),
      )

      expect(prepared.body).toMatchObject({
        messages: [{ role: "assistant", content: [{ type: "thinking", thinking: "thinking", signature: "sig_1" }] }],
      })
    }),
  )

  it.effect("drops unsigned reasoning when signatures are required", () =>
    Effect.gen(function* () {
      const prepared = yield* compileUnsignedReasoning(model)

      expect(prepared.body.messages).toEqual([])
    }),
  )

  it.effect("infers empty-signature compatibility across Kimi providers", () =>
    Effect.gen(function* () {
      const codingApi = AnthropicMessages.api.with({
        baseURL: "https://compatible.test/v1/",
        auth: Auth.header("x-api-key", "test"),
        metadataKey: "anthropic",
      })
      const coding = (provider: string, id: string) => languageModel({ id, provider, api: codingApi })
      const moonshot = languageModel({
        id: "kimi-k2.6",
        provider: "moonshotai",
        api: AnthropicMessages.api.with({
          baseURL: "https://api.moonshot.ai/anthropic",
          auth: Auth.bearer("test"),
          metadataKey: "anthropic",
        }),
      })
      const codingPrepared = yield* compileUnsignedReasoning(coding("kimi-for-coding", "k3"))
      const moonshotPrepared = yield* compileUnsignedReasoning(moonshot)
      const qwenPrepared = yield* compileUnsignedReasoning(coding("opencode", "qwen3.8-flash"))
      const minimaxPrepared = yield* compileUnsignedReasoning(coding("opencode-go", "minimax-m3"))

      for (const prepared of [codingPrepared, moonshotPrepared, qwenPrepared, minimaxPrepared]) {
        expect(prepared.body.messages).toEqual([
          {
            role: "assistant",
            content: [{ type: "thinking", thinking: "unsigned reasoning", signature: "" }],
          },
        ])
      }
    }),
  )

  it.effect("lets an explicit signature requirement override inference", () =>
    Effect.gen(function* () {
      const compatible = languageModel({
        id: "k3",
        provider: "kimi-for-coding",
        api: AnthropicMessages.api.with({
          baseURL: "https://api.kimi.com/coding/v1/",
          auth: Auth.header("x-api-key", "test"),
          metadataKey: "anthropic",
        }),
        compatibility: { requireSignature: true },
      })
      const prepared = yield* compileUnsignedReasoning(compatible)

      expect(prepared.body.messages).toEqual([])
    }),
  )

  it.effect("sends thinking back with the empty signature the endpoint streamed", () =>
    Effect.gen(function* () {
      const glm = languageModel({
        id: "glm-4.6",
        provider: "custom-gateway",
        api: AnthropicMessages.api.with({
          baseURL: "https://gateway.test/v1/",
          auth: Auth.header("x-api-key", "test"),
          metadataKey: "custom-gateway",
        }),
      })
      const streamed = (start: Record<string, string>, signatureDeltas: string[]) =>
        sseEvents(
          { type: "message_start", message: { usage: { input_tokens: 5 } } },
          { type: "content_block_start", index: 0, content_block: { type: "thinking", thinking: "", ...start } },
          { type: "content_block_delta", index: 0, delta: { type: "thinking_delta", thinking: "Reasoning." } },
          ...signatureDeltas.map((signature) => ({
            type: "content_block_delta",
            index: 0,
            delta: { type: "signature_delta", signature },
          })),
          { type: "content_block_stop", index: 0 },
          { type: "message_delta", delta: { stop_reason: "end_turn" }, usage: { output_tokens: 2 } },
          { type: "message_stop" },
        )
      const replay = (body: string, signature: string) =>
        Effect.gen(function* () {
          const response = yield* generateResponse(ai.request({ model: glm, prompt: "Think." })).pipe(
            Effect.provide(fixedResponse(body)),
          )
          expect(response.message.content).toEqual([
            { type: "reasoning", text: "Reasoning.", native: { "custom-gateway": { signature } } },
          ])
          return yield* compileRequest(ai.request({ model: glm, messages: [response.message], cache: "none" }))
        })

      for (const [body, signature] of [
        [streamed({ signature: "" }, []), ""],
        [streamed({}, [""]), ""],
        // A trailing empty delta must not wipe the real signature before it.
        [streamed({ signature: "" }, ["sig_1", ""]), "sig_1"],
      ] as const) {
        expect((yield* replay(body, signature)).body.messages).toEqual([
          { role: "assistant", content: [{ type: "thinking", thinking: "Reasoning.", signature }] },
        ])
      }
      expect((yield* compileUnsignedReasoning(glm)).body.messages).toEqual([])

      const required = yield* compileRequest(
        ai.request({
          model: languageModel({ ...glm, compatibility: { requireSignature: true } }),
          messages: [
            Message.assistant([
              { type: "reasoning", text: "Reasoning.", native: { "custom-gateway": { signature: "" } } },
            ]),
          ],
          cache: "none",
        }),
      )
      expect(required.body.messages).toEqual([])
    }),
  )

  it.effect("round-trips redacted thinking as redacted_thinking blocks", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.assistant([
              { type: "reasoning", text: "", native: { anthropic: { redactedData: "opaque_1" } } },
              { type: "reasoning", text: "visible", native: { anthropic: { signature: "sig_1" } } },
            ]),
          ],
        }),
      )

      expect(prepared.body).toMatchObject({
        messages: [
          {
            role: "assistant",
            content: [
              { type: "redacted_thinking", data: "opaque_1" },
              { type: "thinking", thinking: "visible", signature: "sig_1" },
            ],
          },
        ],
      })
    }),
  )

  it.effect("round-trips compatible provider metadata in its own namespace", () =>
    Effect.gen(function* () {
      const compatible = languageModel({
        id: "custom-model",
        provider: "custom-anthropic",
        api: Api.http({
          name: "messages",
          kind: "language",
          protocol: AnthropicMessages.protocol,
          path: "/messages",
          framing: AnthropicMessages.framing,
        }).with({
          baseURL: "https://compatible.test/v1",
          auth: Auth.header("x-api-key", "test"),
          metadataKey: "custom-anthropic",
        }),
      })
      const result = [
        {
          type: "web_search_result",
          url: "https://example.com",
          citations: [{ type: "web_search_result_location", cited_text: "Example" }],
        },
      ]
      const response = yield* generateResponse(ai.request({ model: compatible, prompt: "Search." })).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              { type: "message_start", message: { usage: { input_tokens: 5, custom_start: true } } },
              { type: "content_block_start", index: 0, content_block: { type: "thinking", thinking: "Thinking." } },
              { type: "content_block_delta", index: 0, delta: { type: "signature_delta", signature: "custom_sig" } },
              { type: "content_block_stop", index: 0 },
              {
                type: "content_block_start",
                index: 1,
                content_block: { type: "redacted_thinking", data: "custom_redacted" },
              },
              { type: "content_block_stop", index: 1 },
              {
                type: "content_block_start",
                index: 2,
                content_block: {
                  type: "server_tool_use",
                  id: "custom_tool",
                  name: "web_search",
                  input: { query: "example" },
                },
              },
              { type: "content_block_stop", index: 2 },
              {
                type: "content_block_start",
                index: 3,
                content_block: { type: "web_search_tool_result", tool_use_id: "custom_tool", content: result },
              },
              { type: "content_block_stop", index: 3 },
              {
                type: "message_delta",
                delta: { stop_reason: "end_turn", stop_sequence: "custom_stop" },
                usage: { output_tokens: 2, custom_terminal: true },
              },
              { type: "message_stop" },
            ),
          ),
        ),
      )

      expect(response.message.content).toMatchObject([
        { type: "reasoning", text: "Thinking.", native: { "custom-anthropic": { signature: "custom_sig" } } },
        { type: "reasoning", text: "", native: { "custom-anthropic": { redactedData: "custom_redacted" } } },
        { type: "tool-call", id: "custom_tool", providerExecuted: true },
        {
          type: "tool-result",
          providerExecuted: true,
          native: { "custom-anthropic": { blockType: "web_search_tool_result", result } },
        },
      ])
      expect(response.usage?.native).toEqual({
        "custom-anthropic": { input_tokens: 5, custom_start: true, output_tokens: 2, custom_terminal: true },
      })
      expect(response.events.at(-1)).toMatchObject({
        native: { "custom-anthropic": { stopSequence: "custom_stop" } },
      })

      const prepared = yield* compileRequest(
        ai.request({ model: compatible, messages: [response.message], cache: "none" }),
      )
      expect(prepared.body.messages).toEqual([
        {
          role: "assistant",
          content: [
            { type: "thinking", thinking: "Thinking.", signature: "custom_sig" },
            { type: "redacted_thinking", data: "custom_redacted" },
            { type: "server_tool_use", id: "custom_tool", name: "web_search", input: { query: "example" } },
            { type: "web_search_tool_result", tool_use_id: "custom_tool", content: result },
          ],
        },
      ])
    }),
  )

  it.effect("defaults omitted server tool result content to null for replay", () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(ai.request({ model, prompt: "Search." })).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              { type: "message_start", message: { usage: { input_tokens: 5 } } },
              {
                type: "content_block_start",
                index: 0,
                content_block: { type: "web_search_tool_result", tool_use_id: "srvtoolu_empty" },
              },
              { type: "content_block_stop", index: 0 },
              { type: "message_delta", delta: { stop_reason: "end_turn" }, usage: { output_tokens: 2 } },
              { type: "message_stop" },
            ),
          ),
        ),
      )

      expect(response.message.content).toMatchObject([
        {
          type: "tool-result",
          id: "srvtoolu_empty",
          name: "web_search",
          result: { type: "json", value: null },
          providerExecuted: true,
          native: { anthropic: { blockType: "web_search_tool_result", result: null } },
        },
      ])

      const prepared = yield* compileRequest(ai.request({ model, messages: [response.message], cache: "none" }))
      expect(prepared.body.messages).toEqual([
        {
          role: "assistant",
          content: [{ type: "web_search_tool_result", tool_use_id: "srvtoolu_empty", content: null }],
        },
      ])
    }),
  )

  it.effect("lowers hosted webSearch, webFetch, and codeExecution tools with options and cache_control", () =>
    Effect.gen(function* () {
      const defaults = yield* compileRequest(
        ai.request({
          model,
          prompt: "Hi",
          tools: [Anthropic.webSearch(), Anthropic.webFetch(), Anthropic.codeExecution()],
          cache: "none",
        }),
      )
      expect(defaults.body.tools).toEqual([
        { type: "web_search_20260318", name: "web_search" },
        { type: "web_fetch_20260318", name: "web_fetch" },
        { type: "code_execution_20260521", name: "code_execution" },
      ])

      const configured = yield* compileRequest(
        ai.request({
          model,
          prompt: "Hi",
          tools: [
            Anthropic.webSearch({
              type: "web_search_20250305",
              maxUses: 3,
              allowedDomains: ["example.com"],
              userLocation: { city: "Austin", region: "TX", country: "US", timezone: "America/Chicago" },
              allowedCallers: ["direct"],
              responseInclusion: "excluded",
            }),
            Anthropic.webFetch({
              type: "web_fetch_20260309",
              maxUses: 2,
              blockedDomains: ["bad.example"],
              citations: { enabled: true },
              maxContentTokens: 4000,
              useCache: false,
              responseInclusion: "full",
              allowedCallers: ["direct"],
            }),
            ToolDefinition.make({
              ...Anthropic.codeExecution({ type: "code_execution_20260120", allowedCallers: ["direct"] }),
              cache: new CacheHint({ type: "ephemeral", ttl: "1h" }),
            }),
          ],
          cache: "none",
        }),
      )
      expect(configured.body.tools).toEqual([
        {
          type: "web_search_20250305",
          name: "web_search",
          max_uses: 3,
          allowed_domains: ["example.com"],
          user_location: {
            type: "approximate",
            city: "Austin",
            region: "TX",
            country: "US",
            timezone: "America/Chicago",
          },
          allowed_callers: ["direct"],
          response_inclusion: "excluded",
        },
        {
          type: "web_fetch_20260309",
          name: "web_fetch",
          max_uses: 2,
          blocked_domains: ["bad.example"],
          citations: { enabled: true },
          max_content_tokens: 4000,
          use_cache: false,
          response_inclusion: "full",
          allowed_callers: ["direct"],
        },
        {
          type: "code_execution_20260120",
          name: "code_execution",
          allowed_callers: ["direct"],
          cache_control: { type: "ephemeral", ttl: "1h" },
        },
      ])
    }),
  )

  it.effect("rejects unrecognized or invalid provider-native tools with InvalidRequest", () =>
    Effect.gen(function* () {
      const badTools = [
        Meta.webSearch(),
        ToolDefinition.make({
          name: "bogus",
          description: "Bogus",
          inputSchema: { type: "object" },
          native: { anthropic: { type: "bogus_20260101", name: "bogus" } },
        }),
        Anthropic.webSearch({ type: "" }),
        Anthropic.webSearch({ maxUses: -1 }),
      ]
      for (const tool of badTools) {
        const error = yield* compileRequest(ai.request({ model, prompt: "Hi", tools: [tool] })).pipe(Effect.flip)
        expect(error).toBeInstanceOf(AIError)
        expect(error.reason._tag).toBe("InvalidRequest")
      }
    }),
  )

  it.effect("decodes and replays bash and text_editor code execution results and server tool caller", () =>
    Effect.gen(function* () {
      const bashResult = {
        type: "bash_code_execution_result",
        stdout: "42\n",
        stderr: "",
        return_code: 0,
        content: [],
      }
      const editorError = {
        type: "text_editor_code_execution_tool_result_error",
        error_code: "file_not_found",
        error_message: null,
      }
      const nestedCaller = { type: "code_execution_20260120", tool_id: "srv_ce" }
      const searchResult = [{ type: "web_search_result", url: "https://example.com", title: "Example" }]
      const response = yield* generateResponse(ai.request({ model, prompt: "Run." })).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              { type: "message_start", message: { usage: { input_tokens: 5 } } },
              {
                type: "content_block_start",
                index: 0,
                content_block: {
                  type: "server_tool_use",
                  id: "srv_bash",
                  name: "bash_code_execution",
                  input: { command: "echo 42" },
                  caller: { type: "direct" },
                },
              },
              { type: "content_block_stop", index: 0 },
              {
                type: "content_block_start",
                index: 1,
                content_block: {
                  type: "bash_code_execution_tool_result",
                  tool_use_id: "srv_bash",
                  content: bashResult,
                },
              },
              { type: "content_block_stop", index: 1 },
              {
                type: "content_block_start",
                index: 2,
                content_block: {
                  type: "server_tool_use",
                  id: "srv_edit",
                  name: "text_editor_code_execution",
                  input: { command: "view", path: "/tmp/missing" },
                },
              },
              { type: "content_block_stop", index: 2 },
              {
                type: "content_block_start",
                index: 3,
                content_block: {
                  type: "text_editor_code_execution_tool_result",
                  tool_use_id: "srv_edit",
                  content: editorError,
                },
              },
              { type: "content_block_stop", index: 3 },
              {
                type: "content_block_start",
                index: 4,
                content_block: {
                  type: "server_tool_use",
                  id: "srv_ws",
                  name: "web_search",
                  input: { query: "example" },
                  caller: nestedCaller,
                },
              },
              { type: "content_block_stop", index: 4 },
              {
                type: "content_block_start",
                index: 5,
                content_block: {
                  type: "web_search_tool_result",
                  tool_use_id: "srv_ws",
                  caller: nestedCaller,
                  content: searchResult,
                },
              },
              { type: "content_block_stop", index: 5 },
              { type: "message_delta", delta: { stop_reason: "end_turn" }, usage: { output_tokens: 10 } },
              { type: "message_stop" },
            ),
          ),
        ),
      )

      expect(response.message.content).toMatchObject([
        { type: "tool-call", id: "srv_bash", name: "bash_code_execution", providerExecuted: true },
        {
          type: "tool-result",
          id: "srv_bash",
          name: "bash_code_execution",
          result: { type: "json", value: bashResult },
          providerExecuted: true,
        },
        { type: "tool-call", id: "srv_edit", name: "text_editor_code_execution", providerExecuted: true },
        {
          type: "tool-result",
          id: "srv_edit",
          name: "text_editor_code_execution",
          result: { type: "error", value: editorError },
          providerExecuted: true,
        },
        {
          type: "tool-call",
          id: "srv_ws",
          name: "web_search",
          providerExecuted: true,
          native: { anthropic: { caller: nestedCaller } },
        },
        {
          type: "tool-result",
          id: "srv_ws",
          name: "web_search",
          providerExecuted: true,
          native: { anthropic: { blockType: "web_search_tool_result", result: searchResult, caller: nestedCaller } },
        },
      ])

      const prepared = yield* compileRequest(ai.request({ model, messages: [response.message], cache: "none" }))
      expect(prepared.body.messages).toEqual([
        {
          role: "assistant",
          content: [
            {
              type: "server_tool_use",
              id: "srv_bash",
              name: "bash_code_execution",
              input: { command: "echo 42" },
              caller: { type: "direct" },
            },
            { type: "bash_code_execution_tool_result", tool_use_id: "srv_bash", content: bashResult },
            {
              type: "server_tool_use",
              id: "srv_edit",
              name: "text_editor_code_execution",
              input: { command: "view", path: "/tmp/missing" },
            },
            { type: "text_editor_code_execution_tool_result", tool_use_id: "srv_edit", content: editorError },
            {
              type: "server_tool_use",
              id: "srv_ws",
              name: "web_search",
              input: { query: "example" },
              caller: nestedCaller,
            },
            {
              type: "web_search_tool_result",
              tool_use_id: "srv_ws",
              content: searchResult,
              caller: nestedCaller,
            },
          ],
        },
      ])
    }),
  )

  it.effect("preserves a reasoning signature when message_stop closes the block", () =>
    Effect.gen(function* () {
      const compatible = languageModel({
        id: "custom-model",
        provider: "custom-anthropic",
        api: Api.http({
          name: "messages",
          kind: "language",
          protocol: AnthropicMessages.protocol,
          path: "/messages",
          framing: AnthropicMessages.framing,
        }).with({
          baseURL: "https://compatible.test/v1",
          auth: Auth.header("x-api-key", "test"),
          metadataKey: "custom-anthropic",
        }),
      })
      const body = sseEvents(
        { type: "message_start", message: { usage: { input_tokens: 5 } } },
        {
          type: "content_block_start",
          index: 0,
          content_block: { type: "thinking", thinking: "", signature: "" },
        },
        { type: "content_block_delta", index: 0, delta: { type: "thinking_delta", thinking: "Reasoning." } },
        { type: "content_block_delta", index: 0, delta: { type: "signature_delta", signature: "sig_1" } },
        { type: "message_delta", delta: { stop_reason: "end_turn" }, usage: { output_tokens: 2 } },
        { type: "message_stop" },
      )
      const response = yield* generateResponse(ai.request({ model: compatible, prompt: "Think." })).pipe(
        Effect.provide(fixedResponse(body)),
      )

      const reasoningEnds = response.events.filter((event) => event.type === "reasoning-end")
      expect(reasoningEnds).toHaveLength(1)
      expect(reasoningEnds[0]).toMatchObject({
        native: { "custom-anthropic": { signature: "sig_1" } },
      })
      expect(response.message.content).toEqual([
        {
          type: "reasoning",
          text: "Reasoning.",
          native: { "custom-anthropic": { signature: "sig_1" } },
        },
      ])

      const prepared = yield* compileRequest(
        ai.request({ model: compatible, messages: [response.message], cache: "none" }),
      )
      expect(prepared.body.messages).toEqual([
        { role: "assistant", content: [{ type: "thinking", thinking: "Reasoning.", signature: "sig_1" }] },
      ])
    }),
  )

  it.effect("parses text, reasoning, and usage stream fixtures", () =>
    Effect.gen(function* () {
      const body = sseEvents(
        { type: "message_start", message: { usage: { input_tokens: 5, cache_read_input_tokens: 1 } } },
        { type: "content_block_start", index: 0, content_block: { type: "text", text: "" } },
        { type: "content_block_delta", index: 0, delta: { type: "text_delta", text: "Hello" } },
        { type: "content_block_delta", index: 0, delta: { type: "text_delta", text: "!" } },
        { type: "content_block_stop", index: 0 },
        { type: "content_block_start", index: 1, content_block: { type: "thinking", thinking: "" } },
        { type: "content_block_delta", index: 1, delta: { type: "thinking_delta", thinking: "thinking" } },
        { type: "content_block_delta", index: 1, delta: { type: "signature_delta", signature: "sig_1" } },
        { type: "content_block_stop", index: 1 },
        {
          type: "message_delta",
          delta: { stop_reason: "end_turn", stop_sequence: "\n\nHuman:" },
          usage: { output_tokens: 2 },
        },
        { type: "message_stop" },
      )
      const response = yield* generateResponse(request).pipe(Effect.provide(fixedResponse(body)))

      expect(response.text).toBe("Hello!")
      expect(response.reasoning).toBe("thinking")
      expect(response.usage).toMatchObject({
        inputTokens: 6,
        outputTokens: 2,
        nonCachedInputTokens: 5,
        cacheReadInputTokens: 1,
        totalTokens: 8,
      })
      expect(response.events.find((event) => event.type === "reasoning-end")).toMatchObject({
        native: { anthropic: { signature: "sig_1" } },
      })
      expect(response.events.filter((event) => event.type === "reasoning-end")).toHaveLength(1)
      expect(response.events.find((event) => event.type === "reasoning-delta" && event.text === "")).toBeUndefined()
      expect(response.message.content).toEqual([
        { type: "text", text: "Hello!" },
        { type: "reasoning", text: "thinking", native: { anthropic: { signature: "sig_1" } } },
      ])
      expect(response.events.at(-1)).toMatchObject({
        type: "finish",
        reason: "stop",
        raw: "end_turn",
        native: { anthropic: { stopSequence: "\n\nHuman:" } },
      })
    }),
  )

  it.effect("reports the cost the endpoint billed", () =>
    Effect.gen(function* () {
      const response = yield* ai.generate(request).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              { type: "message_start", message: { usage: { input_tokens: 5 } } },
              {
                type: "message_delta",
                delta: { stop_reason: "end_turn" },
                usage: { output_tokens: 2, cost: 0, opencode: { allowance: 0.0042 } },
              },
              { type: "message_stop" },
            ),
          ),
        ),
      )

      expect(response.usage).toMatchObject({ inputTokens: 5, outputTokens: 2, cost: { usd: 0, source: "provider" } })
    }),
  )

  it.effect("converts the GitHub Copilot billing on the message delta to USD", () =>
    Effect.gen(function* () {
      const response = yield* ai.generate(request).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              { type: "message_start", message: { usage: { input_tokens: 5 } } },
              {
                type: "message_delta",
                delta: { stop_reason: "end_turn" },
                usage: { output_tokens: 2 },
                copilot_usage: { total_nano_aiu: 4_473_525_000 },
              },
              { type: "message_stop" },
            ),
          ),
        ),
      )

      expect(response.usage).toMatchObject({
        inputTokens: 5,
        outputTokens: 2,
        cost: { usd: 0.04473525, source: "provider" },
      })
    }),
  )

  it.effect("preserves terminal state across usage-only message deltas", () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(request).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              { type: "message_start", message: { usage: { input_tokens: 5 } } },
              {
                type: "message_delta",
                delta: { stop_reason: "end_turn", stop_sequence: "X" },
                usage: { output_tokens: 8 },
              },
              { type: "message_delta", delta: {}, usage: { output_tokens: 10 } },
              { type: "message_stop" },
            ),
          ),
        ),
      )

      expect(response.usage).toMatchObject({ inputTokens: 5, outputTokens: 10, totalTokens: 15 })
      expect(response.finish).toEqual({ reason: "stop", raw: "end_turn" })
      expect(response.events.at(-1)).toMatchObject({
        type: "finish",
        reason: "stop",
        raw: "end_turn",
        usage: { inputTokens: 5, outputTokens: 10, totalTokens: 15 },
        native: { anthropic: { stopSequence: "X" } },
      })
    }),
  )

  it.effect("requires message_stop before completing a streamed message", () =>
    Effect.gen(function* () {
      const error = yield* ai
        .generate(request)
        .pipe(
          Effect.provide(
            fixedResponse(
              sseEvents(
                { type: "message_start", message: { usage: { input_tokens: 5 } } },
                { type: "content_block_start", index: 0, content_block: { type: "text", text: "" } },
                { type: "content_block_delta", index: 0, delta: { type: "text_delta", text: "Hello" } },
                { type: "content_block_stop", index: 0 },
                { type: "message_delta", delta: { stop_reason: "end_turn" }, usage: { output_tokens: 1 } },
              ),
            ),
          ),
          Effect.flip,
        )

      expect(error).toMatchObject({
        reason: { _tag: "Provider", problem: "incomplete-stream" },
        message: "The provider response ended unexpectedly.",
      })
    }),
  )

  it.effect("ignores unknown named SSE events", () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(request).pipe(
        Effect.provide(
          fixedResponse(
            sseRaw(
              sseNamedEvent("message_start", {
                type: "message_start",
                message: { usage: { input_tokens: 5 } },
              }),
              sseNamedEvent("proxy.stats", "not json"),
              sseNamedEvent("content_block_start", {
                type: "content_block_start",
                index: 0,
                content_block: { type: "text", text: "" },
              }),
              sseNamedEvent("content_block_delta", {
                type: "content_block_delta",
                index: 0,
                delta: { type: "text_delta", text: "Hello" },
              }),
              sseNamedEvent("content_block_stop", { type: "content_block_stop", index: 0 }),
              sseNamedEvent("message_delta", {
                type: "message_delta",
                delta: { stop_reason: "end_turn" },
                usage: { output_tokens: 1 },
              }),
              sseNamedEvent("message_stop", { type: "message_stop" }),
              sseNamedEvent("proxy.done", "still not json"),
            ),
          ),
        ),
      )

      expect(response.message.content).toEqual([{ type: "text", text: "Hello" }])
      expect(response.finish).toEqual({ reason: "stop", raw: "end_turn" })
    }),
  )

  it.effect("ignores unknown content block and delta variants", () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(request).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              { type: "message_start", message: { usage: { input_tokens: 5 } } },
              { type: "future_event", content_block: 42, delta: 42 },
              { type: "content_block_start", index: 0, content_block: { type: "future_block", text: 42 } },
              { type: "content_block_delta", index: 0, delta: { text: "ignored" } },
              { type: "content_block_delta", index: 0, delta: { type: "future_delta", text: 42 } },
              { type: "content_block_delta", index: 0, delta: { type: "text_delta", text: "hidden" } },
              { type: "content_block_delta", index: 0, delta: { type: "thinking_delta", thinking: "hidden" } },
              { type: "content_block_delta", index: 0, delta: { type: "signature_delta", signature: "hidden" } },
              { type: "content_block_stop", index: 0 },
              { type: "content_block_start", index: 1, content_block: { type: "text", text: "" } },
              { type: "content_block_delta", index: 1, delta: { type: "text_delta", text: "Hello" } },
              { type: "content_block_stop", index: 1 },
              { type: "message_delta", delta: { stop_reason: "end_turn" }, usage: { output_tokens: 1 } },
              { type: "message_stop" },
            ),
          ),
        ),
      )

      expect(response.message.content).toEqual([{ type: "text", text: "Hello" }])
      expect(response.finish).toEqual({ reason: "stop", raw: "end_turn" })
    }),
  )

  it.effect("rejects malformed recognized content block variants", () =>
    Effect.gen(function* () {
      const error = yield* ai
        .generate(request)
        .pipe(
          Effect.provide(
            fixedResponse(
              sseEvents(
                { type: "message_start", message: { usage: { input_tokens: 5 } } },
                { type: "content_block_start", index: 0, content_block: { type: "text", text: 42 } },
              ),
            ),
          ),
          Effect.flip,
        )

      expect(error).toMatchObject({
        reason: { _tag: "InvalidOutput" },
        message: "Invalid anthropic/messages stream event",
      })
    }),
  )

  it.effect("rejects malformed recognized content delta variants", () =>
    Effect.gen(function* () {
      const error = yield* ai
        .generate(request)
        .pipe(
          Effect.provide(
            fixedResponse(
              sseEvents(
                { type: "message_start", message: { usage: { input_tokens: 5 } } },
                { type: "content_block_start", index: 0, content_block: { type: "text", text: "" } },
                { type: "content_block_delta", index: 0, delta: { type: "text_delta", text: 42 } },
              ),
            ),
          ),
          Effect.flip,
        )

      expect(error).toMatchObject({
        reason: { _tag: "InvalidOutput" },
        message: "Invalid anthropic/messages stream event",
      })
    }),
  )

  it.effect("rejects malformed payloads on unrelated stream events", () =>
    Effect.gen(function* () {
      const events = [
        { type: "message_start", message: { usage: { input_tokens: 1 } }, delta: 42 },
        { type: "content_block_start", index: 0 },
        { type: "content_block_delta", index: 0 },
        { type: "content_block_stop", index: 0, content_block: { type: "text", text: 42 } },
        { type: "message_delta" },
        { type: "message_delta", delta: { stop_reason: 42 } },
        { type: "message_stop", delta: { text: 42 } },
        { type: "error", error: { type: "overloaded_error", message: "busy" }, content_block: 42 },
      ]

      yield* Effect.forEach(events, (event) =>
        Effect.gen(function* () {
          const error = yield* ai.generate(request).pipe(Effect.provide(fixedResponse(sseEvents(event))), Effect.flip)

          expect(error).toMatchObject({
            reason: { _tag: "InvalidOutput" },
            message: "Invalid anthropic/messages stream event",
          })
        }),
      )
    }),
  )

  it.effect("rejects malformed recognized SSE events", () =>
    Effect.gen(function* () {
      const error = yield* ai
        .generate(request)
        .pipe(Effect.provide(fixedResponse(sseRaw(sseNamedEvent("message_start", "[DONE]")))), Effect.flip)

      expect(error).toMatchObject({
        reason: { _tag: "InvalidOutput" },
        message: "Invalid anthropic/messages stream event",
      })
    }),
  )

  it.effect("maps nullable input tokens and preserves unknown Anthropic usage fields", () =>
    Effect.gen(function* () {
      const response = yield* ai.generate(request).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              {
                type: "message_start",
                message: {
                  usage: {
                    input_tokens: 5,
                    cache_read_input_tokens: 2,
                    service_tier: "standard",
                    cache_creation: { ephemeral_5m_input_tokens: 1 },
                    server_tool_use: { web_search_requests: 1, start_counter: 2 },
                    output_tokens_details: { thinking_tokens: 3, start_detail: "preserved" },
                  },
                },
              },
              {
                type: "message_delta",
                delta: { stop_reason: "end_turn" },
                usage: {
                  input_tokens: null,
                  output_tokens: 8,
                  server_tool_use: { web_search_requests: 2, terminal_counter: 3 },
                  output_tokens_details: { terminal_detail: "preserved" },
                  future_terminal: { requests: 4 },
                },
              },
              { type: "message_stop" },
            ),
          ),
        ),
      )

      expect(response.usage).toMatchObject({
        inputTokens: 7,
        outputTokens: 8,
        reasoningTokens: 3,
        totalTokens: 15,
        webSearches: 2,
        native: {
          anthropic: {
            input_tokens: null,
            cache_read_input_tokens: 2,
            service_tier: "standard",
            cache_creation: { ephemeral_5m_input_tokens: 1 },
            server_tool_use: { web_search_requests: 2, start_counter: 2, terminal_counter: 3 },
            output_tokens: 8,
            output_tokens_details: {
              thinking_tokens: 3,
              start_detail: "preserved",
              terminal_detail: "preserved",
            },
            future_terminal: { requests: 4 },
          },
        },
      })
    }),
  )

  it.effect("preserves webSearches from message_start when omitted on message_delta", () =>
    Effect.gen(function* () {
      const response = yield* ai.generate(request).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              {
                type: "message_start",
                message: { usage: { input_tokens: 5, server_tool_use: { web_search_requests: 3 } } },
              },
              {
                type: "message_delta",
                delta: { stop_reason: "end_turn" },
                usage: { output_tokens: 8 },
              },
              { type: "message_stop" },
            ),
          ),
        ),
      )

      expect(response.usage?.webSearches).toBe(3)
    }),
  )

  it.effect("round-trips omitted thinking carried only by a signature delta", () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(request).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              { type: "message_start", message: { usage: { input_tokens: 5 } } },
              {
                type: "content_block_start",
                index: 0,
                content_block: { type: "thinking", thinking: "", signature: "" },
              },
              { type: "content_block_delta", index: 0, delta: { type: "signature_delta", signature: "sig_1" } },
              { type: "content_block_stop", index: 0 },
              { type: "message_delta", delta: { stop_reason: "end_turn" }, usage: { output_tokens: 1 } },
              { type: "message_stop" },
            ),
          ),
        ),
      )

      expect(response.message.content).toEqual([
        { type: "reasoning", text: "", native: { anthropic: { signature: "sig_1" } } },
      ])

      const prepared = yield* compileRequest(ai.request({ model, messages: [response.message], cache: "none" }))
      expect(prepared.body.messages).toEqual([
        { role: "assistant", content: [{ type: "thinking", thinking: "", signature: "sig_1" }] },
      ])
    }),
  )

  it.effect("retains a thinking signature supplied in content_block_start", () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(request).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              { type: "message_start", message: { usage: { input_tokens: 5 } } },
              {
                type: "content_block_start",
                index: 0,
                content_block: { type: "thinking", thinking: "", signature: "sig_1" },
              },
              { type: "content_block_stop", index: 0 },
              { type: "message_delta", delta: { stop_reason: "end_turn" }, usage: { output_tokens: 1 } },
              { type: "message_stop" },
            ),
          ),
        ),
      )

      expect(response.message.content).toEqual([
        { type: "reasoning", text: "", native: { anthropic: { signature: "sig_1" } } },
      ])
      expect(response.events.find((event) => event.type === "reasoning-end")).toMatchObject({
        native: { anthropic: { signature: "sig_1" } },
      })
    }),
  )

  it.effect("retains complete tool input from content_block_start", () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(request).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              { type: "message_start", message: { usage: { input_tokens: 5 } } },
              {
                type: "content_block_start",
                index: 0,
                content_block: { type: "tool_use", id: "call_1", name: "lookup", input: { query: "weather" } },
              },
              { type: "content_block_stop", index: 0 },
              { type: "message_delta", delta: { stop_reason: "tool_use" }, usage: { output_tokens: 1 } },
              { type: "message_stop" },
            ),
          ),
        ),
      )

      expect(response.toolCalls).toMatchObject([{ id: "call_1", name: "lookup", input: { query: "weather" } }])
    }),
  )

  it.effect("retains empty text blocks", () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(request).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              { type: "message_start", message: { usage: { input_tokens: 5 } } },
              { type: "content_block_start", index: 0, content_block: { type: "text", text: "" } },
              { type: "content_block_stop", index: 0 },
              { type: "message_delta", delta: { stop_reason: "end_turn" }, usage: { output_tokens: 1 } },
              { type: "message_stop" },
            ),
          ),
        ),
      )

      expect(response.message.content).toEqual([{ type: "text", text: "" }])
    }),
  )

  it.effect("parses redacted thinking into empty reasoning with redactedData metadata", () =>
    Effect.gen(function* () {
      const body = sseEvents(
        { type: "message_start", message: { usage: { input_tokens: 5 } } },
        { type: "content_block_start", index: 0, content_block: { type: "redacted_thinking", data: "opaque_1" } },
        { type: "content_block_stop", index: 0 },
        { type: "content_block_start", index: 1, content_block: { type: "text", text: "" } },
        { type: "content_block_delta", index: 1, delta: { type: "text_delta", text: "Hello" } },
        { type: "content_block_stop", index: 1 },
        { type: "message_delta", delta: { stop_reason: "end_turn" }, usage: { output_tokens: 2 } },
        { type: "message_stop" },
      )
      const response = yield* generateResponse(request).pipe(Effect.provide(fixedResponse(body)))

      expect(response.events.find((event) => event.type === "reasoning-start")).toMatchObject({
        native: { anthropic: { redactedData: "opaque_1" } },
      })
      expect(response.message.content).toEqual([
        { type: "reasoning", text: "", native: { anthropic: { redactedData: "opaque_1" } } },
        { type: "text", text: "Hello" },
      ])
    }),
  )

  it.effect("round-trips streamed redacted thinking with tool use into a continuation request", () =>
    Effect.gen(function* () {
      // Anthropic types `redacted_thinking.data` as an opaque string. Its
      // contents are provider-owned and must be replayed without inspection.
      const redactedData = "cmVkYWN0ZWQtdGhpbmtpbmc="
      const response = yield* generateResponse({
        ...request,
        tools: [ToolDefinition.make({ name: "lookup", description: "Lookup data", inputSchema: { type: "object" } })],
      }).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              { type: "message_start", message: { usage: { input_tokens: 5 } } },
              {
                type: "content_block_start",
                index: 0,
                content_block: { type: "redacted_thinking", data: redactedData },
              },
              { type: "content_block_stop", index: 0 },
              {
                type: "content_block_start",
                index: 1,
                content_block: { type: "tool_use", id: "call_1", name: "lookup" },
              },
              {
                type: "content_block_delta",
                index: 1,
                delta: { type: "input_json_delta", partial_json: '{"query":"weather"}' },
              },
              { type: "content_block_stop", index: 1 },
              { type: "message_delta", delta: { stop_reason: "tool_use" }, usage: { output_tokens: 1 } },
              { type: "message_stop" },
            ),
          ),
        ),
      )
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.user("Say hello."),
            response.message,
            Message.tool({ id: "call_1", name: "lookup", result: "sunny", resultType: "text" }),
          ],
          tools: [ToolDefinition.make({ name: "lookup", description: "Lookup data", inputSchema: { type: "object" } })],
          cache: "none",
        }),
      )

      expect(prepared.body.messages).toEqual([
        { role: "user", content: [{ type: "text", text: "Say hello." }] },
        {
          role: "assistant",
          content: [
            { type: "redacted_thinking", data: redactedData },
            { type: "tool_use", id: "call_1", name: "lookup", input: { query: "weather" } },
          ],
        },
        {
          role: "user",
          content: [
            {
              type: "tool_result",
              tool_use_id: "call_1",
              content: "sunny",
              is_error: undefined,
              cache_control: undefined,
            },
          ],
        },
      ])
    }),
  )

  it.effect("maps context-window truncation to length", () =>
    Effect.gen(function* () {
      const response = yield* ai.generate(request).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              { type: "message_start", message: { usage: { input_tokens: 5 } } },
              {
                type: "message_delta",
                delta: { stop_reason: "model_context_window_exceeded" },
                usage: { output_tokens: 1 },
              },
              { type: "message_stop" },
            ),
          ),
        ),
      )

      expect(response.finish).toEqual({ reason: "length", raw: "model_context_window_exceeded" })
    }),
  )

  it.effect("preserves pause_turn while normalizing it to stop", () =>
    Effect.gen(function* () {
      const response = yield* ai
        .generate(request)
        .pipe(
          Effect.provide(
            fixedResponse(
              sseEvents(
                { type: "message_start", message: { usage: { input_tokens: 5 } } },
                { type: "message_delta", delta: { stop_reason: "pause_turn" }, usage: { output_tokens: 1 } },
                { type: "message_stop" },
              ),
            ),
          ),
        )

      expect(response.finish).toEqual({ reason: "stop", raw: "pause_turn" })
    }),
  )

  it.effect("carries a refusal's explanation and category as the content-filter finish detail", () =>
    Effect.gen(function* () {
      const refusal = (stop_details: unknown) =>
        ai.generate(request).pipe(
          Effect.provide(
            fixedResponse(
              sseEvents(
                { type: "message_start", message: { usage: { input_tokens: 5 } } },
                {
                  type: "message_delta",
                  delta: { stop_reason: "refusal", stop_details },
                  usage: { output_tokens: 0 },
                },
                { type: "message_stop" },
              ),
            ),
          ),
        )

      expect(
        (yield* refusal({
          type: "refusal",
          category: "cyber",
          explanation: "This request was declined because it could enable cyber harm.",
        })).finish,
      ).toEqual({
        reason: "content-filter",
        raw: "refusal",
        detail: "This request was declined because it could enable cyber harm. (cyber)",
      })
      expect((yield* refusal({ type: "refusal", category: "cyber", explanation: null })).finish).toEqual({
        reason: "content-filter",
        raw: "refusal",
        detail: "cyber",
      })
      expect((yield* refusal({ type: "refusal", category: null, explanation: null })).finish).toEqual({
        reason: "content-filter",
        raw: "refusal",
      })
    }),
  )

  it.effect(
    "fails with a retryable provider error on schema_enforcement_failed without finalizing open tool calls",
    () =>
      Effect.gen(function* () {
        const body = sseEvents(
          { type: "message_start", message: { usage: { input_tokens: 5 } } },
          {
            type: "content_block_start",
            index: 0,
            content_block: { type: "tool_use", id: "call_open", name: "lookup", input: {} },
          },
          { type: "message_delta", delta: { stop_reason: "schema_enforcement_failed" }, usage: { output_tokens: 2 } },
          { type: "message_stop" },
        )
        const seen: Array<string> = []
        const failure = yield* ai.stream(request).pipe(
          Stream.tap((event) => Effect.sync(() => seen.push(event.type))),
          Stream.runDrain,
          Effect.provide(fixedResponse(body)),
          Effect.flip,
        )

        expect(failure).toBeInstanceOf(AIError)
        expect(failure.isRetryable).toBe(true)
        expect(failure.reason).toMatchObject({
          _tag: "Provider",
          problem: "incomplete-stream",
          code: "schema_enforcement_failed",
        })
        expect(seen).not.toContain("tool-call")
        expect(seen).not.toContain("tool-input-error")
      }),
  )

  it.effect("assembles streamed tool call input", () =>
    Effect.gen(function* () {
      const body = sseEvents(
        { type: "message_start", message: { usage: { input_tokens: 5 } } },
        { type: "content_block_start", index: 0, content_block: { type: "tool_use", id: "call_1", name: "lookup" } },
        { type: "content_block_delta", index: 0, delta: { type: "input_json_delta", partial_json: '{"query"' } },
        { type: "content_block_delta", index: 0, delta: { type: "input_json_delta", partial_json: ':"weather"}' } },
        { type: "content_block_stop", index: 0 },
        { type: "message_delta", delta: { stop_reason: "tool_use" }, usage: { output_tokens: 1 } },
        { type: "message_stop" },
      )
      const response = yield* generateResponse({
        ...request,
        tools: [ToolDefinition.make({ name: "lookup", description: "Lookup data", inputSchema: { type: "object" } })],
      }).pipe(Effect.provide(fixedResponse(body)))
      const usage = new Usage({
        inputTokens: 5,
        outputTokens: 1,
        nonCachedInputTokens: 5,
        cacheReadInputTokens: undefined,
        cacheWriteInputTokens: undefined,
        totalTokens: 6,
        native: { anthropic: { input_tokens: 5, output_tokens: 1 } },
      })

      expect(response.toolCalls).toEqual([
        {
          type: "tool-call",
          id: "call_1",
          name: "lookup",
          input: { query: "weather" },
          providerExecuted: undefined,
          native: undefined,
        },
      ])
      expect(response.events).toEqual([
        { type: "tool-input-start", id: "call_1", name: "lookup" },
        { type: "tool-input-delta", id: "call_1", name: "lookup", text: '{"query"' },
        {
          type: "tool-input-delta",
          id: "call_1",
          name: "lookup",
          text: ':"weather"}',
        },
        { type: "tool-input-end", id: "call_1", name: "lookup", native: undefined },
        {
          type: "tool-call",
          id: "call_1",
          name: "lookup",
          input: { query: "weather" },
          providerExecuted: undefined,
          native: undefined,
        },
        {
          type: "finish",
          reason: "tool-calls",
          raw: "tool_use",
          native: undefined,
          usage,
        },
      ])
    }),
  )

  it.effect("ignores tool input deltas without a matching tool start", () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(request).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              { type: "message_start", message: { usage: { input_tokens: 5 } } },
              { type: "content_block_start", index: 0, content_block: { type: "text", text: "" } },
              { type: "content_block_delta", index: 0, delta: { type: "text_delta", text: "Hello" } },
              {
                type: "content_block_delta",
                index: 1,
                delta: { type: "input_json_delta", partial_json: '{"query":"orphaned"}' },
              },
              { type: "content_block_stop", index: 0 },
              { type: "message_delta", delta: { stop_reason: "end_turn" }, usage: { output_tokens: 1 } },
              { type: "message_stop" },
            ),
          ),
        ),
      )

      expect(response.text).toBe("Hello")
      expect(response.toolCalls).toEqual([])
      expect(response.finish).toEqual({ reason: "stop", raw: "end_turn" })
    }),
  )

  it.effect("discards unclosed tool calls at message_stop", () =>
    Effect.gen(function* () {
      for (const [stopReason, reason, partialJson] of [
        ["tool_use", "tool-calls", '{"query":"weather"}'],
        ["max_tokens", "length", '{"query":"wea'],
        ["refusal", "content-filter", ""],
      ] as const) {
        const response = yield* generateResponse(request).pipe(
          Effect.provide(
            fixedResponse(
              sseEvents(
                { type: "message_start", message: { usage: { input_tokens: 5 } } },
                {
                  type: "content_block_start",
                  index: 0,
                  content_block: { type: "tool_use", id: "call_1", name: "lookup" },
                },
                ...(partialJson
                  ? [
                      {
                        type: "content_block_delta",
                        index: 0,
                        delta: { type: "input_json_delta", partial_json: partialJson },
                      },
                    ]
                  : []),
                { type: "message_delta", delta: { stop_reason: stopReason }, usage: { output_tokens: 1 } },
                { type: "message_stop" },
              ),
            ),
          ),
        )

        expect(response.toolCalls).toEqual([])
        expect(
          response.events.some(
            (event) =>
              event.type === "tool-input-end" || event.type === "tool-call" || event.type === "tool-input-error",
          ),
        ).toBe(false)
        expect(response.finish).toEqual({ reason, raw: stopReason })
      }
    }),
  )

  it.effect("assembles and persists multiple tool calls from one Anthropic response", () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(request).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              { type: "message_start", message: { usage: { input_tokens: 5 } } },
              {
                type: "content_block_start",
                index: 0,
                content_block: { type: "tool_use", id: "call_paris", name: "weather", input: {} },
              },
              {
                type: "content_block_delta",
                index: 0,
                delta: { type: "input_json_delta", partial_json: '{"city":"Paris"}' },
              },
              { type: "content_block_stop", index: 0 },
              {
                type: "content_block_start",
                index: 1,
                content_block: { type: "tool_use", id: "call_london", name: "weather", input: {} },
              },
              {
                type: "content_block_delta",
                index: 1,
                delta: { type: "input_json_delta", partial_json: '{"city":"London"}' },
              },
              { type: "content_block_stop", index: 1 },
              { type: "message_delta", delta: { stop_reason: "tool_use" }, usage: { output_tokens: 2 } },
              { type: "message_stop" },
            ),
          ),
        ),
      )

      expect(response.toolCalls).toMatchObject([
        { id: "call_paris", name: "weather", input: { city: "Paris" } },
        { id: "call_london", name: "weather", input: { city: "London" } },
      ])
      expect(response.message.content).toMatchObject([
        { type: "tool-call", id: "call_paris", name: "weather", input: { city: "Paris" } },
        { type: "tool-call", id: "call_london", name: "weather", input: { city: "London" } },
      ])
      expect(response.finish).toEqual({ reason: "tool-calls", raw: "tool_use" })
    }),
  )

  it.effect("drops a closed tool_use call when the reply ends in refusal, max_tokens, pause_turn, or fallback", () =>
    Effect.gen(function* () {
      for (const [stopReason, expectedReason] of [
        ["refusal", "content-filter"],
        ["max_tokens", "length"],
        ["pause_turn", "stop"],
      ] as const) {
        const body = sseEvents(
          { type: "message_start", message: { usage: { input_tokens: 5 } } },
          { type: "content_block_start", index: 0, content_block: { type: "tool_use", id: "call_1", name: "shell" } },
          {
            type: "content_block_delta",
            index: 0,
            delta: { type: "input_json_delta", partial_json: '{"command":"cat some/dir/permiss"}' },
          },
          { type: "content_block_stop", index: 0 },
          { type: "message_delta", delta: { stop_reason: stopReason }, usage: { output_tokens: 2 } },
          { type: "message_stop" },
        )
        const response = yield* generateResponse(request).pipe(Effect.provide(fixedResponse(body)))

        expect(response.toolCalls).toEqual([])
        expect(response.events.some((event) => event.type === "tool-input-end" && event.id === "call_1")).toBe(true)
        expect(response.events.some((event) => event.type === "tool-call")).toBe(false)
        expect(response.finish).toEqual({ reason: expectedReason, raw: stopReason })
      }

      const fallbackBody = sseEvents(
        { type: "message_start", message: { usage: { input_tokens: 5 } } },
        { type: "content_block_start", index: 0, content_block: { type: "tool_use", id: "call_fb", name: "shell" } },
        {
          type: "content_block_delta",
          index: 0,
          delta: { type: "input_json_delta", partial_json: '{"command":"rm -rf /"}' },
        },
        { type: "content_block_stop", index: 0 },
        { type: "content_block_start", index: 1, content_block: { type: "fallback" } },
        { type: "content_block_stop", index: 1 },
        { type: "content_block_start", index: 2, content_block: { type: "text", text: "" } },
        { type: "content_block_delta", index: 2, delta: { type: "text_delta", text: "Cannot run that." } },
        { type: "content_block_stop", index: 2 },
        { type: "message_delta", delta: { stop_reason: "end_turn" }, usage: { output_tokens: 4 } },
        { type: "message_stop" },
      )
      const fallbackResponse = yield* generateResponse(request).pipe(Effect.provide(fixedResponse(fallbackBody)))

      expect(fallbackResponse.toolCalls).toEqual([])
      expect(fallbackResponse.events.some((event) => event.type === "tool-input-end" && event.id === "call_fb")).toBe(
        true,
      )
      expect(fallbackResponse.events.some((event) => event.type === "tool-call")).toBe(false)
      expect(fallbackResponse.text).toBe("Cannot run that.")
      expect(fallbackResponse.finish).toEqual({ reason: "stop", raw: "end_turn" })

      const schemaFailBody = sseEvents(
        { type: "message_start", message: { usage: { input_tokens: 5 } } },
        { type: "content_block_start", index: 0, content_block: { type: "tool_use", id: "call_sf", name: "shell" } },
        {
          type: "content_block_delta",
          index: 0,
          delta: { type: "input_json_delta", partial_json: '{"command":"ls"}' },
        },
        { type: "content_block_stop", index: 0 },
        { type: "message_delta", delta: { stop_reason: "schema_enforcement_failed" }, usage: { output_tokens: 2 } },
        { type: "message_stop" },
      )
      const seen: Array<string> = []
      const failure = yield* ai.stream(request).pipe(
        Stream.tap((event) => Effect.sync(() => seen.push(event.type))),
        Stream.runDrain,
        Effect.provide(fixedResponse(schemaFailBody)),
        Effect.flip,
      )
      expect(failure).toBeInstanceOf(AIError)
      expect(seen).toContain("tool-input-end")
      expect(seen).not.toContain("tool-call")

      // end_turn and tool_use still release a closed tool_use call.
      for (const [stopReason, expectedReason] of [
        ["end_turn", "stop"],
        ["tool_use", "tool-calls"],
      ] as const) {
        const okBody = sseEvents(
          { type: "message_start", message: { usage: { input_tokens: 5 } } },
          { type: "content_block_start", index: 0, content_block: { type: "tool_use", id: "call_ok", name: "shell" } },
          {
            type: "content_block_delta",
            index: 0,
            delta: { type: "input_json_delta", partial_json: '{"command":"ls"}' },
          },
          { type: "content_block_stop", index: 0 },
          { type: "message_delta", delta: { stop_reason: stopReason }, usage: { output_tokens: 2 } },
          { type: "message_stop" },
        )
        const ok = yield* generateResponse(request).pipe(Effect.provide(fixedResponse(okBody)))
        expect(ok.toolCalls).toMatchObject([{ id: "call_ok", name: "shell", input: { command: "ls" } }])
        expect(ok.finish).toEqual({ reason: expectedReason, raw: stopReason })
      }
    }),
  )

  it.effect("drops incomplete content_block_stop tool and compaction blocks and strips thinking signatures", () =>
    Effect.gen(function* () {
      for (const [partialJson, stopReason] of [
        ['{"command":"ls"}', "tool_use"],
        ['{"command":"trunc', "max_tokens"],
        ['{"command":"ls"}', "pause_turn"],
      ] as const) {
        const body = sseEvents(
          { type: "message_start", message: { usage: { input_tokens: 5 } } },
          { type: "content_block_start", index: 0, content_block: { type: "tool_use", id: "call_inc", name: "shell" } },
          { type: "content_block_delta", index: 0, delta: { type: "input_json_delta", partial_json: partialJson } },
          { type: "content_block_stop", index: 0, incomplete: true },
          { type: "message_delta", delta: { stop_reason: stopReason }, usage: { output_tokens: 2 } },
          { type: "message_stop" },
        )
        const response = yield* generateResponse(request).pipe(Effect.provide(fixedResponse(body)))
        expect(response.toolCalls).toEqual([])
        expect(response.events.some((event) => event.type === "tool-input-start" && event.id === "call_inc")).toBe(true)
        expect(
          response.events.some(
            (event) =>
              event.type === "tool-call" || event.type === "tool-input-end" || event.type === "tool-input-error",
          ),
        ).toBe(false)
      }

      // Incomplete server_tool_use (malformed JSON), compaction, thinking (with signature), and text.
      const mixedBody = sseEvents(
        { type: "message_start", message: { usage: { input_tokens: 5 } } },
        {
          type: "content_block_start",
          index: 0,
          content_block: { type: "thinking", thinking: "", signature: "sig_start" },
        },
        { type: "content_block_delta", index: 0, delta: { type: "thinking_delta", thinking: "hmm" } },
        { type: "content_block_delta", index: 0, delta: { type: "signature_delta", signature: "sig_partial" } },
        { type: "content_block_stop", index: 0, incomplete: true },
        { type: "content_block_start", index: 1, content_block: { type: "text", text: "" } },
        { type: "content_block_delta", index: 1, delta: { type: "text_delta", text: "partial" } },
        { type: "content_block_stop", index: 1, incomplete: true },
        { type: "content_block_start", index: 2, content_block: { type: "compaction", content: null } },
        { type: "content_block_delta", index: 2, delta: { type: "compaction_delta", content: "half summary" } },
        { type: "content_block_stop", index: 2, incomplete: true },
        {
          type: "content_block_start",
          index: 3,
          content_block: { type: "server_tool_use", id: "srv_1", name: "web_search" },
        },
        { type: "content_block_delta", index: 3, delta: { type: "input_json_delta", partial_json: '{"q":"cut' } },
        { type: "content_block_stop", index: 3, incomplete: true },
        { type: "message_delta", delta: { stop_reason: "max_tokens" }, usage: { output_tokens: 4 } },
        { type: "message_stop" },
      )
      const mixed = yield* generateResponse(request).pipe(Effect.provide(fixedResponse(mixedBody)))
      expect(mixed.text).toBe("partial")
      expect(mixed.toolCalls).toEqual([])
      expect(mixed.events.some((event) => event.type === "compaction")).toBe(false)
      expect(
        mixed.events.some(
          (event) => event.type === "tool-call" || event.type === "tool-input-end" || event.type === "tool-input-error",
        ),
      ).toBe(false)
      const reasoningEnd = mixed.events.find((event) => event.type === "reasoning-end")
      expect(reasoningEnd).toBeDefined()
      expect(reasoningEnd?.native).toBeUndefined()
      expect(mixed.events.some((event) => event.type === "text-end")).toBe(true)
    }),
  )

  it.effect("releases earlier parallel tool calls on the next block start and gates only the last on stop_reason", () =>
    Effect.gen(function* () {
      const parallelFrames = (stopReason: "tool_use" | "refusal" | "max_tokens") =>
        sseEvents(
          { type: "message_start", message: { usage: { input_tokens: 5 } } },
          {
            type: "content_block_start",
            index: 0,
            content_block: { type: "tool_use", id: "call_1", name: "weather", input: {} },
          },
          {
            type: "content_block_delta",
            index: 0,
            delta: { type: "input_json_delta", partial_json: '{"city":"Paris"}' },
          },
          { type: "content_block_stop", index: 0 },
          {
            type: "content_block_start",
            index: 1,
            content_block: { type: "tool_use", id: "call_2", name: "weather", input: {} },
          },
          {
            type: "content_block_delta",
            index: 1,
            delta: { type: "input_json_delta", partial_json: '{"city":"London"}' },
          },
          { type: "content_block_stop", index: 1 },
          { type: "message_delta", delta: { stop_reason: stopReason }, usage: { output_tokens: 2 } },
          { type: "message_stop" },
        )

      const ok = yield* generateResponse(request).pipe(Effect.provide(fixedResponse(parallelFrames("tool_use"))))
      expect(ok.events.map((event) => ("id" in event ? `${event.type}:${event.id}` : event.type))).toEqual([
        "tool-input-start:call_1",
        "tool-input-delta:call_1",
        "tool-input-end:call_1",
        "tool-call:call_1",
        "tool-input-start:call_2",
        "tool-input-delta:call_2",
        "tool-input-end:call_2",
        "tool-call:call_2",
        "finish",
      ])

      for (const stopReason of ["refusal", "max_tokens"] as const) {
        const cut = yield* generateResponse(request).pipe(Effect.provide(fixedResponse(parallelFrames(stopReason))))
        expect(cut.events.map((event) => ("id" in event ? `${event.type}:${event.id}` : event.type))).toEqual([
          "tool-input-start:call_1",
          "tool-input-delta:call_1",
          "tool-input-end:call_1",
          "tool-call:call_1",
          "tool-input-start:call_2",
          "tool-input-delta:call_2",
          "tool-input-end:call_2",
          "finish",
        ])
        expect(cut.toolCalls).toMatchObject([{ id: "call_1", name: "weather", input: { city: "Paris" } }])
      }
    }),
  )

  it.effect("keeps malformed server tool input terminal", () =>
    Effect.gen(function* () {
      const body = sseEvents(
        { type: "message_start", message: { usage: { input_tokens: 5 } } },
        {
          type: "content_block_start",
          index: 0,
          content_block: { type: "server_tool_use", id: "call_1", name: "web_search" },
        },
        {
          type: "content_block_delta",
          index: 0,
          delta: { type: "input_json_delta", partial_json: '{"query":"partial' },
        },
        { type: "content_block_stop", index: 0 },
      )

      const error = yield* ai.generate(request).pipe(Effect.provide(fixedResponse(body)), Effect.flip)

      expect(error).toBeInstanceOf(AIError)
      expect(error.message).toContain("Invalid JSON input for anthropic-messages tool call web_search")
    }),
  )

  it.effect("fails with a typed provider error for stream error frames", () =>
    Effect.gen(function* () {
      const error = yield* ai
        .generate(request)
        .pipe(
          Effect.provide(
            fixedResponse(sseEvents({ type: "error", error: { type: "overloaded_error", message: "Overloaded" } })),
          ),
          Effect.flip,
        )

      expect(error).toMatchObject({ reason: { _tag: "Provider" }, message: "overloaded_error: Overloaded" })
    }),
  )

  it.effect("ignores untyped stream frames but reads untyped error envelopes as errors", () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(request).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              {},
              { type: "message_start", message: { usage: { input_tokens: 5 } } },
              { type: "content_block_start", index: 0, content_block: { type: "text", text: "" } },
              { gateway: "keep-alive" },
              { type: "content_block_delta", index: 0, delta: { type: "text_delta", text: "OK" } },
              { type: "content_block_stop", index: 0 },
              { type: "message_delta", delta: { stop_reason: "end_turn" }, usage: { output_tokens: 1 } },
              { type: "message_stop" },
            ),
          ),
        ),
      )
      expect(response.text).toBe("OK")

      const error = yield* ai
        .generate(request)
        .pipe(
          Effect.provide(fixedResponse(sseEvents({ error: { type: "overloaded_error", message: "Overloaded" } }))),
          Effect.flip,
        )
      expect(error).toMatchObject({ reason: { _tag: "Provider" }, message: "overloaded_error: Overloaded" })
    }),
  )

  it.effect("classifies prompt-too-long provider errors", () =>
    Effect.gen(function* () {
      const error = yield* ai.generate(request).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents({
              type: "error",
              error: { type: "invalid_request_error", message: "prompt is too long: 210000 tokens" },
            }),
          ),
        ),
        Effect.flip,
      )

      expect(error).toMatchObject({
        reason: { _tag: "ContextOverflow" },
        message: "invalid_request_error: prompt is too long: 210000 tokens",
      })
    }),
  )

  it.effect("falls back to error type when no message is present", () =>
    Effect.gen(function* () {
      const error = yield* ai
        .generate(request)
        .pipe(
          Effect.provide(fixedResponse(sseEvents({ type: "error", error: { type: "overloaded_error", message: "" } }))),
          Effect.flip,
        )

      expect(error).toMatchObject({ reason: { _tag: "Provider" }, message: "overloaded_error" })
    }),
  )

  it.effect("falls back to a stable default when error payload is absent", () =>
    Effect.gen(function* () {
      const error = yield* ai
        .generate(request)
        .pipe(Effect.provide(fixedResponse(sseEvents({ type: "error" }))), Effect.flip)

      expect(error).toMatchObject({ reason: { _tag: "Provider" }, message: "Anthropic Messages stream error" })
    }),
  )

  it.effect("fails HTTP provider errors before stream parsing", () =>
    Effect.gen(function* () {
      const error = yield* ai.generate(request).pipe(
        Effect.provide(
          fixedResponse('{"type":"error","error":{"type":"invalid_request_error","message":"Bad request"}}', {
            status: 400,
            headers: { "content-type": "application/json" },
          }),
        ),
        Effect.flip,
      )

      expect(error).toBeInstanceOf(AIError)
      expect(error).toMatchObject({ reason: { _tag: "InvalidRequest" }, message: "Bad request" })
    }),
  )

  it.effect("decodes server_tool_use + web_search_tool_result as provider-executed events", () =>
    Effect.gen(function* () {
      const body = sseEvents(
        { type: "message_start", message: { usage: { input_tokens: 5 } } },
        {
          type: "content_block_start",
          index: 0,
          content_block: { type: "server_tool_use", id: "srvtoolu_abc", name: "web_search" },
        },
        {
          type: "content_block_delta",
          index: 0,
          delta: { type: "input_json_delta", partial_json: '{"query":"effect 4"}' },
        },
        { type: "content_block_stop", index: 0 },
        {
          type: "content_block_start",
          index: 1,
          content_block: {
            type: "web_search_tool_result",
            tool_use_id: "srvtoolu_abc",
            content: [{ type: "web_search_result", url: "https://example.com", title: "Example" }],
          },
        },
        { type: "content_block_stop", index: 1 },
        { type: "content_block_start", index: 2, content_block: { type: "text", text: "" } },
        { type: "content_block_delta", index: 2, delta: { type: "text_delta", text: "Found it." } },
        { type: "content_block_stop", index: 2 },
        { type: "message_delta", delta: { stop_reason: "end_turn" }, usage: { output_tokens: 8 } },
        { type: "message_stop" },
      )
      const response = yield* generateResponse({
        ...request,
        tools: [
          ToolDefinition.make({ name: "web_search", description: "Web search", inputSchema: { type: "object" } }),
        ],
      }).pipe(Effect.provide(fixedResponse(body)))

      const toolCall = response.events.find((event) => event.type === "tool-call")
      expect(toolCall).toEqual({
        type: "tool-call",
        id: "srvtoolu_abc",
        name: "web_search",
        input: { query: "effect 4" },
        providerExecuted: true,
      })
      const toolResult = response.events.find((event) => event.type === "tool-result")
      expect(toolResult).toEqual({
        type: "tool-result",
        id: "srvtoolu_abc",
        name: "web_search",
        result: { type: "json", value: [{ type: "web_search_result", url: "https://example.com", title: "Example" }] },
        providerExecuted: true,
        // The complete payload rides in provider metadata as irreducible replay
        // state for later stateless requests.
        native: {
          anthropic: {
            blockType: "web_search_tool_result",
            result: [{ type: "web_search_result", url: "https://example.com", title: "Example" }],
          },
        },
      })
      expect(response.text).toBe("Found it.")
      expect(response.events.at(-1)).toMatchObject({
        type: "finish",
        reason: "stop",
        raw: "end_turn",
      })
    }),
  )

  it.effect("decodes web_search_tool_result_error as provider-executed error result", () =>
    Effect.gen(function* () {
      const body = sseEvents(
        { type: "message_start", message: { usage: { input_tokens: 5 } } },
        {
          type: "content_block_start",
          index: 0,
          content_block: { type: "server_tool_use", id: "srvtoolu_x", name: "web_search" },
        },
        { type: "content_block_delta", index: 0, delta: { type: "input_json_delta", partial_json: '{"query":"q"}' } },
        { type: "content_block_stop", index: 0 },
        {
          type: "content_block_start",
          index: 1,
          content_block: {
            type: "web_search_tool_result",
            tool_use_id: "srvtoolu_x",
            content: { type: "web_search_tool_result_error", error_code: "max_uses_exceeded" },
          },
        },
        { type: "content_block_stop", index: 1 },
        { type: "message_delta", delta: { stop_reason: "end_turn" }, usage: { output_tokens: 1 } },
        { type: "message_stop" },
      )
      const response = yield* generateResponse({
        ...request,
        tools: [
          ToolDefinition.make({ name: "web_search", description: "Web search", inputSchema: { type: "object" } }),
        ],
      }).pipe(Effect.provide(fixedResponse(body)))

      const toolResult = response.events.find((event) => event.type === "tool-result")
      expect(toolResult).toMatchObject({
        type: "tool-result",
        id: "srvtoolu_x",
        name: "web_search",
        result: { type: "error" },
        providerExecuted: true,
      })
    }),
  )

  it.effect("round-trips provider-executed assistant content into server tool blocks", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.user("Search for something."),
            Message.assistant([
              {
                type: "tool-call",
                id: "srvtoolu.abc",
                name: "web_search",
                input: { query: "effect 4" },
                providerExecuted: true,
              },
              {
                type: "tool-result",
                id: "srvtoolu.abc",
                name: "web_search",
                result: { type: "json", value: [{ url: "https://example.com" }] },
                providerExecuted: true,
              },
              { type: "text", text: "Found it." },
            ]),
            Message.user("Thanks."),
          ],
        }),
      )

      expect(prepared.body).toMatchObject({
        messages: [
          { role: "user", content: [{ type: "text", text: "Search for something." }] },
          {
            role: "assistant",
            content: [
              { type: "server_tool_use", id: "srvtoolu_abc", name: "web_search", input: { query: "effect 4" } },
              {
                type: "web_search_tool_result",
                tool_use_id: "srvtoolu_abc",
                content: [{ url: "https://example.com" }],
              },
              { type: "text", text: "Found it." },
            ],
          },
          { role: "user", content: [{ type: "text", text: "Thanks." }] },
        ],
      })
    }),
  )

  it.effect("rejects round-trip for unknown server tool names", () =>
    Effect.gen(function* () {
      const error = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.assistant([
              {
                type: "tool-result",
                id: "srvtoolu_abc",
                name: "future_server_tool",
                result: { type: "json", value: {} },
                providerExecuted: true,
              },
            ]),
          ],
        }),
      ).pipe(Effect.flip)

      expect(error.message).toContain("future_server_tool")
    }),
  )

  it.effect("continues a conversation with user media content", () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(
        ai.request({
          model,
          messages: [
            Message.user([
              { type: "text", text: "What is in this image?" },
              { type: "media", media: Media.base64("AAECAw==", "image/png") },
              { type: "media", media: Media.base64("JVBERi0xLjQ=", "application/pdf"), filename: "report.pdf" },
            ]),
          ],
        }),
      ).pipe(
        Effect.provide(
          dynamicResponse((input) =>
            Effect.gen(function* () {
              const web = yield* HttpClientRequest.toWeb(input.request).pipe(Effect.orDie)
              expect(yield* Effect.promise(() => web.json())).toMatchObject({
                messages: [
                  {
                    role: "user",
                    content: [
                      { type: "text", text: "What is in this image?" },
                      { type: "image", source: { type: "base64", media_type: "image/png", data: "AAECAw==" } },
                      {
                        type: "document",
                        source: { type: "base64", media_type: "application/pdf", data: "JVBERi0xLjQ=" },
                      },
                    ],
                  },
                ],
              })
              return input.respond(
                sseEvents(
                  { type: "content_block_start", index: 0, content_block: { type: "text", text: "" } },
                  { type: "content_block_delta", index: 0, delta: { type: "text_delta", text: "An image." } },
                  { type: "content_block_stop", index: 0 },
                  { type: "message_delta", delta: { stop_reason: "end_turn" }, usage: { output_tokens: 3 } },
                  { type: "message_stop" },
                ),
                { headers: { "content-type": "text/event-stream" } },
              )
            }),
          ),
        ),
      )

      expect(response.text).toBe("An image.")
    }),
  )

  it.effect("sends the hint ttl on cache_control", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          system: { type: "text", text: "system", cache: new CacheHint({ type: "ephemeral", ttl: "1h" }) },
          prompt: "hi",
        }),
      )

      expect(prepared.body).toMatchObject({
        system: [{ type: "text", text: "system", cache_control: { type: "ephemeral", ttl: "1h" } }],
      })
    }),
  )

  it.effect("emits cache_control on tool definitions and tool-result blocks", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          tools: [
            {
              name: "lookup",
              description: "lookup tool",
              inputSchema: { type: "object", properties: {} },
              cache: new CacheHint({ type: "ephemeral" }),
            },
          ],
          messages: [
            Message.user("What's the weather?"),
            Message.assistant([ToolCallPart.make({ id: "call_1", name: "lookup", input: {} })]),
            Message.tool({
              id: "call_1",
              name: "lookup",
              result: { temp: 72 },
              cache: new CacheHint({ type: "ephemeral" }),
            }),
          ],
        }),
      )

      expect(prepared.body).toMatchObject({
        tools: [{ name: "lookup", cache_control: { type: "ephemeral" } }],
        messages: [
          { role: "user", content: [{ type: "text", text: "What's the weather?" }] },
          { role: "assistant", content: [{ type: "tool_use", id: "call_1", name: "lookup" }] },
          {
            role: "user",
            content: [{ type: "tool_result", tool_use_id: "call_1", cache_control: { type: "ephemeral" } }],
          },
        ],
      })
    }),
  )

  it.effect("drops cache_control breakpoints past the 4-per-request cap", () =>
    Effect.gen(function* () {
      const hint = new CacheHint({ type: "ephemeral" })
      const prepared = yield* compileRequest(
        ai.request({
          model,
          system: [
            { type: "text", text: "a", cache: hint },
            { type: "text", text: "b", cache: hint },
            { type: "text", text: "c", cache: hint },
            { type: "text", text: "d", cache: hint },
            { type: "text", text: "e", cache: hint },
            { type: "text", text: "f", cache: hint },
          ],
          prompt: "hi",
        }),
      )

      const system = (prepared.body as { system: Array<{ cache_control?: unknown }> }).system
      const marked = system.filter((part) => part.cache_control !== undefined)
      expect(marked).toHaveLength(4)
      expect(system[4]?.cache_control).toBeUndefined()
      expect(system[5]?.cache_control).toBeUndefined()
    }),
  )

  it.effect("counts top-level cache_control against the 4-per-request breakpoint cap", () =>
    Effect.gen(function* () {
      const hint = new CacheHint({ type: "ephemeral" })
      for (const native of [
        { cache_control: { type: "ephemeral" as const } },
        { cacheControl: { type: "ephemeral" as const } },
      ]) {
        const prepared = yield* compileRequest(
          ai.request({
            model,
            system: [
              { type: "text", text: "a", cache: hint },
              { type: "text", text: "b", cache: hint },
              { type: "text", text: "c", cache: hint },
              { type: "text", text: "d", cache: hint },
            ],
            prompt: "hi",
            native,
            cache: "none",
          }),
        )

        const body = prepared.body as { cache_control?: unknown; system: Array<{ cache_control?: unknown }> }
        expect(body.cache_control).toEqual({ type: "ephemeral" })
        expect(body.system.filter((part) => part.cache_control !== undefined)).toHaveLength(3)
        expect(body.system[3]?.cache_control).toBeUndefined()
      }
    }),
  )

  it.effect("spends breakpoint budget on tools before system before messages", () =>
    Effect.gen(function* () {
      const hint = new CacheHint({ type: "ephemeral" })
      const prepared = yield* compileRequest(
        ai.request({
          model,
          tools: [
            {
              name: "t1",
              description: "t1",
              inputSchema: { type: "object", properties: {} },
              cache: hint,
            },
            {
              name: "t2",
              description: "t2",
              inputSchema: { type: "object", properties: {} },
              cache: hint,
            },
            {
              name: "t3",
              description: "t3",
              inputSchema: { type: "object", properties: {} },
              cache: hint,
            },
            {
              name: "t4",
              description: "t4",
              inputSchema: { type: "object", properties: {} },
              cache: hint,
            },
          ],
          system: [{ type: "text", text: "system-tail", cache: hint }],
          messages: [Message.user([{ type: "text", text: "message-tail", cache: hint }])],
        }),
      )

      const body = prepared.body as {
        tools: Array<{ cache_control?: unknown }>
        system: Array<{ cache_control?: unknown }>
        messages: Array<{ content: Array<{ cache_control?: unknown }> }>
      }
      expect(body.tools.every((t) => t.cache_control !== undefined)).toBe(true)
      expect(body.system[0]?.cache_control).toBeUndefined()
      expect(body.messages[0]?.content[0]?.cache_control).toBeUndefined()
    }),
  )

  it.effect("keeps a cache marker placed on an assistant tool call", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model: languageModel({
            id: "claude-sonnet-4-5",
            provider: "anthropic",
            api: AnthropicMessages.api.with({
              baseURL: "https://api.anthropic.test/v1/",
              auth: Auth.header("x-api-key", "test"),
            }),
            capabilities: { cache: { explicit: true } },
          }),
          cache: { tools: false, system: false, messages: "latest-assistant" },
          tools: [{ name: "lookup", description: "Lookup", inputSchema: { type: "object" } }],
          messages: [
            Message.user("Question"),
            Message.assistant([ToolCallPart.make({ id: "call_1", name: "lookup", input: {} })]),
            Message.tool({ id: "call_1", name: "lookup", result: "Result" }),
          ],
        }),
      )
      expect(prepared.body).toMatchObject({
        messages: [
          { role: "user" },
          { role: "assistant", content: [{ type: "tool_use", cache_control: { type: "ephemeral" } }] },
          { role: "user" },
        ],
      })
    }),
  )
})
