import { expect } from "bun:test"
import { Effect, Stream } from "effect"
import { AI, ai } from "../../src/effect.js"
import { Azure } from "../../src/providers/azure.js"
import { OpenAI } from "../../src/providers/openai.js"
import { testEffect } from "../lib/effect.js"
import { dynamicResponse, fixedResponse } from "../lib/http.js"
import { sseEvents } from "../lib/sse.js"
import { session, through } from "../lib/websocket.js"

const checkpoint = { type: "compaction", id: "cmp_1", encrypted_content: "opaque" }
const request = ai.request({
  model: OpenAI.openai({ apiKey: "fixture" }).model("fixture"),
  prompt: "hello",
})
const trigger = { mechanism: "trigger" } as const

testEffect(
  dynamicResponse(({ request, text, respond }) =>
    Effect.sync(() => {
      expect(new URL(request.url).pathname).toBe("/v1/responses")
      expect(new URL(request.url).searchParams.get("trace")).toBe("request")
      expect(request.headers.authorization).toBe("Bearer fixture")
      expect(request.headers["chatgpt-account-id"]).toBe("fixture-account")
      expect(request.headers["x-beta-features"]).toBe("remote_compaction_v2")
      const body = JSON.parse(text)
      expect(body).toMatchObject({
        model: "fixture",
        stream: true,
        store: true,
        parallel_tool_calls: false,
        prompt_cache_key: "session-key",
        service_tier: "priority",
        reasoning: { effort: "high", summary: "auto" },
        context_management: [{ type: "compaction" }],
        max_tool_calls: 1,
        tool_choice: "required",
        text: { verbosity: "high", format: { type: "json_object" } },
        prompt_cache_retention: "24h",
        prompt_cache_options: { mode: "session", ttl: "1h" },
        input: [
          { role: "developer", content: "Keep the context" },
          { role: "user", content: [{ type: "input_text", text: "hello" }] },
          { type: "compaction_trigger" },
        ],
      })
      expect(body.instructions).toBeUndefined()
      expect(body.tools).toHaveLength(1)
      expect(body.tools[0].name).toBe("lookup")
      expect(body.max_output_tokens).toBeUndefined()
      expect(body.previous_response_id).toBeUndefined()
      return respond(
        sseEvents({
          type: "response.completed",
          response: {
            id: "resp_1",
            output: [checkpoint],
            usage: {
              input_tokens: 100,
              input_tokens_details: { cached_tokens: 40 },
              output_tokens: 5,
              total_tokens: 105,
            },
          },
        }),
        { headers: { "content-type": "text/event-stream" } },
      )
    }),
  ),
).effect("trigger keeps request controls, configured deployment, and supplied subscription headers", () =>
  Effect.gen(function* () {
    const calls: string[] = []
    const input = ai.request({
      model: request.model,
      system: "Keep the context",
      prompt: "hello",
      affinity: "session-key",
      tools: [{ name: "lookup", description: "Lookup", inputSchema: { type: "object", properties: {} } }],
      toolChoice: { type: "tool", name: "lookup" },
      native: {
        store: true,
        reasoningEffort: "high",
        reasoningSummary: "auto",
        contextManagement: [{ type: "compaction" }],
        parallelToolCalls: false,
        maxToolCalls: 1,
        textVerbosity: "low",
      },
      http: {
        headers: { "chatgpt-account-id": "fixture-account", "x-beta-features": "remote_compaction_v2" },
        query: { trace: "request" },
        body: {
          service_tier: "priority",
          prompt_cache_retention: "24h",
          prompt_cache_options: { mode: "session", ttl: "1h" },
          store: true,
          text: { verbosity: "high", format: { type: "json_object" } },
          tool_choice: "required",
        },
      },
    })
    const original = input
    const result = yield* ai.compact(input, {
      ...trigger,
      http: (request, next) => {
        calls.push("http")
        return next(request)
      },
    })
    expect(result.checkpoint).toMatchObject({
      type: "compaction",
      provider: "openai",
      id: "cmp_1",
      encrypted: "opaque",
    })
    expect(result.responseID).toBe("resp_1")
    expect(result.usage).toMatchObject({
      inputTokens: 100,
      outputTokens: 5,
      totalTokens: 105,
      cacheReadInputTokens: 40,
    })
    expect(input).toEqual(original)
    expect(calls).toEqual(["http"])
  }),
)

