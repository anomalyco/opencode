import { describe, expect, test } from "bun:test"
import { Effect, Schema, Stream } from "effect"
import * as OpenAIChat from "../src/protocols/openai-chat.js"
import {
  AIError,
  AIErrorReason,
  ContentPart,
  EffortPart,
  HttpContext,
  StreamEvent,
  ModelID,
  ProviderID,
  ReasoningPart,
  SystemPart,
  TextPart,
  ToolResultValue,
  Usage,
} from "../src/schema/index.js"
import { ProviderShared } from "../src/protocols/shared.js"
import { Framing } from "../src/route/framing.js"
import { it } from "./lib/effect.js"
import { languageModel } from "./lib/model.js"

const model = languageModel({
  id: ModelID.make("fake-model"),
  provider: ProviderID.make("fake-provider"),
  api: OpenAIChat.api,
})

const decodeStreamEvent = Schema.decodeUnknownSync(StreamEvent as unknown as Schema.Decoder<StreamEvent>)

describe("llm schema", () => {
  test("rejects invalid event type", () => {
    expect(() => decodeStreamEvent({ type: "bogus" })).toThrow()
  })

  test("finish constructors accept usage input", () => {
    expect(StreamEvent.stepFinish({ index: 0, reason: "stop", usage: { inputTokens: 1 } }).usage).toBeInstanceOf(Usage)
    expect(StreamEvent.finish({ reason: "stop", usage: { outputTokens: 2 } }).usage).toBeInstanceOf(Usage)
  })

  test("content part tagged union exposes guards", () => {
    expect(ContentPart.guards.text({ type: "text", text: "hi" })).toBe(true)
    expect(ContentPart.guards.media({ type: "text", text: "hi" })).toBe(false)
  })

  test("usage make reuses usage instances", () => {
    const usage = Usage.make({ inputTokens: 1 })
    expect(usage).toBeInstanceOf(Usage)
    expect(Usage.make(usage)).toBe(usage)
  })

  test("part makers accept optional fields", () => {
    expect(TextPart.make("hi", { native: { openai: { id: "x" } } })).toEqual({
      type: "text",
      text: "hi",
      native: { openai: { id: "x" } },
    })
    expect(SystemPart.make("rules", { metadata: { source: "agent" } })).toEqual({
      type: "text",
      text: "rules",
      metadata: { source: "agent" },
    })
    expect(ReasoningPart.make("think", { encrypted: "abc" })).toEqual({
      type: "reasoning",
      text: "think",
      encrypted: "abc",
    })
    expect(EffortPart.make({ effort: "high", previous: "low" })).toEqual({
      type: "effort",
      effort: "high",
      previous: "low",
    })
    expect(EffortPart.make()).toEqual({ type: "effort" })
  })

  test("text part makers accept the part without its type", () => {
    expect(TextPart.make({ text: "hi", providerMetadata: { openai: { id: "x" } } })).toEqual({
      type: "text",
      text: "hi",
      native: { openai: { id: "x" } },
    })
    expect(SystemPart.make({ text: "rules", metadata: { source: "agent" } })).toEqual({
      type: "text",
      text: "rules",
      metadata: { source: "agent" },
    })
    expect(ReasoningPart.make({ text: "think", encrypted: "abc" })).toEqual({
      type: "reasoning",
      text: "think",
      encrypted: "abc",
    })
  })
})

