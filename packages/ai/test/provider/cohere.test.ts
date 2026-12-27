import { expect, test } from "bun:test"
import { Effect } from "effect"
import { ai, StreamEvent, Media, Message, SystemPart } from "../../src/effect.js"
import { Cohere } from "../../src/providers/cohere.js"
import { compileRequest } from "../../src/route/client.js"
import { it } from "../lib/effect.js"
import { fixedResponse } from "../lib/http.js"
import { sseEvents } from "../lib/sse.js"
import { generateResponse } from "../lib/response.js"

const cohere = Cohere.cohere({ apiKey: "fixture" })

test("Cohere exposes native and compatible endpoints without Core remapping", () => {
  expect(cohere.model("command-a-03-2025").api.baseURL).toBe("https://api.cohere.com/v2")
  expect(cohere.model("command-a-03-2025", { api: "chat-completions" }).api.baseURL).toBe(
    "https://api.cohere.ai/compatibility/v1",
  )
  expect(
    Cohere.model("command-a-03-2025", { apiKey: "fixture", headers: { "X-Test": "yes" }, body: { temperature: 0 } })
      .options?.http,
  ).toMatchObject({ body: { temperature: 0 } })
})

it.effect("Cohere lowers native history, thinking, tools, and sampling", () =>
  Effect.gen(function* () {
    const prepared = yield* compileRequest(
      ai.request({
        model: cohere.model("command-a-reasoning-08-2025"),
        system: [SystemPart.make("Be concise.\nKeep this newline."), SystemPart.make("Second instructions.")],
        messages: [
          Message.user("Lookup Paris"),
          Message.assistant([{ type: "tool-call", id: "lookup-1", name: "lookup", input: { city: "Paris" } }]),
          Message.tool({ id: "lookup-1", name: "lookup", result: { sunny: true } }),
        ],
        tools: [{ name: "lookup", description: "Look up a city", inputSchema: { type: "object", properties: {} } }],
        toolChoice: "required",
        native: { thinking: { tokenBudget: 128 } },
        maxTokens: 2048,
        topP: 0.9,
        topK: 10,
      }),
    )
    expect(prepared.body).toMatchObject({
      model: "command-a-reasoning-08-2025",
      stream: true,
      p: 0.9,
      k: 10,
      max_tokens: 2048,
      thinking: { type: "enabled", token_budget: 128 },
      tool_choice: "REQUIRED",
      messages: [
        {
          role: "system",
          content: [
            { type: "text", text: "Be concise.\nKeep this newline." },
            { type: "text", text: "Second instructions." },
          ],
        },
        { role: "user", content: [{ type: "text", text: "Lookup Paris" }] },
        {
          role: "assistant",
          tool_calls: [{ id: "lookup-1", function: { name: "lookup", arguments: '{"city":"Paris"}' } }],
        },
        { role: "tool", tool_call_id: "lookup-1", content: '{"sunny":true}' },
      ],
    })
  }),
)

it.effect("Cohere compatibility omits unsupported OpenAI fields", () =>
  Effect.gen(function* () {
    const prepared = yield* compileRequest(
      ai.request({
        model: cohere.model("command-a-reasoning-08-2025", { api: "chat-completions" }),
        prompt: "Hello",
        native: { reasoningEffort: "high" },
        maxTokens: 64,
      }),
    )
    expect(prepared.body).toMatchObject({ reasoning_effort: "high", max_tokens: 64, stream: true })
    expect(prepared.body.stream_options).toEqual({ include_usage: true })
    for (const key of ["store", "max_completion_tokens", "parallel_tool_calls", "prompt_cache_key"])
      expect(prepared.body[key]).toBeUndefined()
  }),
)