testEffect(
  dynamicResponse(({ text, respond }) =>
    Effect.sync(() => {
      expect(JSON.parse(text).text).toEqual({ verbosity: "low", format: { type: "json_object" } })
      return respond(sseEvents({ type: "response.completed", response: { id: "resp_1", output: [checkpoint] } }), {
        headers: { "content-type": "text/event-stream" },
      })
    }),
  ),
).effect("keeps explicit verbosity on a trigger checkpoint for prompt cache reuse", () =>
  ai.compact(
    ai.request({
      model: OpenAI.openai({ apiKey: "fixture" }).model("gpt-5.5"),
      prompt: "Hello.",
      native: { textVerbosity: "low" },
      http: { body: { text: { format: { type: "json_object" } } } },
    }),
    trigger,
  ),
)

testEffect(
  dynamicResponse(({ text, respond }) =>
    Effect.sync(() => {
      const body = JSON.parse(text)
      expect(body.text).toEqual({ verbosity: "high", format: { type: "json_object" } })
      expect(body.max_output_tokens).toBe(20_000)
      return respond(sseEvents({ type: "response.completed", response: { id: "resp_1", output: [checkpoint] } }), {
        headers: { "content-type": "text/event-stream" },
      })
    }),
  ),
).effect("keeps the effective body-overlay verbosity and text formatting", () =>
  ai.compact(
    ai.request({
      model: OpenAI.openai({ apiKey: "fixture" }).model("gpt-5.5"),
      prompt: "Hello.",
      maxTokens: 20_000,
      native: { textVerbosity: "low" },
      http: { body: { text: { verbosity: "high", format: { type: "json_object" } } } },
    }),
    trigger,
  ),
)

testEffect(
  dynamicResponse(({ text, respond }) =>
    Effect.sync(() => {
      expect(JSON.parse(text).max_output_tokens).toBe(128)
      return respond(JSON.stringify({ error: { message: "max_output_tokens must be at least 20000" } }), {
        status: 400,
        headers: { "content-type": "application/json" },
      })
    }),
  ),
).effect("passes configured output limits through and leaves rejection to the provider", () =>
  Effect.gen(function* () {
    const error = yield* ai
      .compact(
        ai.request({
          model: OpenAI.openai({ apiKey: "fixture" }).model("gpt-5.5"),
          prompt: "Hello.",
          maxTokens: 128,
        }),
        trigger,
      )
      .pipe(Effect.flip)
    expect(error.message).toContain("at least 20000")
  }),
)

const idless = { type: "compaction", encrypted_content: "opaque" }
testEffect(
  fixedResponse(
    sseEvents(
      {
        type: "response.output_item.done",
        output_index: 0,
        item: { type: "function_call", id: "fc_1", name: "unexpected", arguments: "not JSON" },
      },
      { type: "response.output_text.delta", delta: "do not expose this" },
      { type: "response.output_item.added", output_index: 1, item: { type: "compaction" } },
      { type: "response.output_item.done", output_index: 1, item: idless },
      { type: "response.output_item.done", output_index: 1, item: idless },
      {
        type: "response.completed",
        response: {
          id: "resp_1",
          output: [{ type: "function_call", id: "fc_1", name: "unexpected", arguments: "not JSON" }, idless],
        },
      },
    ),
  ),
).effect("correlates an ID-less checkpoint across repeated events and ignores other output", () =>
  Effect.gen(function* () {
    const result = yield* ai.compact(request, trigger)
    expect(result.checkpoint.encrypted).toBe("opaque")
    expect(result.checkpoint.id).toBeString()
    expect("message" in result).toBe(false)
  }),
)

