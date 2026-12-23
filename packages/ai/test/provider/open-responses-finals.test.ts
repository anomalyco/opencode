import { describe, expect } from "bun:test"
import { Effect } from "effect"
import { ai, StreamEvent } from "../../src/effect.js"
import { OpenResponses } from "../../src/protocols/open-responses.js"
import { openaiCompatible } from "../../src/providers/openai-compatible.js"
import { compileRequest } from "../../src/route/client.js"
import { it } from "../lib/effect.js"
import { fixedResponse } from "../lib/http.js"
import { sseEvents } from "../lib/sse.js"
import { generateResponse } from "../lib/response.js"

const request = ai.request({
  model: openaiCompatible({ apiKey: "test-key", baseURL: "https://responses.example.test/v1" }).model("example-model", {
    api: "responses",
  }),
  prompt: "Respond.",
})
const completed = { type: "response.completed", response: { id: "resp_1" } }
const generate = (...events: OpenResponses.Event[]) =>
  generateResponse(request).pipe(Effect.provide(fixedResponse(sseEvents(...events))))

describe("Open Responses completed item text", () => {
  ;["Draft expanded", "D", "Replacement", ""].forEach((text) => {
    it.effect(`replaces streamed text with completed item text ${JSON.stringify(text)}`, () =>
      Effect.gen(function* () {
        const response = yield* generate(
          { type: "response.output_item.added", item: { type: "message", id: "msg_1", phase: "commentary" } },
          { type: "response.output_text.delta", item_id: "msg_1", delta: "Draft" },
          { type: "response.output_text.done", item_id: "msg_1", text: "Part final" },
          {
            type: "response.output_item.done",
            item: { type: "message", id: "msg_1", phase: "final_answer", content: [{ type: "output_text", text }] },
          },
          completed,
        )
        expect(response.text).toBe(text)
        expect(response.events.filter((event) => event.type === "text-delta").map((event) => event.text)).toEqual([
          "Draft",
        ])
        expect(response.events.filter((event) => event.type === "text-end")).toEqual([
          {
            type: "text-end",
            id: "msg_1",
            text,
            native: { "openai-compatible": { itemId: "msg_1", phase: "final_answer" } },
          },
        ])
      }),
    )
  })

  it.effect("joins completed text and refusal parts without streamed text", () =>
    Effect.gen(function* () {
      const response = yield* generate(
        { type: "response.output_item.added", item: { type: "message", id: "msg_1" } },
        {
          type: "response.output_item.done",
          item: {
            type: "message",
            id: "msg_1",
            content: [
              { type: "output_text", text: "Answer. " },
              { type: "refusal", refusal: "Cannot help." },
            ],
          },
        },
        completed,
      )
      expect(response.text).toBe("Answer. Cannot help.")
      expect(response.events.filter((event) => event.type === "text-start")).toHaveLength(1)
      expect(response.events.filter((event) => event.type === "text-end")).toHaveLength(1)
    }),
  )

  it.effect("does not create an empty text fragment for an empty completed message", () =>
    Effect.gen(function* () {
      const response = yield* generate(
        { type: "response.output_item.added", item: { type: "message", id: "msg_1" } },
        { type: "response.output_text.done", item_id: "msg_1", text: "" },
        {
          type: "response.output_item.done",
          item: { type: "message", id: "msg_1", content: [{ type: "output_text", text: "" }] },
        },
        completed,
      )
      expect(response.message.content).toEqual([])
      expect(response.events.filter((event) => event.type === "text-start")).toEqual([])
    }),
  )
})