it.effect("Cohere maps inclusive usage while retaining distinct billed units", () =>
  Effect.gen(function* () {
    const response = yield* generateResponse(
      ai.request({ model: cohere.model("command-a-03-2025"), prompt: "Hi" }),
    ).pipe(
      Effect.provide(
        fixedResponse(
          sseEvents(
            { type: "message-start" },
            { type: "content-start", index: 0, delta: { message: { content: { type: "thinking", thinking: "" } } } },
            { type: "content-delta", index: 0, delta: { message: { content: { thinking: "Think" } } } },
            { type: "content-end", index: 0 },
            { type: "content-start", index: 1, delta: { message: { content: { type: "text", text: "" } } } },
            { type: "content-delta", index: 1, delta: { message: { content: { text: "OK" } } } },
            { type: "content-end", index: 1 },
            {
              type: "message-end",
              delta: {
                finish_reason: "COMPLETE",
                usage: {
                  tokens: { input_tokens: 100, output_tokens: 20, reasoning_tokens: 10 },
                  billed_units: { input_tokens: 30, output_tokens: 15 },
                  cached_tokens: 60,
                },
              },
            },
          ),
        ),
      ),
    )
    expect(response.text).toBe("OK")
    expect(response.reasoning).toBe("Think")
    expect(response.usage).toMatchObject({
      inputTokens: 100,
      nonCachedInputTokens: 40,
      cacheReadInputTokens: 60,
      outputTokens: 20,
      reasoningTokens: 10,
      totalTokens: 120,
      native: { cohere: { billed_units: { input_tokens: 30, output_tokens: 15 } } },
    })
    expect(response.events.filter((event) => event.type === "finish")).toHaveLength(1)
  }),
)

it.effect("Cohere rejects incomplete streams", () =>
  Effect.gen(function* () {
    const error = yield* ai
      .generate(ai.request({ model: cohere.model("command-a-03-2025"), prompt: "Hi" }))
      .pipe(Effect.provide(fixedResponse(sseEvents({ type: "message-start" }))), Effect.flip)
    expect(error.reason).toMatchObject({ _tag: "Provider", problem: "incomplete-stream" })
    expect(error.message).toContain("The provider response ended unexpectedly.")
    expect(error.isRetryable).toBe(true)
  }),
)

it.effect("Cohere ignores unknown stream events but rejects malformed known ones", () =>
  Effect.gen(function* () {
    const generate = (...events: ReadonlyArray<unknown>) =>
      ai
        .generate(ai.request({ model: cohere.model("command-a-03-2025"), prompt: "Hi" }))
        .pipe(Effect.provide(fixedResponse(sseEvents(...events))))
    const response = yield* generate(
      { type: "message-start" },
      { type: "debug", detail: "new event type" },
      { type: "content-delta", index: 0, delta: { message: { content: { text: "OK" } } } },
      { type: "content-end", index: 0 },
      { type: "message-end", delta: { finish_reason: "COMPLETE" } },
    )
    expect(Message.text(response.message)).toBe("OK")

    const error = yield* generate(
      { type: "message-start" },
      { type: "content-delta", delta: { message: { content: { text: "OK" } } } },
      { type: "message-end", delta: { finish_reason: "COMPLETE" } },
    ).pipe(Effect.flip)
    expect(error.reason._tag).toBe("InvalidOutput")
  }),
)

it.effect("Cohere preserves native tool plans in continued history", () =>
  Effect.gen(function* () {
    const response = yield* generateResponse(
      ai.request({ model: cohere.model("command-a-03-2025"), prompt: "Hi" }),
    ).pipe(
      Effect.provide(
        fixedResponse(
          sseEvents(
            { type: "message-start" },
            { type: "tool-plan-delta", delta: { message: { tool_plan: "Look up the weather." } } },
            {
              type: "tool-call-start",
              index: 0,
              delta: { message: { tool_calls: { id: "lookup-1", function: { name: "lookup", arguments: "" } } } },
            },
            {
              type: "tool-call-delta",
              index: 0,
              delta: { message: { tool_calls: { function: { arguments: '{"city":"Paris"}' } } } },
            },
            { type: "tool-call-end", index: 0 },
            { type: "message-end", delta: { finish_reason: "TOOL_CALL" } },
          ),
        ),
      ),
    )
    expect(response.toolCalls[0]?.input).toEqual({ city: "Paris" })
    const prepared = yield* compileRequest(
      ai.request({
        model: cohere.model("command-a-03-2025"),
        messages: [response.message, Message.tool({ id: "lookup-1", name: "lookup", result: { sunny: true } })],
      }),
    )
    expect(prepared.body.messages).toMatchObject([
      { role: "assistant", tool_plan: "Look up the weather.", tool_calls: [{ id: "lookup-1" }] },
      { role: "tool", tool_call_id: "lookup-1" },
    ])
  }),
)

