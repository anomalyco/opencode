import { internal } from "../../src/api-internal.js"
import { describe, expect } from "bun:test"
import { Effect } from "effect"
import { ai, StreamEvent, Media, Message, ToolDefinition } from "../../src/effect.js"
import { openaiCompatible } from "../../src/providers/openai-compatible.js"
import { OpenAI } from "../../src/providers/openai.js"
import { compileRequest } from "../../src/route/client.js"
import { it } from "../lib/effect.js"
import { type Call, dynamicResponse, fixedResponse, observe } from "../lib/http.js"
import { sseEvents } from "../lib/sse.js"
import { generateResponse } from "../lib/response.js"

describe("Open Responses-compatible route", () => {
  it.effect("uses the Open Responses baseline for a configured deployment", () =>
    Effect.gen(function* () {
      const model = openaiCompatible({
        apiKey: "test-key",
        baseURL: "https://responses.example.test/v1",
        provider: "example",
      }).model("example-model", { api: "responses" })
      const prepared = yield* compileRequest(
        ai.request({
          model,
          system: "You are concise.",
          prompt: "Say hello.",
        }),
      )

      expect(prepared.api).toBe("responses")
      expect(prepared.protocol).toBe("open-responses")
      expect(prepared.model).toMatchObject({
        id: "example-model",
        provider: "example",
        api: {
          name: "responses",
          baseURL: "https://responses.example.test/v1",
        },
      })
      expect(internal(prepared.model.api).path).toBe("/responses")
      expect(prepared.body).toEqual({
        model: "example-model",
        input: [
          { type: "message", role: "developer", content: "You are concise." },
          { type: "message", role: "user", content: [{ type: "input_text", text: "Say hello." }] },
        ],
        stream: true,
        store: false,
        include: ["reasoning.encrypted_content"],
      })
    }),
  )

  it.effect("allows callers to override stateless encrypted reasoning defaults", () =>
    Effect.gen(function* () {
      const model = openaiCompatible({
        apiKey: "test-key",
        baseURL: "https://responses.example.test/v1",
        provider: "example",
      }).model("example-model", { api: "responses" })
      const prepared = yield* compileRequest(
        ai.request({ model, prompt: "Say hello.", native: { store: true, include: [] } }),
      )

      expect(prepared.body.store).toBe(true)
      expect(prepared.body.include).toBeUndefined()
    }),
  )

  it.effect("lowers chronological system updates as standard developer messages", () =>
    Effect.gen(function* () {
      const model = openaiCompatible({
        apiKey: "test-key",
        baseURL: "https://responses.example.test/v1",
        provider: "example",
      }).model("example-model", { api: "responses" })
      const prepared = yield* compileRequest(
        ai.request({
          model,
          system: "Initial instructions.",
          messages: [Message.user("Before."), Message.system("Operator update."), Message.assistant("After.")],
        }),
      )

      expect(prepared.body).not.toHaveProperty("instructions")
      expect(prepared.body.input).toEqual([
        { type: "message", role: "developer", content: "Initial instructions." },
        { type: "message", role: "user", content: [{ type: "input_text", text: "Before." }] },
        { type: "message", role: "developer", content: "Operator update." },
        { type: "message", role: "assistant", status: "completed", content: [{ type: "output_text", text: "After." }] },
      ])
    }),
  )

  it.effect("omits user messages with no content", () =>
    Effect.gen(function* () {
      const model = openaiCompatible({
        apiKey: "test-key",
        baseURL: "https://responses.example.test/v1",
        provider: "example",
      }).model("example-model", { api: "responses" })
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [Message.user("Before."), Message.user([]), Message.user("After.")],
        }),
      )

      expect(prepared.body.input).toEqual([
        { type: "message", role: "user", content: [{ type: "input_text", text: "Before." }] },
        { type: "message", role: "user", content: [{ type: "input_text", text: "After." }] },
      ])
    }),
  )

  it.effect("uses data URLs for embedded PDF messages and tool results", () =>
    Effect.gen(function* () {
      const model = openaiCompatible({
        apiKey: "test-key",
        baseURL: "https://responses.example.test/v1",
        provider: "example",
      }).model("example-model", { api: "responses" })
      const pdf = "data:application/pdf;base64,JVBERi0xLjQ="
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.user([{ type: "media", media: Media.fromDataUrl(pdf), filename: "input.pdf" }]),
            Message.assistant({ type: "tool-call", id: "call_1", name: "read", input: {} }),
            Message.tool({
              id: "call_1",
              name: "read",
              resultType: "content",
              result: [{ type: "file", uri: pdf, mime: "application/pdf", name: "result.pdf" }],
            }),
          ],
        }),
      )

      expect(prepared.body.input).toEqual([
        {
          type: "message",
          role: "user",
          content: [{ type: "input_file", filename: "input.pdf", file_data: pdf }],
        },
        { type: "function_call", call_id: "call_1", name: "read", arguments: "{}", status: "completed" },
        {
          type: "function_call_output",
          call_id: "call_1",
          output: [{ type: "input_file", filename: "result.pdf", file_data: pdf }],
        },
      ])
    }),
  )

  it.effect("rejects OpenAI-native tools", () =>
    Effect.gen(function* () {
      const model = openaiCompatible({
        apiKey: "test-key",
        baseURL: "https://responses.example.test/v1",
      }).model("example-model", { api: "responses" })
      const error = yield* compileRequest(
        ai.request({ model, prompt: "Draw.", tools: [OpenAI.imageGeneration()] }),
      ).pipe(Effect.flip)

      expect(error.reason._tag).toBe("InvalidRequest")
      expect(error.message).toContain("Open Responses does not support provider-native tool image_generation")
    }),
  )

  it.effect("flattens tool namespaces", () =>
    Effect.gen(function* () {
      const model = openaiCompatible({
        apiKey: "test-key",
        baseURL: "https://responses.example.test/v1",
      }).model("example-model", { api: "responses" })
      const prepared = yield* compileRequest(
        ai.request({
          model,
          prompt: "Hello",
          tools: [
            {
              type: "namespace",
              name: "acme",
              tools: [
                {
                  type: "namespace",
                  name: "billing",
                  tools: [ToolDefinition.make({ name: "lookup", description: "Lookup billing", inputSchema: {} })],
                },
                ToolDefinition.make({ name: "users", description: "Lookup users", inputSchema: {} }),
              ],
            },
          ],
        }),
      )

      expect(prepared.body.tools).toEqual([
        {
          type: "function",
          name: "acme_billing_lookup",
          description: "Lookup billing",
          parameters: { type: "object" },
          strict: false,
        },
        {
          type: "function",
          name: "acme_users",
          description: "Lookup users",
          parameters: { type: "object" },
          strict: false,
        },
      ])
    }),
  )

  it.effect("flattens tool namespaces in history", () =>
    Effect.gen(function* () {
      const model = openaiCompatible({
        apiKey: "test-key",
        baseURL: "https://responses.example.test/v1",
      }).model("example-model", { api: "responses" })
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.assistant({ type: "tool-call", id: "call_1", name: "lookup", namespace: "crm", input: {} }),
            Message.tool({ id: "call_1", name: "lookup", namespace: "crm", result: "done", resultType: "text" }),
          ],
        }),
      )

      expect(prepared.body.input).toEqual([
        {
          type: "function_call",
          call_id: "call_1",
          name: "crm_lookup",
          namespace: undefined,
          arguments: "{}",
          status: "completed",
        },
        { type: "function_call_output", call_id: "call_1", output: "done" },
      ])
    }),
  )

  it.effect("lowers canonical parallel tool control", () =>
    Effect.gen(function* () {
      const model = openaiCompatible({
        apiKey: "test-key",
        baseURL: "https://responses.example.test/v1",
      }).model("example-model", { api: "responses" })
      const prepared = yield* compileRequest(
        ai.request({
          model,
          prompt: "Read the file.",
          tools: [
            ToolDefinition.make({
              name: "read",
              description: "Read a file.",
              inputSchema: { type: "object" },
            }),
          ],
          toolChoice: { type: "auto", disableParallelToolUse: true },
        }),
      )

      expect(prepared.body.parallel_tool_calls).toBe(false)
      expect(prepared.body.tools).toEqual([
        {
          type: "function",
          name: "read",
          description: "Read a file.",
          parameters: { type: "object" },
          strict: false,
        },
      ])
    }),
  )

  it.effect("keeps foreign item id grammars but drops malformed ids", () =>
    Effect.gen(function* () {
      const model = openaiCompatible({
        apiKey: "test-key",
        baseURL: "https://responses.example.test/v1",
      }).model("example-model", { api: "responses" })
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.assistant([
              { type: "text", text: "Kept.", native: { "openai-compatible": { itemId: "history_1" } } },
              {
                type: "text",
                text: "Long.",
                native: { "openai-compatible": { itemId: `history_${"a".repeat(64)}` } },
              },
              {
                type: "text",
                text: "Opaque.",
                native: { "openai-compatible": { itemId: "provider_value/with+symbols" } },
              },
              { type: "text", text: "No suffix.", native: { "openai-compatible": { itemId: "msg_" } } },
              { type: "text", text: "No prefix.", native: { "openai-compatible": { itemId: "_item" } } },
            ]),
          ],
        }),
      )

      expect(prepared.body.input).toEqual([
        {
          type: "message",
          id: "history_1",
          role: "assistant",
          status: "completed",
          content: [{ type: "output_text", text: "Kept." }],
        },
        {
          type: "message",
          id: `history_${"a".repeat(64)}`,
          role: "assistant",
          status: "completed",
          content: [{ type: "output_text", text: "Long." }],
        },
        {
          type: "message",
          id: "provider_value/with+symbols",
          role: "assistant",
          status: "completed",
          content: [{ type: "output_text", text: "Opaque." }],
        },
        {
          type: "message",
          role: "assistant",
          status: "completed",
          content: [
            { type: "output_text", text: "No suffix." },
            { type: "output_text", text: "No prefix." },
          ],
        },
      ])
    }),
  )

  it.effect("replays only shared hosted tool items", () =>
    Effect.gen(function* () {
      const model = openaiCompatible({
        apiKey: "test-key",
        baseURL: "https://responses.example.test/v1",
        provider: "example",
      }).model("example-model", { api: "responses" })
      const items = [
        { type: "web_search_call", id: "ws_1", status: "completed" },
        { type: "x_search_call", id: "x_search_1", status: "completed" },
        { type: "future_call", id: "future_1", status: "completed" },
        { type: "file_search_call", id: "fs_1", queries: "not-an-array" },
      ]
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: items.map((item) =>
            Message.assistant({
              type: "tool-result",
              id: item.id,
              name: item.type,
              result: { type: "json", value: item },
              providerExecuted: true,
              native: { example: { itemId: item.id } },
            }),
          ),
        }),
      )

      expect(prepared.body.input).toEqual([
        items[0],
        { type: "message", role: "user", content: [{ type: "input_text", text: JSON.stringify(items[1]) }] },
        { type: "message", role: "user", content: [{ type: "input_text", text: JSON.stringify(items[2]) }] },
        { type: "message", role: "user", content: [{ type: "input_text", text: JSON.stringify(items[3]) }] },
      ])
    }),
  )

  it.effect("routes response deltas by output index", () =>
    Effect.gen(function* () {
      const model = openaiCompatible({
        apiKey: "test-key",
        baseURL: "https://responses.example.test/v1",
      }).model("example-model", { api: "responses" })
      const response = yield* generateResponse(ai.request({ model, prompt: "Say hello." })).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              { type: "response.output_item.added", output_index: 2, item: { type: "message", id: "msg_1" } },
              { type: "response.output_text.delta", output_index: 2, item_id: "wrong_message", delta: "Indexed" },
              { type: "response.output_item.done", output_index: 2, item: { type: "message", id: "msg_1" } },
              { type: "response.completed", response: { id: "resp_1" } },
            ),
          ),
        ),
      )

      expect(response.message.content).toEqual([
        { type: "text", text: "Indexed", native: { "openai-compatible": { itemId: "msg_1" } } },
      ])
    }),
  )

  it.effect("keeps one item when GitHub Copilot sends a new item id on every event", () =>
    Effect.gen(function* () {
      const model = openaiCompatible({ apiKey: "test-key", baseURL: "https://api.githubcopilot.test" }).model("gpt-5", {
        api: "responses",
      })
      const response = yield* generateResponse(ai.request({ model, prompt: "Say hello." })).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              { type: "response.output_item.added", output_index: 0, item: { type: "reasoning", id: "rs-added" } },
              { type: "response.reasoning_summary_part.added", output_index: 0, item_id: "rs-part", summary_index: 0 },
              {
                type: "response.reasoning_summary_text.delta",
                output_index: 0,
                item_id: "rs-delta",
                summary_index: 0,
                delta: "Thinking",
              },
              {
                type: "response.output_item.done",
                output_index: 0,
                item: { type: "reasoning", id: "rs-done", encrypted_content: "opaque", summary: [] },
              },
              { type: "response.output_item.added", output_index: 1, item: { type: "message", id: "msg-added" } },
              { type: "response.output_text.delta", output_index: 1, item_id: "msg-delta", delta: "Hello" },
              { type: "response.output_item.done", output_index: 1, item: { type: "message", id: "msg-done" } },
              { type: "response.completed", response: { id: "resp_1" } },
            ),
          ),
        ),
      )

      expect(response.events.filter((event) => event.type === "reasoning-start")).toHaveLength(1)
      expect(response.message.content).toMatchObject([
        {
          type: "reasoning",
          text: "Thinking",
          native: {
            "openai-compatible": { itemId: "rs-added", reasoningEncryptedContent: "opaque" },
          },
        },
        { type: "text", text: "Hello" },
      ])
    }),
  )

  it.effect("keeps a new item's own id when a gateway reuses an earlier item's output slot", () =>
    Effect.gen(function* () {
      const model = openaiCompatible({ apiKey: "test-key", baseURL: "https://gateway.test" }).model("gpt-5", {
        api: "responses",
      })
      const call = { type: "function_call", id: "fc_test", call_id: "call_test", name: "lookup", arguments: "{}" }
      const reasoning = {
        type: "reasoning",
        id: "rs_test",
        summary: [{ type: "summary_text", text: "Thinking" }],
        encrypted_content: "opaque",
      }
      const response = yield* generateResponse(ai.request({ model, prompt: "Look it up." })).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              { type: "response.output_item.added", output_index: 0, item: call },
              { type: "response.output_item.done", output_index: 0, item: call },
              { type: "response.output_item.added", output_index: 0, item: reasoning },
              {
                type: "response.reasoning_summary_text.delta",
                output_index: 0,
                item_id: "rs_test",
                summary_index: 0,
                delta: "Thinking",
              },
              { type: "response.output_item.done", output_index: 0, item: reasoning },
              { type: "response.completed", response: { id: "resp_1" } },
            ),
          ),
        ),
      )

      expect(response.message.content).toContainEqual(
        expect.objectContaining({
          type: "reasoning",
          native: { "openai-compatible": { itemId: "rs_test", reasoningEncryptedContent: "opaque" } },
        }),
      )
    }),
  )

  for (const [name, finish] of [
    ["overlapping", (item: object) => [{ type: "response.output_item.done", output_index: 0, item }]],
    ["unfinished", () => []],
  ] as const)
    it.effect(`keeps ${name} tool calls apart when a gateway reuses one output slot`, () =>
      Effect.gen(function* () {
        const model = openaiCompatible({ apiKey: "test-key", baseURL: "https://gateway.test" }).model("gpt-5", {
          api: "responses",
        })
        const calls = ["a", "b"].map((key) => ({
          type: "function_call",
          id: `fc_${key}`,
          call_id: `call_${key}`,
          name: "lookup",
          arguments: JSON.stringify({ key }),
        }))
        const response = yield* generateResponse(ai.request({ model, prompt: "Look both up." })).pipe(
          Effect.provide(
            fixedResponse(
              sseEvents(
                { type: "response.created", response: { id: "resp_1" } },
                ...calls.map((item) => ({
                  type: "response.output_item.added",
                  output_index: 0,
                  item: { ...item, arguments: "" },
                })),
                ...calls.map((item) => ({
                  type: "response.function_call_arguments.delta",
                  output_index: 0,
                  item_id: item.id,
                  delta: item.arguments,
                })),
                ...calls.flatMap(finish),
                { type: "response.completed", response: { id: "resp_1", output: calls } },
              ),
            ),
          ),
        )

        expect(
          response.toolCalls.map((call) => [call.id, call.input, call.native?.["openai-compatible"]?.itemId]),
        ).toEqual([
          ["call_a", { key: "a" }, "fc_a"],
          ["call_b", { key: "b" }, "fc_b"],
        ])
      }),
    )

  it.effect("names the GitHub Copilot content filter that blocked a response", () =>
    Effect.gen(function* () {
      const model = openaiCompatible({ apiKey: "test-key", baseURL: "https://api.githubcopilot.test" }).model("gpt-5", {
        api: "responses",
      })
      const response = yield* ai.generate(ai.request({ model, prompt: "Say hello." })).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents({
              type: "response.incomplete",
              response: {
                id: "resp_1",
                incomplete_details: { reason: "content_filter" },
                content_filters: [
                  { source_type: "prompt", blocked: false },
                  {
                    source_type: "completion",
                    blocked: true,
                    content_filter_raw: [{ action: "BLOCK", label: "TextCopyright", result: true }],
                  },
                ],
              },
            }),
          ),
        ),
      )

      expect(response.finish).toMatchObject({ reason: "content-filter", detail: "TextCopyright" })
    }),
  )

  it.effect("converts the GitHub Copilot billing on the completed event to USD", () =>
    Effect.gen(function* () {
      const model = openaiCompatible({ apiKey: "test-key", baseURL: "https://api.githubcopilot.test" }).model("gpt-5", {
        api: "responses",
      })
      const response = yield* ai.generate(ai.request({ model, prompt: "Say hello." })).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents({
              type: "response.completed",
              response: { id: "resp_1", usage: { input_tokens: 5, output_tokens: 2, total_tokens: 7 } },
              copilot_usage: { total_nano_aiu: 4_473_525_000 },
            }),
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

  it.effect("ignores bare null frames between events", () =>
    Effect.gen(function* () {
      const model = openaiCompatible({
        apiKey: "test-key",
        baseURL: "https://responses.example.test/v1",
      }).model("example-model", { api: "responses" })
      const response = yield* generateResponse(ai.request({ model, prompt: "Say hello." })).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              { type: "response.output_item.added", output_index: 0, item: { type: "message", id: "msg_1" } },
              "null",
              { type: "response.output_text.delta", output_index: 0, item_id: "msg_1", delta: "Hello" },
              "null",
              { type: "response.output_item.done", output_index: 0, item: { type: "message", id: "msg_1" } },
              { type: "response.completed", response: { id: "resp_1" } },
              "null",
            ),
          ),
        ),
      )

      expect(response.text).toBe("Hello")
      expect(response.events.at(-1)).toMatchObject({ type: "finish" })
    }),
  )

  describe("stream validation", () => {
    const request = ai.request({
      model: openaiCompatible({ apiKey: "test-key", baseURL: "https://responses.example.test/v1" }).model(
        "example-model",
        { api: "responses" },
      ),
      prompt: "Respond.",
    })

    const fixtures = [
      {
        item: { type: "message" },
        events: [
          { type: "response.output_text.delta", delta: "Preserved" },
          { type: "response.output_text.done", text: "Preserved" },
          { type: "response.refusal.delta", delta: "Preserved" },
          { type: "response.refusal.done", refusal: "Preserved" },
        ],
      },
      {
        item: { type: "reasoning", encrypted_content: "encrypted-state" },
        events: [
          { type: "response.reasoning.delta", delta: "Preserved" },
          { type: "response.reasoning.done", text: "Preserved" },
          { type: "response.reasoning_summary_text.delta", delta: "Preserved" },
          { type: "response.reasoning_summary_text.done", text: "Preserved" },
          { type: "response.reasoning_text.done", text: "Preserved" },
        ],
      },
      {
        item: { type: "function_call", call_id: "call_1", name: "lookup" },
        events: [
          { type: "response.function_call_arguments.delta", delta: '{"query":"Preserved"}' },
          { type: "response.function_call_arguments.done", arguments: '{"query":"Preserved"}' },
        ],
      },
    ]

    const routings = [
      { name: "empty item and event IDs", id: "", item_id: "" },
      { name: "empty event ID with registered index", id: "item_1", item_id: "", output_index: 2 },
      { name: "empty stored ID with registered index", id: "", item_id: "wrong_item", output_index: 2 },
      { name: "empty item and event IDs with registered index", id: "", item_id: "", output_index: 2 },
    ]

    fixtures.forEach((fixture) => {
      fixture.events.forEach((event) => {
        routings.forEach((routing) => {
          it.effect(`${event.type} preserves content with ${routing.name}`, () =>
            Effect.gen(function* () {
              const item = { ...fixture.item, id: routing.id }
              const response = yield* generateResponse(request).pipe(
                Effect.provide(
                  fixedResponse(
                    sseEvents(
                      { type: "response.output_item.added", output_index: routing.output_index, item },
                      { ...event, item_id: routing.item_id, output_index: routing.output_index },
                      { type: "response.output_item.done", output_index: routing.output_index, item },
                      { type: "response.completed", response: { id: "resp_1" } },
                    ),
                  ),
                ),
              )

              const metadata = { "openai-compatible": { itemId: routing.id } }
              if (fixture.item.type === "function_call") {
                expect(response.toolCalls).toEqual([
                  expect.objectContaining({
                    id: "call_1",
                    name: "lookup",
                    input: { query: "Preserved" },
                    native: metadata,
                  }),
                ])
                return
              }
              if (fixture.item.type === "reasoning") {
                expect(response.message.content).toEqual([
                  {
                    type: "reasoning",
                    text: "Preserved",
                    native: {
                      "openai-compatible": { itemId: routing.id, reasoningEncryptedContent: "encrypted-state" },
                    },
                  },
                ])
                expect(response.events.filter((event) => event.type === "reasoning-end")).toHaveLength(1)
                return
              }
              expect(response.message.content).toEqual([{ type: "text", text: "Preserved", native: metadata }])
              expect(response.events.filter((event) => event.type === "text-end")).toEqual([
                expect.objectContaining({ id: routing.id, native: metadata }),
              ])
            }),
          )
        })
      })
    })

    routings.forEach((routing) => {
      it.effect(`preserves reasoning summary boundaries without terminal reconciliation with ${routing.name}`, () =>
        Effect.gen(function* () {
          const address = { item_id: routing.item_id, output_index: routing.output_index }
          const response = yield* generateResponse(request).pipe(
            Effect.provide(
              fixedResponse(
                sseEvents(
                  {
                    type: "response.output_item.added",
                    output_index: routing.output_index,
                    item: { type: "reasoning", id: routing.id },
                  },
                  { type: "response.reasoning_summary_part.added", ...address, summary_index: 0 },
                  { type: "response.reasoning_summary_text.delta", ...address, summary_index: 0, delta: "First." },
                  { type: "response.reasoning_summary_text.done", ...address, summary_index: 0, text: "First." },
                  { type: "response.reasoning_summary_part.done", ...address, summary_index: 0 },
                  { type: "response.reasoning_summary_part.added", ...address, summary_index: 1 },
                  { type: "response.reasoning_summary_text.done", ...address, summary_index: 1, text: "Second." },
                  { type: "response.reasoning_summary_part.done", ...address, summary_index: 1 },
                  {
                    type: "response.completed",
                    response: { output: [{ type: "reasoning", id: routing.id, encrypted_content: "final-state" }] },
                  },
                ),
              ),
            ),
          )

          expect(response.message.content).toEqual([
            {
              type: "reasoning",
              text: "First.",
              native: { "openai-compatible": { itemId: routing.id } },
            },
            {
              type: "reasoning",
              text: "Second.",
              native: {
                "openai-compatible": { itemId: routing.id, reasoningEncryptedContent: null },
              },
            },
          ])
          expect(response.events.filter((event) => event.type === "reasoning-end")).toEqual([
            {
              type: "reasoning-end",
              id: `${routing.id}:0`,
              text: undefined,
              native: { "openai-compatible": { itemId: routing.id } },
            },
            { type: "reasoning-end", id: `${routing.id}:1` },
          ])
        }),
      )
    })

    it.effect("reconciles pending empty-ID function arguments from completed output", () =>
      Effect.gen(function* () {
        const item = { type: "function_call", id: "", call_id: "call_1", name: "lookup" }
        const response = yield* generateResponse(request).pipe(
          Effect.provide(
            fixedResponse(
              sseEvents(
                { type: "response.output_item.added", item },
                { type: "response.function_call_arguments.delta", item_id: "", delta: '{"query":"partial' },
                {
                  type: "response.completed",
                  response: { output: [{ ...item, arguments: '{"query":"complete"}' }] },
                },
              ),
            ),
          ),
        )

        expect(response.toolCalls).toEqual([
          expect.objectContaining({
            id: "call_1",
            name: "lookup",
            input: { query: "complete" },
            native: { "openai-compatible": { itemId: "" } },
          }),
        ])
      }),
    )

    it.effect("treats null output items as no-ops without disturbing registered items", () =>
      Effect.gen(function* () {
        const response = yield* generateResponse(request).pipe(
          Effect.provide(
            fixedResponse(
              sseEvents(
                { type: "response.output_item.added", output_index: 0, item: null },
                { type: "response.output_item.done", output_index: 0, item: null },
                { type: "response.output_item.added", output_index: 0, item: { type: "message", id: "msg_1" } },
                { type: "response.output_text.delta", output_index: 0, item_id: "wrong_item", delta: "Before " },
                { type: "response.output_item.added", output_index: 0, item: null },
                { type: "response.output_item.done", output_index: 0, item: null },
                { type: "response.output_text.delta", output_index: 0, item_id: "wrong_item", delta: "after" },
                { type: "response.output_item.done", output_index: 0, item: { type: "message", id: "msg_1" } },
                { type: "response.completed", response: { id: "resp_1" } },
              ),
            ),
          ),
        )

        expect(response.message.content).toEqual([
          { type: "text", text: "Before after", native: { "openai-compatible": { itemId: "msg_1" } } },
        ])
        expect(response.events.map((event) => event.type)).toEqual([
          "text-start",
          "text-delta",
          "text-delta",
          "text-end",
          "finish",
        ])
      }),
    )

    it.effect("treats null optional fields as absent", () =>
      Effect.gen(function* () {
        const call = { type: "function_call", id: null, call_id: "call_1", name: "lookup", namespace: null }
        const message = { type: "message", id: "msg_1", role: "assistant" }
        const response = yield* generateResponse(request).pipe(
          Effect.provide(
            fixedResponse(
              sseEvents(
                { type: "response.created", response: null },
                { type: "response.output_item.added", output_index: 0, item: { ...message, content: [] } },
                { type: "response.output_text.delta", item_id: "msg_1", output_index: null, delta: "Hi" },
                { type: "response.output_text.delta", item_id: "msg_1", output_index: 0, delta: null },
                { type: "response.output_text.done", item_id: "msg_1", output_index: 0, text: null },
                { type: "response.output_item.done", output_index: 0, item: message },
                { type: "response.output_item.added", output_index: 1, item: { ...call, arguments: null } },
                { type: "response.function_call_arguments.done", item_id: "fc", output_index: 1, arguments: null },
                { type: "response.output_item.done", output_index: 1, item: { ...call, arguments: "{}" } },
                {
                  type: "response.output_item.done",
                  output_index: 2,
                  item: { type: "function_call", id: "fc_2", call_id: null, name: null, arguments: "{}" },
                },
                { type: "response.output_item.added", output_index: 3, item: { type: "reasoning", id: "rs_1" } },
                {
                  type: "response.reasoning_summary_part.added",
                  item_id: "rs_1",
                  output_index: 3,
                  summary_index: null,
                },
                { type: "response.output_item.done", output_index: 3, item: { type: "reasoning", id: "rs_1" } },
                {
                  type: "response.completed",
                  response: {
                    id: null,
                    output: null,
                    incomplete_details: { reason: null },
                    usage: {
                      input_tokens: 5,
                      input_tokens_details: { cached_tokens: null, cache_write_tokens: null },
                      output_tokens: null,
                      output_tokens_details: { reasoning_tokens: null },
                      total_tokens: "7",
                    },
                  },
                },
              ),
            ),
          ),
        )

        expect(response.text).toBe("Hi")
        expect(response.toolCalls).toEqual([expect.objectContaining({ id: "call_1", name: "lookup", input: {} })])
        expect(response.toolCalls[0]?.namespace).toBeUndefined()
        expect(response.usage).toMatchObject({
          inputTokens: 5,
          outputTokens: undefined,
          cacheReadInputTokens: undefined,
        })
      }),
    )

    it.effect("rejects missing, null, and non-string event IDs even with a registered output index", () =>
      Effect.gen(function* () {
        yield* Effect.forEach(
          [
            ...fixtures.flatMap((fixture) => fixture.events.map((event) => ({ item: fixture.item, event }))),
            ...["response.reasoning_summary_part.added", "response.reasoning_summary_part.done"].map((type) => ({
              item: { type: "reasoning" },
              event: { type, summary_index: 0 },
            })),
          ],
          (fixture) =>
            Effect.forEach([undefined, null, 0, false, {}, []], (item_id) =>
              Effect.gen(function* () {
                const error = yield* ai.generate(request).pipe(
                  Effect.provide(
                    fixedResponse(
                      sseEvents(
                        {
                          type: "response.output_item.added",
                          output_index: 0,
                          item: { ...fixture.item, id: "item_1" },
                        },
                        { ...fixture.event, output_index: 0, item_id },
                        { type: "response.completed", response: { id: "resp_1" } },
                      ),
                    ),
                  ),
                  Effect.flip,
                )
                expect(error.reason._tag).toBe("InvalidOutput")
              }),
            ),
        )
      }),
    )

    it.effect("keeps malformed output item IDs invalid", () =>
      Effect.gen(function* () {
        yield* Effect.forEach(["response.output_item.added", "response.output_item.done"], (type) =>
          Effect.forEach(fixtures, (fixture) =>
            Effect.forEach([0, false, {}, []], (id) =>
              Effect.gen(function* () {
                const error = yield* ai
                  .generate(request)
                  .pipe(
                    Effect.provide(
                      fixedResponse(
                        sseEvents(
                          { type, item: { ...fixture.item, id } },
                          { type: "response.completed", response: { id: "resp_1" } },
                        ),
                      ),
                    ),
                    Effect.flip,
                  )
                expect(error.reason._tag).toBe("InvalidOutput")
              }),
            ),
          ),
        )
      }),
    )
  })

  it.effect("finalizes pending function calls from completed response output", () =>
    Effect.gen(function* () {
      const model = openaiCompatible({
        apiKey: "test-key",
        baseURL: "https://responses.example.test/v1",
        provider: "example",
      }).model("example-model", { api: "responses" })
      const response = yield* generateResponse(ai.request({ model, prompt: "Look it up." })).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              {
                type: "response.output_item.added",
                item: { type: "function_call", id: "item_1", call_id: "call_1", name: "lookup", arguments: "" },
              },
              { type: "response.function_call_arguments.delta", item_id: "item_1", delta: '{"query":"par' },
              {
                type: "response.completed",
                response: {
                  output: [
                    {
                      type: "function_call",
                      id: "item_1",
                      call_id: "call_1",
                      name: "lookup",
                      arguments: '{"query":"complete"}',
                    },
                  ],
                },
              },
            ),
          ),
        ),
      )

      expect(response.events.find((event) => event.type === "tool-call")).toMatchObject({
        input: { query: "complete" },
        native: { example: { itemId: "item_1" } },
      })
    }),
  )

  it.effect("ignores terminal reasoning output when item completion is missing", () =>
    Effect.gen(function* () {
      const model = openaiCompatible({
        apiKey: "test-key",
        baseURL: "https://responses.example.test/v1",
      }).model("example-model", { api: "responses" })
      const response = yield* generateResponse(ai.request({ model, prompt: "Think it through." })).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              {
                type: "response.output_item.added",
                item: { type: "reasoning", id: "rs_raw", encrypted_content: null },
              },
              { type: "response.reasoning_summary_text.delta", item_id: "rs_raw", delta: "Thinking" },
              {
                type: "response.completed",
                response: {
                  output: [{ type: "reasoning", id: "rs_raw", encrypted_content: "raw-state" }],
                },
              },
            ),
          ),
        ),
      )

      expect(response.events.find((event) => event.type === "reasoning-end")).toEqual({
        type: "reasoning-end",
        id: "rs_raw:0",
      })
    }),
  )

  it.effect("reconciles raw reasoning finals without streamed deltas", () =>
    Effect.gen(function* () {
      const model = openaiCompatible({
        apiKey: "test-key",
        baseURL: "https://responses.example.test/v1",
      }).model("example-model", { api: "responses" })
      const response = yield* generateResponse(ai.request({ model, prompt: "Think it through." })).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              {
                type: "response.output_item.added",
                item: { type: "reasoning", id: "rs_raw", encrypted_content: null },
              },
              // Raw reasoning finals carry no summary index; they reconcile
              // into the item's first block.
              { type: "response.reasoning.done", item_id: "rs_raw", text: "Raw chain of thought." },
              {
                type: "response.output_item.done",
                item: { type: "reasoning", id: "rs_raw", encrypted_content: "raw-state" },
              },
              { type: "response.completed", response: { id: "resp_1" } },
            ),
          ),
        ),
      )

      expect(response.reasoning).toBe("Raw chain of thought.")
    }),
  )

  it.effect("preserves nullable phases in the forgiving Open Responses baseline", () =>
    Effect.gen(function* () {
      const model = openaiCompatible({
        apiKey: "test-key",
        baseURL: "https://responses.example.test/v1",
      }).model("example-model", { api: "responses" })
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.assistant({
              type: "text",
              text: "Unclassified.",
              native: { "openai-compatible": { phase: null } },
            }),
          ],
        }),
      )

      expect(prepared.body).toMatchObject({
        input: [
          {
            type: "message",
            role: "assistant",
            content: [{ type: "output_text", text: "Unclassified." }],
            phase: null,
          },
        ],
      })
    }),
  )

  it.effect("preserves standard refusal content as ordinary assistant text", () =>
    Effect.gen(function* () {
      const model = openaiCompatible({
        apiKey: "test-key",
        baseURL: "https://responses.example.test/v1",
        provider: "example",
      }).model("example-model", { api: "responses" })
      const response = yield* generateResponse(ai.request({ model, prompt: "Unsafe request" })).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              {
                type: "response.output_item.added",
                output_index: 0,
                item: { type: "message", id: "msg_refusal", content: [] },
              },
              {
                type: "response.refusal.done",
                item_id: "msg_refusal",
                refusal: "I can't help with that.",
              },
              {
                type: "response.output_item.done",
                output_index: 0,
                item: {
                  type: "message",
                  id: "msg_refusal",
                  content: [{ type: "refusal", refusal: "I can't help with that." }],
                },
              },
              { type: "response.completed", response: { id: "resp_1" } },
            ),
          ),
        ),
      )

      expect(response.finish).toEqual({ reason: "content-filter", raw: "refusal" })
      expect(response.message.content).toEqual([
        {
          type: "text",
          text: "I can't help with that.",
          native: { example: { itemId: "msg_refusal" } },
        },
      ])

      const prepared = yield* compileRequest(ai.request({ model, messages: [response.message] }))
      expect(prepared.body.input).toEqual([
        {
          type: "message",
          id: "msg_refusal",
          role: "assistant",
          status: "completed",
          content: [{ type: "output_text", text: "I can't help with that." }],
        },
      ])
    }),
  )

  it.effect("reads standard Open Responses options", () =>
    Effect.gen(function* () {
      const model = openaiCompatible({
        apiKey: "test-key",
        baseURL: "https://responses.example.test/v1",
        reasoningEffort: "low",
        store: true,
        metadata: { environment: "test" },
        safetyIdentifier: "user_123",
        streamOptions: { includeObfuscation: false },
        topLogprobs: 3,
        truncation: "auto",
        serviceTier: "provider-tier",
        allowedTools: { toolNames: ["lookup"] },
        maxToolCalls: 2,
        parallelToolCalls: false,
      }).model("example-model", { api: "responses" })
      const prepared = yield* compileRequest(
        ai.request({
          model,
          prompt: "Think.",
          presencePenalty: 0.2,
          frequencyPenalty: -0.1,
          tools: [ToolDefinition.make({ name: "lookup", description: "Lookup data", inputSchema: { type: "object" } })],
        }),
      )

      expect(prepared.body).toMatchObject({
        reasoning: { effort: "low" },
        store: true,
        metadata: { environment: "test" },
        safety_identifier: "user_123",
        stream_options: { include_obfuscation: false },
        top_logprobs: 3,
        presence_penalty: 0.2,
        frequency_penalty: -0.1,
        truncation: "auto",
        service_tier: "provider-tier",
        tool_choice: {
          type: "allowed_tools",
          mode: "auto",
          tools: [{ type: "function", name: "lookup" }],
        },
        max_tool_calls: 2,
        parallel_tool_calls: false,
      })
    }),
  )

  it.effect("does not interpret OpenAI hosted-tool items", () =>
    Effect.gen(function* () {
      const model = openaiCompatible({
        apiKey: "test-key",
        baseURL: "https://responses.example.test/v1",
        provider: "example",
      }).model("example-model", { api: "responses" })
      const response = yield* generateResponse(ai.request({ model, prompt: "Search." })).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              {
                type: "response.output_item.done",
                item: { type: "web_search_call", id: "ws_1", status: "completed", action: { query: "news" } },
              },
              { type: "response.completed", response: { id: "resp_1" } },
            ),
          ),
        ),
      )

      expect(response.toolCalls).toEqual([])
      expect(response.events.find((event) => event.type === "finish")).toMatchObject({
        native: { example: { responseId: "resp_1" } },
      })
    }),
  )

  it.effect("sends a Responses HTTP request with { api: 'responses' } while defaulting to Chat Completions", () =>
    Effect.gen(function* () {
      const provider = openaiCompatible({
        apiKey: "test-key",
        baseURL: "https://responses.example.test/v1",
        provider: "example",
      })
      const chat = provider.model("example-model")
      const responses = provider.model("example-model", { api: "responses" })

      expect(chat.api.name).toBe("chat-completions")
      expect(responses.api.name).toBe("responses")

      const calls: Array<Call> = []
      yield* ai
        .generate({ model: responses, system: "Be brief.", prompt: "Say hello." })
        .pipe(
          Effect.provide(
            dynamicResponse((input) =>
              observe(calls, input).pipe(
                Effect.as(
                  input.respond(
                    sseEvents(
                      { type: "response.output_text.delta", item_id: "msg_1", delta: "Hi" },
                      { type: "response.completed", response: { id: "resp_1" } },
                    ),
                    { headers: { "content-type": "text/event-stream" } },
                  ),
                ),
              ),
            ),
          ),
        )

      expect(calls).toHaveLength(1)
      expect(calls[0]?.method).toBe("POST")
      expect(calls[0]?.url).toBe("https://responses.example.test/v1/responses")
      expect(JSON.parse(calls[0]?.body ?? "{}")).toEqual({
        model: "example-model",
        input: [
          { type: "message", role: "developer", content: "Be brief." },
          { type: "message", role: "user", content: [{ type: "input_text", text: "Say hello." }] },
        ],
        stream: true,
        store: false,
        include: ["reasoning.encrypted_content"],
      })
    }),
  )

  it.effect("requires baseURL when selecting Responses", () =>
    Effect.sync(() => {
      expect(() =>
        openaiCompatible({ apiKey: "test-key" } as unknown as {
          readonly apiKey: string
          readonly baseURL: string
        }).model("example-model", { api: "responses" }),
      ).toThrow("OpenAI-compatible providers require a baseURL")
    }),
  )
})
