import { internal } from "../../src/api-internal.js"
import { describe, expect } from "bun:test"
import { Effect } from "effect"
import { ai, StreamEvent, Message } from "../../src/effect.js"
import { Meta } from "../../src/providers/meta.js"
import { OpenAI } from "../../src/providers/openai.js"
import { openaiCompatible } from "../../src/providers/openai-compatible.js"
import { compileRequest } from "../../src/route/client.js"
import { it } from "../lib/effect.js"
import { fixedResponse } from "../lib/http.js"
import { sseEvents } from "../lib/sse.js"
import { generateResponse } from "../lib/response.js"

for (const model of [
  OpenAI.openai({ apiKey: "test-key" }).model("example-model"),
  openaiCompatible({ apiKey: "test-key", baseURL: "https://responses.example.test/v1" }).model("example-model", {
    api: "responses",
  }),
]) {
  describe(`${internal(model.api).protocol.id} message replay`, () => {
    const key = model.api.metadataKey ?? "openresponses"

    it.effect("marks assistant text completed regardless of stored status", () =>
      Effect.gen(function* () {
        const prepared = yield* compileRequest(
          ai.request({
            model,
            messages: [
              ...[undefined, "in_progress", "incomplete", "completed"].map((status, index) =>
                Message.make({
                  role: "assistant",
                  native: { [key]: { status } },
                  content: [
                    {
                      type: "text",
                      text: `Saved ${index}`,
                      native: { [key]: { itemId: `msg_${index}`, phase: "commentary", status } },
                    },
                    {
                      type: "text",
                      text: `Final ${index}`,
                      native: { [key]: { itemId: `msg_final_${index}`, phase: "final_answer", status } },
                    },
                  ],
                }),
              ),
              Message.make({
                role: "user",
                content: [{ type: "text", text: "Continue" }],
                native: { [key]: { status: "incomplete" } },
              }),
            ],
          }),
        )
        expect(prepared.body.input).toEqual([
          ...[0, 1, 2, 3].flatMap((index) => [
            {
              type: "message",
              role: "assistant",
              id: `msg_${index}`,
              phase: "commentary",
              status: "completed",
              content: [{ type: "output_text", text: `Saved ${index}` }],
            },
            {
              type: "message",
              role: "assistant",
              id: `msg_final_${index}`,
              phase: "final_answer",
              status: "completed",
              content: [{ type: "output_text", text: `Final ${index}` }],
            },
          ]),
          { type: "message", role: "user", status: "incomplete", content: [{ type: "input_text", text: "Continue" }] },
        ])
      }),
    )

    it.effect("replays truncated text as completed while retaining the response finish reason", () =>
      Effect.gen(function* () {
        const response = yield* generateResponse(ai.request({ model, prompt: "Respond" })).pipe(
          Effect.provide(
            fixedResponse(
              sseEvents(
                {
                  type: "response.output_item.added",
                  item: { type: "message", id: "msg_partial", status: "in_progress" },
                },
                { type: "response.output_text.delta", item_id: "msg_partial", delta: "The next step is" },
                {
                  type: "response.output_item.done",
                  item: {
                    type: "message",
                    id: "msg_partial",
                    status: "incomplete",
                    content: [{ type: "output_text", text: "The next step is" }],
                  },
                },
                {
                  type: "response.incomplete",
                  response: { status: "incomplete", incomplete_details: { reason: "max_output_tokens" } },
                },
              ),
            ),
          ),
        )
        expect(response.finish.reason).toBe("length")
        expect(response.events.filter((event) => event.type === "text-end")).toHaveLength(1)
        const prepared = yield* compileRequest(
          ai.request({ model, messages: [response.message, Message.user("Continue")] }),
        )
        expect(prepared.body.input).toEqual([
          {
            type: "message",
            role: "assistant",
            id: "msg_partial",
            status: "completed",
            content: [{ type: "output_text", text: "The next step is" }],
          },
          { type: "message", role: "user", content: [{ type: "input_text", text: "Continue" }] },
        ])
      }),
    )
  })
}

describe("Responses replay of commentary after a tool call in the same turn", () => {
  const compatible = openaiCompatible({ apiKey: "test-key", baseURL: "https://responses.example.test/v1" })
  const call = (key: string, id: string, input: Record<string, unknown>) => ({
    type: "tool-call" as const,
    id,
    name: "execute",
    input,
    native: { [key]: { itemId: `fc_${id}` } },
  })
  const commentary = (key: string, id: string, text: string) => ({
    type: "text" as const,
    text,
    native: { [key]: { itemId: id, phase: "commentary" } },
  })

  for (const [model, keepsPhase] of [
    [Meta.meta({ apiKey: "test-key" }).model("muse-ember-1.0", { api: "responses" }), false],
    [OpenAI.openai({ apiKey: "test-key" }).model("muse-ember-1.0"), false],
    [compatible.model("meta/muse-spark-1.3", { api: "responses" }), false],
    [OpenAI.openai({ apiKey: "test-key" }).model("gpt-6.1"), true],
    [compatible.model("example-model", { api: "responses" }), true],
  ] as const) {
    it.effect(`${keepsPhase ? "keeps" : "drops"} the phase for ${internal(model.api).protocol.id} ${model.id}`, () =>
      Effect.gen(function* () {
        const key = model.api.metadataKey ?? "openresponses"
        const prepared = yield* compileRequest(
          ai.request({
            model,
            messages: [
              Message.user("Check the fillet"),
              Message.make({
                role: "assistant",
                content: [
                  commentary(key, "msg_before", "Reading the schematic."),
                  call(key, "call_a", {}),
                  commentary(key, "msg_after", "Checking the fillet."),
                  call(key, "call_b", { code: "1" }),
                ],
              }),
              Message.make({
                role: "tool",
                content: [
                  { type: "tool-result", id: "call_a", name: "execute", result: { type: "error", value: "Bad input" } },
                  { type: "tool-result", id: "call_b", name: "execute", result: { type: "text", value: "1" } },
                ],
              }),
            ],
          }),
        )
        expect(prepared.body.input.slice(1)).toEqual([
          {
            type: "message",
            role: "assistant",
            id: "msg_before",
            phase: "commentary",
            status: "completed",
            content: [{ type: "output_text", text: "Reading the schematic." }],
          },
          {
            type: "function_call",
            id: "fc_call_a",
            call_id: "call_a",
            name: "execute",
            arguments: "{}",
            status: "completed",
          },
          {
            type: "message",
            role: "assistant",
            id: "msg_after",
            ...(keepsPhase ? { phase: "commentary" } : {}),
            status: "completed",
            content: [{ type: "output_text", text: "Checking the fillet." }],
          },
          {
            type: "function_call",
            id: "fc_call_b",
            call_id: "call_b",
            name: "execute",
            arguments: '{"code":"1"}',
            status: "completed",
          },
          { type: "function_call_output", call_id: "call_a", output: "Bad input" },
          { type: "function_call_output", call_id: "call_b", output: "1" },
        ])
      }),
    )
  }
})