describe("ToolResultValue", () => {
  test("uses the canonical schema guard", () => {
    const cases: ReadonlyArray<{ readonly value: unknown; readonly expected: boolean }> = [
      { value: { type: "json", value: { ok: true } }, expected: true },
      { value: { type: "text", value: "done" }, expected: true },
      { value: { type: "error", value: "failed" }, expected: true },
      { value: { type: "content", value: [{ type: "text", text: "done" }] }, expected: true },
      { value: { type: "content", value: [{ type: "text" }] }, expected: false },
      { value: { type: "content", value: "done" }, expected: false },
      { value: { type: "json" }, expected: false },
      { value: { type: "unknown", value: "done" }, expected: false },
    ]

    for (const item of cases) {
      expect(Schema.is(ToolResultValue)(item.value)).toBe(item.expected)
    }
  })

  test("accepts canonical results with extra fields", () => {
    expect(Schema.is(ToolResultValue)({ type: "json", value: { ok: true }, metadata: { source: "tool" } })).toBe(true)
    expect(
      Schema.is(ToolResultValue)({
        type: "content",
        value: [{ type: "file", uri: "https://example.test/result.txt", mime: "text/plain", checksum: "abc" }],
        metadata: { source: "tool" },
      }),
    ).toBe(true)
  })

  test("defaults strings to text and non-strings to json unless overridden", () => {
    expect(ToolResultValue.make("22°C and clear")).toEqual({ type: "text", value: "22°C and clear" })
    expect(ToolResultValue.make({ temperature: 22 })).toEqual({ type: "json", value: { temperature: 22 } })
    expect(ToolResultValue.make(42)).toEqual({ type: "json", value: 42 })
    expect(ToolResultValue.make(null)).toEqual({ type: "json", value: null })
    expect(ToolResultValue.make("22°C and clear", "json")).toEqual({ type: "json", value: "22°C and clear" })
  })
})