describe("Open Responses completed item reasoning", () => {
  it.effect("streams raw reasoning deltas without repeating the final text", () =>
    Effect.gen(function* () {
      const response = yield* generate(
        { type: "response.output_item.added", item: { type: "reasoning", id: "rs_1" } },
        { type: "response.reasoning_text.delta", item_id: "rs_1", delta: "Think" },
        { type: "response.reasoning_text.delta", item_id: "rs_1", delta: "ing" },
        { type: "response.reasoning_text.done", item_id: "rs_1", text: "Thinking" },
        { type: "response.output_item.done", item: { type: "reasoning", id: "rs_1" } },
        completed,
      )
      expect(response.events.filter((event) => event.type === "reasoning-delta").map((event) => event.text)).toEqual([
        "Think",
        "ing",
      ])
      expect(response.reasoning).toBe("Thinking")
    }),
  )
  ;[
    { name: "a corrected final", extra: [], deltas: ["Th"], text: "Thinking" },
    {
      name: "a corrected final and a done-only second part",
      extra: [{ type: "response.reasoning_text.done", item_id: "rs_1", content_index: 1, text: "More" }],
      deltas: ["Th", "More"],
      text: "Thinking\n\nMore",
    },
  ].forEach((fixture) => {
    it.effect(`saves raw reasoning with ${fixture.name} without repeating deltas`, () =>
      Effect.gen(function* () {
        const response = yield* generate(
          { type: "response.output_item.added", item: { type: "reasoning", id: "rs_1" } },
          { type: "response.reasoning_text.delta", item_id: "rs_1", content_index: 0, delta: "Th" },
          { type: "response.reasoning_text.done", item_id: "rs_1", content_index: 0, text: "Thinking" },
          ...fixture.extra,
          { type: "response.output_item.done", item: { type: "reasoning", id: "rs_1" } },
          completed,
        )
        const deltas = response.events.filter((event) => event.type === "reasoning-delta")
        expect(deltas.map((event) => event.text)).toEqual(fixture.deltas)
        expect(response.reasoning).toBe(fixture.text)
      }),
    )
  })

  it.effect("keeps raw text out of saved and replayed summary fragments", () =>
    Effect.gen(function* () {
      const summary = [
        { type: "summary_text", text: "First" },
        { type: "summary_text", text: "Second" },
      ]
      const response = yield* generate(
        { type: "response.output_item.added", item: { type: "reasoning", id: "rs_1" } },
        { type: "response.reasoning_summary_text.delta", item_id: "rs_1", summary_index: 0, delta: "First" },
        { type: "response.reasoning_text.delta", item_id: "rs_1", content_index: 0, delta: "Raw" },
        { type: "response.reasoning_summary_text.delta", item_id: "rs_1", summary_index: 1, delta: "Second" },
        { type: "response.output_item.done", item: { type: "reasoning", id: "rs_1", summary } },
        completed,
      )
      expect(response.reasoning).toBe("FirstSecond")
      const replay = yield* compileRequest(ai.request({ model: request.model, messages: [response.message] }))
      expect(replay.body.input).toMatchObject([{ type: "reasoning", id: "rs_1", summary }])
    }),
  )
  ;[
    {
      first: { type: "response.reasoning_text.delta", delta: "Thinking" },
      last: "response.reasoning_summary_text.done",
    },
    { first: { type: "response.reasoning.delta", delta: "Thinking" }, last: "response.reasoning_text.done" },
    { first: { type: "response.reasoning_text.done", text: "" }, last: "response.reasoning_text.done" },
  ].forEach(({ first, last }) => {
    it.effect(`emits one delta for ${first.type} followed by ${last}`, () =>
      Effect.gen(function* () {
        const response = yield* generate(
          { type: "response.output_item.added", item: { type: "reasoning", id: "rs_1" } },
          { ...first, item_id: "rs_1" },
          { type: last, item_id: "rs_1", text: "Thinking" },
          { type: "response.output_item.done", item: { type: "reasoning", id: "rs_1" } },
          completed,
        )
        const deltas = response.events.filter((event) => event.type === "reasoning-delta")
        expect(deltas.map((event) => event.text)).toEqual(["Thinking"])
        expect(response.reasoning).toBe("Thinking")
      }),
    )
  })

  it.effect("prefers completed content over part finals and part finals over streamed summaries", () =>
    Effect.gen(function* () {
      for (const text of ["Completed", "Thinking", ""]) {
        const response = yield* generate(
          { type: "response.output_item.added", item: { type: "reasoning", id: "rs_1" } },
          { type: "response.reasoning_summary_text.delta", item_id: "rs_1", delta: "Draft" },
          { type: "response.reasoning_text.delta", item_id: "rs_1", delta: "Th" },
          { type: "response.reasoning_text.done", item_id: "rs_1", text: "Thinking" },
          {
            type: "response.output_item.done",
            item: { type: "reasoning", id: "rs_1", summary: [], content: [{ type: "reasoning_text", text }] },
          },
          completed,
        )
        expect(response.reasoning).toBe(text || "Thinking")
        const replay = yield* compileRequest(ai.request({ model: request.model, messages: [response.message] }))
        expect(replay.body.input).toMatchObject([{ summary: [{ text: text || "Thinking" }] }])
      }
    }),
  )
  ;[
    {
      name: "summary",
      summary: [
        { type: "summary_text", text: "Final" },
        { type: "summary_text", text: "summary" },
      ],
      content: [{ type: "reasoning_text", text: "Raw" }],
      text: "Final\n\nsummary",
    },
    {
      name: "raw text",
      summary: [
        { type: "summary_text", text: "" },
        { type: "summary_text", text: "" },
      ],
      content: [{ type: "reasoning_text", text: "Raw" }],
      text: "Raw",
    },
    {
      name: "part final",
      summary: [
        { type: "summary_text", text: "" },
        { type: "summary_text", text: "" },
      ],
      content: [
        { type: "reasoning_text", text: "" },
        { type: "reasoning_text", text: "" },
      ],
      text: "Part final",
    },
  ].forEach((fixture) => {
    it.effect(`uses ${fixture.name} at item completion`, () =>
      Effect.gen(function* () {
        const response = yield* generate(
          { type: "response.output_item.added", item: { type: "reasoning", id: "rs_1" } },
          { type: "response.reasoning_summary_text.delta", item_id: "rs_1", delta: "Draft" },
          { type: "response.reasoning_summary_text.done", item_id: "rs_1", text: "Part final" },
          {
            type: "response.output_item.done",
            item: {
              type: "reasoning",
              id: "rs_1",
              summary: fixture.summary,
              content: fixture.content,
              encrypted_content: "encrypted",
            },
          },
          completed,
        )
        expect(response.reasoning).toBe(fixture.text)
        expect(response.events.filter((event) => event.type === "reasoning-end")).toHaveLength(1)
        expect(response.message.content.find((part) => part.type === "reasoning")?.native).toEqual({
          "openai-compatible": { itemId: "rs_1", reasoningEncryptedContent: "encrypted" },
        })
      }),
    )
  })

  it.effect("replaces only the still-open summary without repeating earlier text", () =>
    Effect.gen(function* () {
      const response = yield* generate(
        { type: "response.output_item.added", item: { type: "reasoning", id: "rs_1" } },
        { type: "response.reasoning_summary_text.delta", item_id: "rs_1", summary_index: 0, delta: "First " },
        { type: "response.reasoning_summary_part.added", item_id: "rs_1", summary_index: 1 },
        { type: "response.reasoning_summary_text.delta", item_id: "rs_1", summary_index: 1, delta: "draft" },
        {
          type: "response.output_item.done",
          item: {
            type: "reasoning",
            id: "rs_1",
            summary: [
              { type: "summary_text", text: "First " },
              { type: "summary_text", text: "final" },
            ],
          },
        },
        completed,
      )
      expect(response.reasoning).toBe("First final")
      expect(response.events.filter((event) => event.type === "reasoning-end").map((event) => event.text)).toEqual([
        undefined,
        "final",
      ])
    }),
  )
})
;["response.completed", "response.incomplete"].forEach((type) => {
  it.effect(`keeps streamed output and reconciles reasoning finals on ${type} without item completion`, () =>
    Effect.gen(function* () {
      const response = yield* generate(
        { type: "response.output_item.added", item: { type: "message", id: "msg_1" } },
        { type: "response.output_text.delta", item_id: "msg_1", content_index: 0, delta: "Hel" },
        { type: "response.output_text.delta", item_id: "msg_1", content_index: 1, delta: "world" },
        { type: "response.output_text.done", item_id: "msg_1", content_index: 0, text: "Hello " },
        {
          type: "response.content_part.done",
          item_id: "msg_1",
          content_index: 0,
          part: { type: "output_text", text: "Hello " },
        },
        { type: "response.output_item.added", item: { type: "reasoning", id: "rs_1" } },
        { type: "response.reasoning_summary_text.delta", item_id: "rs_1", delta: "Draft" },
        { type: "response.reasoning_summary_text.done", item_id: "rs_1", text: "Part final" },
        {
          type: "response.reasoning_summary_part.done",
          item_id: "rs_1",
          summary_index: 0,
          part: { type: "summary_text", text: "Part final" },
        },
        {
          type,
          response: {
            id: "resp_1",
            incomplete_details: type === "response.incomplete" ? { reason: "max_output_tokens" } : undefined,
          },
        },
      )
      expect(response.text).toBe("Helworld")
      expect(response.reasoning).toBe("Part final")
      expect(response.events.filter((event) => event.type === "text-end").map((event) => event.text)).toEqual([
        undefined,
      ])
      expect(response.events.filter((event) => event.type === "reasoning-end").map((event) => event.text)).toEqual([
        "Part final",
      ])
    }),
  )
})