it.effect("Cohere keeps images and text in their original tool results", () =>
  Effect.gen(function* () {
    const url = "https://example.com/second.jpg"
    const prepared = yield* compileRequest(
      ai.request({
        model: cohere.model("command-a-plus-05-2026"),
        messages: [
          Message.tool({
            id: "first",
            name: "read",
            resultType: "content",
            result: [
              { type: "text", text: "Before" },
              { type: "file", mime: "image/png", uri: "data:image/png;base64,AQID" },
              { type: "text", text: "After" },
            ],
          }),
          Message.tool({
            id: "second",
            name: "read",
            resultType: "content",
            result: [{ type: "file", mime: "image/jpeg", uri: url }],
          }),
        ],
      }),
    )
    expect(prepared.body.messages).toEqual([
      {
        role: "tool",
        tool_call_id: "first",
        content: [
          { type: "text", text: "Before" },
          { type: "image_url", image_url: { url: "data:image/png;base64,AQID" } },
          { type: "text", text: "After" },
        ],
      },
      { role: "tool", tool_call_id: "second", content: [{ type: "image_url", image_url: { url } }] },
    ])
  }),
)

it.effect("Cohere rejects unsupported media instead of silently dropping it", () =>
  Effect.gen(function* () {
    const error = yield* compileRequest(
      ai.request({
        model: cohere.model("command-a-03-2025"),
        messages: [Message.user([{ type: "media", media: Media.base64("Zm9v", "audio/wav") }])],
      }),
    ).pipe(Effect.flip)
    expect(error.reason._tag).toBe("InvalidRequest")
    const tool = Message.tool({
      id: "audio",
      name: "read",
      resultType: "content",
      result: [{ type: "file", mime: "audio/wav", uri: "data:audio/wav;base64,Zm9v" }],
    })
    const failure = yield* compileRequest(
      ai.request({ model: cohere.model("command-a-plus-05-2026"), messages: [tool] }),
    ).pipe(Effect.flip)
    expect(failure.reason._tag).toBe("InvalidRequest")
    expect(failure.message).toContain("audio/wav")
  }),
)

it.effect("Cohere thinking budgets must be positive integers", () =>
  Effect.gen(function* () {
    const error = yield* compileRequest(
      ai.request({
        model: cohere.model("command-a-reasoning-08-2025"),
        prompt: "Hello",
        native: { thinking: { tokenBudget: 0 } },
      }),
    ).pipe(Effect.flip)
    expect(error.reason._tag).toBe("InvalidRequest")
  }),
)

it.effect("Cohere fits thinking budgets under the output limit", () =>
  Effect.gen(function* () {
    const prepared = yield* compileRequest(
      ai.request({
        model: cohere.model("command-a-reasoning-08-2025"),
        prompt: "Hi",
        native: { thinking: { tokenBudget: 31_999 } },
        maxTokens: 4096,
      }),
    )
    expect(prepared.body.thinking).toEqual({ type: "enabled", token_budget: 2048 })
  }),
)