describe("AI.Usage", () => {
  test("subtractTokens clamps non-sensical breakdowns to zero", () => {
    // Defense against a provider reporting cached_tokens > prompt_tokens or
    // reasoning_tokens > completion_tokens — the negative would otherwise
    // round-trip through the pipeline and crash strict downstream schemas.
    expect(ProviderShared.subtractTokens(5, 3)).toBe(2)
    expect(ProviderShared.subtractTokens(5, 10)).toBe(0)
    expect(ProviderShared.subtractTokens(5, undefined)).toBe(5)
    expect(ProviderShared.subtractTokens(undefined, 3)).toBeUndefined()
    expect(ProviderShared.subtractTokens(undefined, undefined)).toBeUndefined()
  })

  test("sumTokens returns undefined only when every input is undefined", () => {
    expect(ProviderShared.sumTokens(1, 2, 3)).toBe(6)
    expect(ProviderShared.sumTokens(1, undefined, 3)).toBe(4)
    expect(ProviderShared.sumTokens(undefined, undefined, undefined)).toBeUndefined()
    expect(ProviderShared.sumTokens()).toBeUndefined()
  })

  it.effect("sseFraming maps decoder failures to AI errors", () =>
    Effect.gen(function* () {
      expect(Framing.MAX_SSE_EVENT_SIZE).toBe(64 * 1024 * 1024)
      const error = yield* Framing.sseFraming(
        Stream.make(new TextEncoder().encode(`data: ${"x".repeat(16)}`)),
        undefined,
        false,
        16,
      ).pipe(Stream.runCollect, Effect.flip)

      expect(error).toBeInstanceOf(AIError)
      expect(error.reason._tag).toBe("InvalidOutput")
    }),
  )

  it.effect("sseFraming accepts events larger than 10 MiB", () =>
    Effect.gen(function* () {
      const encoder = new TextEncoder()
      const payload = "x".repeat(10 * 1024 * 1024)
      const frames = yield* Framing.sseFraming(
        Stream.make(encoder.encode(`data: ${payload}`), encoder.encode("\n\n")).pipe(Stream.rechunk(1)),
      ).pipe(Stream.runCollect)

      expect(frames).toHaveLength(1)
      expect(frames[0]?.length).toBe(payload.length)
    }),
  )

  it.effect("sseFraming decodes split multi-byte UTF-8 and replaces invalid bytes", () =>
    Effect.gen(function* () {
      const frames = yield* Framing.sseFraming(
        Stream.make(
          new Uint8Array([0x64, 0x61, 0x74, 0x61, 0x3a, 0x20, 0xf0, 0x9f]),
          new Uint8Array([0x8c, 0x8d, 0xff, 0x0a, 0x0a]),
        ).pipe(Stream.rechunk(1)),
      ).pipe(Stream.runCollect)

      expect(Array.from(frames)).toEqual(["🌍\uFFFD"])
    }),
  )

  it.effect("sseFraming ignores retry directives without ending the stream", () =>
    Effect.gen(function* () {
      const encoder = new TextEncoder()
      const frames = yield* Framing.sseFraming(
        Stream.make(
          encoder.encode("retry: 1000\n\n"),
          encoder.encode('data: {"first":true}\n\n'),
          encoder.encode("retry: 2000\n\n"),
          encoder.encode('data: {"second":true}\n\n'),
        ).pipe(Stream.rechunk(1)),
      ).pipe(Stream.runCollect)

      expect(Array.from(frames)).toEqual(['{"first":true}', '{"second":true}'])
    }),
  )

  it.effect("sseFraming preserves event data around retry directives", () =>
    Effect.gen(function* () {
      const encoder = new TextEncoder()
      const frames = yield* Framing.sseFraming(
        Stream.make(
          encoder.encode("event: update\ndata: first\n"),
          encoder.encode("retry: 1000\n"),
          encoder.encode("data: second\n\n"),
        ).pipe(Stream.rechunk(1)),
        new Set(["update"]),
      ).pipe(Stream.runCollect)

      expect(Array.from(frames)).toEqual(["first\nsecond"])
    }),
  )

  it.effect("sseFraming drops bare null frames and keeps other payloads", () =>
    Effect.gen(function* () {
      const frames = yield* Framing.sseFraming(
        Stream.make(
          new TextEncoder().encode(
            'data: {"first":true}\n\ndata: null\n\nevent: update\ndata: null\n\ndata: "null"\n\ndata: 0\n\ndata: {"second":true}\n\ndata: [DONE]\n\ndata: null\n\n',
          ),
        ),
      ).pipe(Stream.runCollect)

      expect(Array.from(frames)).toEqual(['{"first":true}', '"null"', "0", '{"second":true}'])
    }),
  )

  it.effect("sseFraming drops keepalive comments sent as data and keeps other payloads", () =>
    Effect.gen(function* () {
      const frames = yield* Framing.sseFraming(
        Stream.make(
          new TextEncoder().encode(
            'data: {"first":true}\n\ndata: : keepalive\n\n: keepalive\n\ndata: : ping\n\ndata: {"second":true}\n\n',
          ),
        ),
      ).pipe(Stream.runCollect)

      expect(Array.from(frames)).toEqual(['{"first":true}', ": ping", '{"second":true}'])
    }),
  )

  test("visibleOutputTokens clamps reasoning > output to zero", () => {
    expect(Usage.visibleOutputTokens(new Usage({ outputTokens: 10, reasoningTokens: 4 }))).toBe(6)
    expect(Usage.visibleOutputTokens(new Usage({ outputTokens: 10 }))).toBe(10)
    expect(Usage.visibleOutputTokens(new Usage({ outputTokens: 4, reasoningTokens: 10 }))).toBe(0)
    expect(Usage.visibleOutputTokens(new Usage({}))).toBe(0)
  })
})

it.effect("AI errors expose the shared runtime tag", () =>
  Effect.gen(function* () {
    const error = new AIError({
      reason: new AIError.InvalidRequest({ message: "invalid" }),
    })
    expect(error._tag).toBe("AI.Error")
    expect(error.message).toBe("invalid")
    expect(error.cause).toBe(error.reason)
    expect(error.reason.cause).toBeUndefined()
    expect(yield* Effect.fail(error).pipe(Effect.catchTag("AI.Error", () => Effect.succeed("caught")))).toBe("caught")
  }),
)

test("transport errors serialize execution facts", () => {
  const reason = new AIError.Network({
    message: "Connection closed",
    transport: "websocket",
    operation: "read",
    phase: "receive",
    delivery: "ambiguous",
    recovery: "fail",
  })

  expect(Schema.encodeSync(AIError.Network)(reason)).toEqual({
    _tag: "Network",
    message: "Connection closed",
    transport: "websocket",
    operation: "read",
    phase: "receive",
    delivery: "ambiguous",
    recovery: "fail",
  })
  expect(Schema.decodeUnknownSync(AIError.Network)(Schema.encodeSync(AIError.Network)(reason))).toEqual(reason)
})