for (const [name, events] of Object.entries({
  missing: [{ type: "response.completed", response: { id: "resp_1", output: [] } }],
  multiple: [
    { type: "response.completed", response: { id: "resp_1", output: [checkpoint, { ...checkpoint, id: "cmp_2" }] } },
  ],
  duplicateSlots: [{ type: "response.completed", response: { id: "resp_1", output: [checkpoint, checkpoint] } }],
  overlappingSlot: [
    { type: "response.output_item.added", output_index: 0, item: { type: "compaction", id: "cmp_1" } },
    { type: "response.output_item.added", output_index: 0, item: { type: "compaction", id: "cmp_2" } },
    { type: "response.output_item.done", output_index: 0, item: checkpoint },
    { type: "response.output_item.done", output_index: 0, item: idless },
    { type: "response.completed", response: { id: "resp_1", output: [] } },
  ],
  malformed: [
    { type: "response.completed", response: { id: "resp_1", output: [{ type: "compaction", id: "cmp_1" }] } },
  ],
  noResponseID: [{ type: "response.completed", response: { output: [checkpoint] } }],
  incomplete: [
    { type: "response.output_item.done", item: checkpoint },
    { type: "response.incomplete", response: { id: "resp_1", incomplete_details: { reason: "max_output_tokens" } } },
  ],
  failed: [
    { type: "response.output_item.done", item: checkpoint },
    { type: "response.failed", response: { id: "resp_1", error: { code: "server_error", message: "failed" } } },
  ],
})) {
  const wire = events.map((event) => ({ ...event, fixture_extra: "preserved" }))
  testEffect(
    fixedResponse(sseEvents(...wire), { headers: { "content-type": "text/event-stream", "x-fixture": "preserved" } }),
  ).effect(`rejects ${name} checkpoint response and preserves original error context`, () =>
    Effect.gen(function* () {
      const error = yield* ai.compact(request, trigger).pipe(Effect.flip)
      expect(error.reason.body).toBe(JSON.stringify(wire.at(-1)))
      expect(error.reason.http).toMatchObject({ status: 200, headers: { "x-fixture": "preserved" } })
    }),
  )
}

testEffect(fixedResponse(sseEvents({ type: "response.output_item.done", item: checkpoint }))).effect(
  "rejects clean EOF without response.completed",
  () =>
    Effect.gen(function* () {
      const error = yield* ai.compact(request, trigger).pipe(Effect.flip)
      expect(error.reason._tag).toBe("Provider")
    }),
)
for (const body of [{ input: [] }, { previous_response_id: "stale" }, { stream: false }]) {
  testEffect(dynamicResponse(() => Effect.die("Must reject before sending"))).effect(
    `rejects caller-supplied ${Object.keys(body)[0]} before sending trigger`,
    () =>
      Effect.gen(function* () {
        const error = yield* ai.compact({ ...request, http: { body } }, trigger).pipe(Effect.flip)
        expect(error.reason._tag).toBe("InvalidRequest")
      }),
  )
}

testEffect(dynamicResponse(() => Effect.die("Must reject before sending"))).effect(
  "endpoint support does not grant trigger support, including for untyped callers",
  () =>
    Effect.gen(function* () {
      const client = yield* AI.Service
      const unsupported = ai.request({
        model: Azure.azure({ resourceName: "fixture" }).model("fixture"),
        prompt: "Hello",
      })
      expect(ai.canCompact(unsupported)).toBe(true)
      expect(ai.canCompact(unsupported, trigger)).toBe(false)
      // @ts-expect-error Exercise untyped consumers; the service must reject before sending.
      const serviceError = yield* client.compact(unsupported, trigger).pipe(Effect.flip)
      expect(serviceError.reason._tag).toBe("Unsupported")
      // @ts-expect-error Exercise an unknown mechanism supplied by JavaScript.
      const error = yield* ai.compact(request, { mechanism: "other" }).pipe(Effect.flip)
      expect(error.reason._tag).toBe("InvalidRequest")
    }),
)

testEffect(fixedResponse("must not use HTTP")).effect(
  "invalid checkpoint output is rejected before acknowledging channel completion",
  () =>
    Effect.gen(function* () {
      let completed = 0
      const operation = ai.compact(request, { mechanism: "trigger", webSocket: session }).pipe(
        Effect.provideContext(
          through({
            execute: () =>
              Effect.succeed({
                frames: Stream.make(
                  JSON.stringify({
                    type: "response.completed",
                    response: { id: "resp_1", output: [] },
                  }),
                ),
                complete: Effect.sync(() => {
                  completed++
                }),
              }),
          }),
        ),
      )
      const error = yield* operation.pipe(Effect.flip)
      expect(error.reason._tag).toBe("InvalidOutput")
      expect(completed).toBe(0)
    }),
)