describe("Open Responses completed tool finalization", () => {
  it.effect("skips tool recovery and finishAll on response.completed with max_output_tokens", () =>
    Effect.gen(function* () {
      const response = yield* generate(
        {
          type: "response.output_item.added",
          output_index: 0,
          item: { type: "function_call", id: "fc_1", call_id: "call_1", name: "lookup", arguments: "" },
        },
        { type: "response.function_call_arguments.delta", item_id: "fc_1", delta: '{"q":"a"}' },
        {
          type: "response.completed",
          response: {
            id: "resp_1",
            incomplete_details: { reason: "max_output_tokens" },
            output: [{ type: "function_call", id: "fc_1", call_id: "call_1", name: "lookup", arguments: '{"q":"a"}' }],
          },
        },
      )
      expect(response.toolCalls).toEqual([])
      expect(response.finish).toEqual({ reason: "length", raw: "max_output_tokens" })
    }),
  )

  it.effect("still flushes pending tools on response.completed when incomplete_details.reason is null", () =>
    Effect.gen(function* () {
      const response = yield* generate(
        {
          type: "response.output_item.added",
          output_index: 0,
          item: { type: "function_call", id: "fc_1", call_id: "call_1", name: "lookup", arguments: "" },
        },
        { type: "response.function_call_arguments.delta", item_id: "fc_1", delta: '{"q":"a"}' },
        {
          type: "response.completed",
          response: {
            id: "resp_1",
            incomplete_details: { reason: null },
          },
        },
      )
      expect(response.toolCalls).toEqual([
        expect.objectContaining({
          type: "tool-call",
          id: "call_1",
          name: "lookup",
          input: { q: "a" },
          native: { "openai-compatible": { itemId: "fc_1" } },
        }),
      ])
      expect(response.finish).toEqual({ reason: "tool-calls" })
    }),
  )
})