test("AI errors serialize diagnostics only on their typed reason", () => {
  const cause = new SyntaxError("Unexpected end of JSON input")
  const error = new AIError({
    reason: new AIError.ContextOverflow({
      message: "Invalid provider response",
      body: '{"error":',
      http: new HttpContext({
        url: "https://provider.test/v1/messages",
        status: 400,
        headers: { "request-id": "req_123" },
      }),
      cause,
      code: "context_length_exceeded",
    }),
  })
  const encoded = Schema.encodeSync(AIError)(error)
  expect(encoded).toEqual({
    _tag: "AI.Error",
    reason: {
      _tag: "ContextOverflow",
      message: "Invalid provider response",
      body: '{"error":',
      http: {
        url: "https://provider.test/v1/messages",
        status: 400,
        headers: { "request-id": "req_123" },
      },
      cause: { name: "SyntaxError", message: cause.message, stack: cause.stack },
      code: "context_length_exceeded",
    },
  })
  const decoded = Schema.decodeUnknownSync(Schema.fromJsonString(AIError))(
    Schema.encodeSync(Schema.fromJsonString(AIError))(error),
  )

  expect(error).not.toHaveProperty("body")
  expect(error).not.toHaveProperty("http")
  expect(error.cause).toBe(error.reason)
  expect(error.reason.cause).toBe(cause)
  expect(decoded).toBeInstanceOf(AIError)
  expect(decoded.reason).toBeInstanceOf(AIError.ContextOverflow)
  expect(decoded.message).toBe("Invalid provider response")
  expect(decoded.reason.message).toBe(decoded.message)
  expect(decoded.reason.body).toBe('{"error":')
  expect(decoded.reason.http).toEqual(error.reason.http)
  expect(decoded.cause).toBe(decoded.reason)
  expect(decoded.reason.cause).toBeInstanceOf(Error)
  expect(decoded.reason.cause).toMatchObject({ name: "SyntaxError", message: cause.message, stack: cause.stack })
  expect(decoded.reason).toMatchObject({ _tag: "ContextOverflow", code: "context_length_exceeded" })
})

test("AI error reasons are tagged Errors with required messages", () => {
  const reasons = [
    new AIError.InvalidRequest({ message: "Invalid request" }),
    new AIError.Unsupported({
      message: "Unsupported operation",
      operation: "compact",
      provider: model.provider,
      route: "fake-route",
    }),
    new AIError.Authentication({ message: "Missing credentials" }),
    new AIError.RateLimit({ message: "Rate limited" }),
    new AIError.QuotaExceeded({ message: "Quota exceeded" }),
    new AIError.ContentFilter({ message: "Content blocked" }),
    new AIError.Provider({ problem: "internal", message: "Provider failed" }),
    new AIError.Network({ message: "Connection failed", transport: "http", operation: "request" }),
    new AIError.InvalidOutput({ message: "Invalid output" }),
    new AIError.Provider({ problem: "unknown", message: "Unknown failure" }),
    new AIError.Timeout({ scope: "poll", message: "Timed out", timeoutMs: 5000 }),
  ]
  expect(reasons.map((reason) => reason._tag)).toEqual([
    "InvalidRequest",
    "Unsupported",
    "Authentication",
    "RateLimit",
    "QuotaExceeded",
    "ContentFilter",
    "Provider",
    "Network",
    "InvalidOutput",
    "Provider",
    "Timeout",
  ])
  expect(
    Schema.decodeUnknownOption(AIError.Timeout)({ _tag: "Timeout", message: "Timed out", timeoutMs: -1 })._tag,
  ).toBe("None")
  expect(
    Schema.decodeUnknownOption(AIError.Timeout)({ _tag: "Timeout", message: "Timed out", timeoutMs: 1.5 })._tag,
  ).toBe("None")
  reasons.forEach((reason) => {
    expect(reason).toBeInstanceOf(Error)
    const encoded = Schema.encodeSync(AIErrorReason)(reason)
    const decoded = Schema.decodeUnknownSync(AIErrorReason)(encoded)
    expect(decoded).toBeInstanceOf(reason.constructor)
    expect(decoded.message).toBe(reason.message)
    expect(Schema.decodeUnknownOption(AIErrorReason)({ ...encoded, message: undefined })._tag).toBe("None")
  })
})