// Bodies captured live on 2026-10-02, except 402 and 429, which are Cohere's documented messages.
const errors = [
  { status: 401, message: "Incorrect API key provided: ***-123.", tag: "Authentication", retry: false },
  { status: 404, message: "model 'no-such-model-xyz' not found", tag: "InvalidRequest", retry: false },
  {
    status: 400,
    message: "invalid request: temperature must be between 0 and 2.0 inclusive.",
    tag: "InvalidRequest",
    retry: false,
  },
  {
    status: 400,
    error_type: "TOO_MANY_TOKENS",
    message: "too many tokens: size limit exceeded by 168512 tokens. The limit for this model is 132000 tokens.",
    tag: "ContextOverflow",
    retry: false,
  },
  {
    status: 400,
    error_type: "TOO_MANY_TOKENS",
    message:
      "too many tokens: max tokens must be less than or equal to 4096, the maximum output length for this model - received 1000000.",
    tag: "InvalidRequest",
    retry: false,
  },
  { status: 402, message: "Please add or update your payment method to continue", tag: "QuotaExceeded", retry: false },
  {
    status: 429,
    message: "You are using a Trial key, which is limited to 40 API calls / minute.",
    tag: "RateLimit",
    retry: true,
  },
  { status: 500, message: "internal server error", tag: "Provider", retry: true },
]

it.effect("Cohere HTTP errors map to AI error reasons", () =>
  Effect.forEach(errors, (item) =>
    Effect.gen(function* () {
      const error = yield* ai.generate(ai.request({ model: cohere.model("command-a-03-2025"), prompt: "Hi" })).pipe(
        Effect.provide(
          fixedResponse(JSON.stringify({ id: "fixture", error_type: item.error_type, message: item.message }), {
            status: item.status,
            headers: { "content-type": "application/json" },
          }),
        ),
        Effect.flip,
      )
      expect({
        message: error.message,
        tag: error.reason._tag,
        retry: error.isRetryable,
      }).toEqual({ message: item.message, tag: item.tag, retry: item.retry })
    }),
  ),
)

it.effect("Cohere fails a stream that ends with finish_reason ERROR or TIMEOUT", () =>
  Effect.gen(function* () {
    const model = cohere.model("command-a-03-2025")
    for (const [finish, problem] of [
      ["ERROR", "unknown"],
      ["TIMEOUT", "internal"],
    ] as const) {
      const error = yield* ai
        .generate(ai.request({ model, prompt: "Hi" }))
        .pipe(
          Effect.provide(
            fixedResponse(
              sseEvents(
                { type: "message-start" },
                { type: "content-delta", index: 0, delta: { message: { content: { text: "Partial ans" } } } },
                { type: "message-end", delta: { finish_reason: finish } },
              ),
            ),
          ),
          Effect.flip,
        )
      expect(error.reason._tag).toBe("Provider")
      if (error.reason._tag === "Provider") expect(error.reason.problem).toBe(problem)
    }
  }),
)

it.effect("Cohere discards unclosed tool calls at message-end", () =>
  Effect.gen(function* () {
    const response = yield* generateResponse(
      ai.request({ model: cohere.model("command-a-03-2025"), prompt: "Hi" }),
    ).pipe(
      Effect.provide(
        fixedResponse(
          sseEvents(
            { type: "message-start" },
            {
              type: "tool-call-start",
              index: 0,
              delta: { message: { tool_calls: { id: "call_1", function: { name: "lookup", arguments: "" } } } },
            },
            {
              type: "tool-call-delta",
              index: 0,
              delta: { message: { tool_calls: { function: { arguments: '{"query":"wea' } } } },
            },
            { type: "message-end", delta: { finish_reason: "MAX_TOKENS" } },
          ),
        ),
      ),
    )

    expect(response.toolCalls).toEqual([])
    expect(
      response.events.some(
        (event) => event.type === "tool-input-end" || event.type === "tool-call" || event.type === "tool-input-error",
      ),
    ).toBe(false)
    expect(response.finish).toEqual({ reason: "length", raw: "MAX_TOKENS" })
  }),
)