test("AI error reason enrichment preserves non-enumerable diagnostics", () => {
  const cause = new Error("socket disconnected")
  const reason = new AIError.Network({
    message: "Connection closed",
    body: "close frame detail",
    http: new HttpContext({ url: "https://provider.test/responses", status: 101, headers: { upgrade: "websocket" } }),
    cause,
    transport: "websocket",
    operation: "read",
    phase: "close",
  })
  expect(Object.prototype.propertyIsEnumerable.call(reason, "message")).toBe(false)
  expect(Object.prototype.propertyIsEnumerable.call(reason, "cause")).toBe(false)
  const enriched = AIErrorReason.make({
    // oxlint-disable-next-line typescript-eslint/no-misused-spread -- Copy fields rather than iterating the yieldable error.
    ...reason,
    message: reason.message,
    cause: reason.cause,
    delivery: "ambiguous",
    recovery: "retry-full",
  })
  const error = new AIError({ reason: enriched })

  expect(enriched).toBeInstanceOf(AIError.Network)
  expect(error.message).toBe(reason.message)
  expect(error.cause).toBe(enriched)
  expect(enriched.cause).toBe(cause)
  expect(enriched.body).toBe(reason.body)
  expect(enriched.http).toBe(reason.http)
  expect(enriched).toMatchObject({ phase: "close", delivery: "ambiguous", recovery: "retry-full" })
})

test("AI errors support reason-specific handlers", async () => {
  const limited = new AIError({ reason: new AIError.RateLimit({ message: "Slow down", retryAfterMs: 2000 }) })
  const invalid = new AIError({
    reason: new AIError.InvalidRequest({ message: "Invalid request", parameter: "model" }),
  })
  const overflow = new AIError({ reason: new AIError.ContextOverflow({ message: "Too long" }) })
  const timeout = new AIError({ reason: new AIError.Timeout({ message: "Timed out", scope: "headers" }) })
  expect(
    await Effect.runPromise(
      Effect.fail(limited).pipe(
        Effect.catchReason("AI.Error", "RateLimit", (reason) => {
          expect(reason).toBe(limited.reason)
          expect(reason).toBeInstanceOf(AIError.RateLimit)
          return Effect.succeed(reason.retryAfterMs)
        }),
      ),
    ),
  ).toBe(2000)
  expect(
    await Effect.runPromise(
      Effect.forEach([limited, invalid, overflow, timeout], (error) =>
        Effect.fail(error).pipe(
          Effect.catchReasons("AI.Error", {
            RateLimit: (reason) => Effect.succeed(reason.message),
            InvalidRequest: (reason) => Effect.succeed(reason.parameter),
            ContextOverflow: (reason) => Effect.succeed(reason.message),
            Timeout: (reason) => Effect.succeed(reason.scope),
          }),
        ),
      ),
    ),
  ).toEqual(["Slow down", "model", "Too long", "headers"])
})

test("HTTP error context requires an observed response", () => {
  const decode = Schema.decodeUnknownOption(HttpContext)
  expect(decode({ status: 400, headers: {} })._tag).toBe("None")
  expect(decode({ url: "https://provider.test", headers: {} })._tag).toBe("None")
  expect(decode({ url: "https://provider.test", status: 400 })._tag).toBe("None")
  expect(decode({ url: "https://provider.test", status: 0, headers: {} })._tag).toBe("None")
  expect(decode({ url: "https://provider.test", status: Number.NaN, headers: {} })._tag).toBe("None")
})
