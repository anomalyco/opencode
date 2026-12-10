import { internal } from "../src/api-internal.js"
import { describe, expect } from "bun:test"
import { Cause, Effect, Exit, Schema, Stream } from "effect"
import * as OpenAIChat from "../src/protocols/openai-chat.js"
import { ai, AIError, HttpContext, InvalidProviderOutputError, LanguageModel } from "../src/effect.js"
import { Anthropic } from "../src/providers/anthropic.js"
import { Api } from "../src/api.js"
import { Framing } from "../src/route/framing.js"
import { HttpTransport } from "../src/route/transport/index.js"
import { fixedResponse, truncatedStream } from "./lib/http.js"
import { sseEvents } from "./lib/sse.js"
import { it } from "./lib/effect.js"

describe("Stream diagnostics", () => {
  const model = LanguageModel.make({
    id: "test",
    provider: "openai",
    api: OpenAIChat.api.with({ baseURL: "https://provider.test/v1" }),
  })
  const request = ai.request({ model, prompt: "Hello" })
  const headers = { "content-type": "text/event-stream", "x-request-id": "req_stream" }

  it.effect("retains an entire invalid event and its validation cause", () =>
    Effect.gen(function* () {
      const frame = '{ "choices": "invalid", "diagnostic": { "detail": "original" } }'
      const error = yield* ai
        .generate(request)
        .pipe(Effect.provide(fixedResponse(sseEvents(frame), { headers })), Effect.flip)

      expect(error.reason._tag).toBe("InvalidProviderOutput")
      expect(error.reason.body).toBe(frame)
      expect(error.reason.cause).toMatchObject({ _tag: "SchemaError" })
      expect(error.reason.http).toEqual(
        new HttpContext({ url: "https://provider.test/v1/chat/completions", status: 200, headers }),
      )
    }),
  )

  it.effect("retains original provider error fields discarded by the event schema", () =>
    Effect.gen(function* () {
      const frame =
        '{ "error": { "message": "Rate limit exceeded", "code": "rate_limit_exceeded", "debug": { "trace": "original" } }, "request_id": "req_original" }'
      const error = yield* ai
        .generate(request)
        .pipe(Effect.provide(fixedResponse(sseEvents(frame), { headers })), Effect.flip)

      expect(error.reason._tag).toBe("RateLimit")
      expect(error.message).toBe("Rate limit exceeded")
      expect(error.reason.body).toBe(frame)
      expect(error.reason.http?.headers["x-request-id"]).toBe("req_stream")
    }),
  )

  it.effect("preserves semantic parser bodies while replacing serialized event fallbacks", () =>
    Effect.forEach([undefined, '{"query": BROKEN}', ""], (body) =>
      Effect.gen(function* () {
        const cause = new Error("parser failure")
        const http = new HttpContext({
          url: "https://upstream.test/v1",
          status: 202,
          headers: { "x-trace": "precise" },
        })
        const frame = '{ "type": "failure", "debug": "not in schema" }'
        const failing = Api.http({
          name: "diagnostics",
          kind: "language",
          path: OpenAIChat.api.path,
          framing: Framing.sse,
          protocol: {
            ...OpenAIChat.protocol,
            stream: {
              event: Schema.fromJsonString(Schema.Struct({ type: Schema.String })),
              initial: () => undefined,
              step: (_state, event) =>
                Effect.fail(
                  new AIError({
                    reason: new InvalidProviderOutputError({
                      message: "Parser failed",
                      body: body ?? JSON.stringify(event),
                      http,
                      cause,
                    }),
                  }),
                ),
            },
          },
        }).with({ baseURL: "https://provider.test/v1" })
        const error = yield* ai
          .generate(
            ai.request({ model: LanguageModel.make({ id: "test", provider: "test", api: failing }), prompt: "Hello" }),
          )
          .pipe(Effect.provide(fixedResponse(sseEvents(frame), { headers })), Effect.flip)

        expect(error.message).toBe("Parser failed")
        expect(error.reason.body).toBe(body ?? frame)
        expect(error.reason.cause).toBe(cause)
        expect(error.reason.http).toBe(http)
      }),
    ),
  )

  it.effect("leaves a protocol defect a defect instead of reporting invalid provider output", () =>
    Effect.gen(function* () {
      const defect = new TypeError("protocol bug")
      const broken = Api.http({
        name: "broken",
        kind: "language",
        path: OpenAIChat.api.path,
        framing: Framing.sse,
        protocol: {
          ...OpenAIChat.protocol,
          stream: {
            event: Schema.fromJsonString(Schema.Struct({ type: Schema.String })),
            initial: () => undefined,
            step: () => Effect.die(defect),
          },
        },
      }).with({ baseURL: "https://provider.test/v1" })
      const exit = yield* ai
        .generate(
          ai.request({ model: LanguageModel.make({ id: "test", provider: "test", api: broken }), prompt: "Hello" }),
        )
        .pipe(Effect.provide(fixedResponse(sseEvents({ type: "delta" }), { headers })), Effect.exit)

      expect(Exit.isFailure(exit) && Cause.squash(exit.cause)).toBe(defect)
      expect(Exit.isFailure(exit) && Cause.hasFails(exit.cause)).toBe(false)
    }),
  )

  it.effect("retains malformed assembled Anthropic hosted-tool arguments", () =>
    Effect.gen(function* () {
      const body = '{"query": BROKEN}'
      const error = yield* ai
        .generate(
          ai.request({
            model: Anthropic.anthropic({ apiKey: "test", baseURL: "https://provider.test" }).model("claude"),
            prompt: "Hello",
          }),
        )
        .pipe(
          Effect.provide(
            fixedResponse(
              sseEvents(
                { type: "message_start", message: { usage: { input_tokens: 5 } } },
                {
                  type: "content_block_start",
                  index: 0,
                  content_block: { type: "server_tool_use", id: "srv1", name: "web_search" },
                },
                {
                  type: "content_block_delta",
                  index: 0,
                  delta: { type: "input_json_delta", partial_json: '{"query": ' },
                },
                { type: "content_block_delta", index: 0, delta: { type: "input_json_delta", partial_json: "BROKEN}" } },
                { type: "content_block_stop", index: 0 },
              ),
              { headers },
            ),
          ),
          Effect.flip,
        )

      expect(error.reason._tag).toBe("InvalidProviderOutput")
      expect(error.message).toContain("Invalid JSON input for anthropic-messages tool call web_search")
      expect(error.reason.body).toBe(body)
      expect(error.reason.cause).toBeInstanceOf(Error)
      expect(error.reason.http).toMatchObject({ status: 200, headers })
    }),
  )

  it.effect("adds successful HTTP metadata without replacing framing diagnostics", () =>
    Effect.gen(function* () {
      const cause = new Error("frame checksum mismatch")
      const failure = new AIError({
        reason: new InvalidProviderOutputError({
          message: "Invalid frame",
          body: "original frame representation",
          cause,
        }),
      })
      const failing = LanguageModel.make({
        id: "test",
        provider: "openai",
        api: {
          ...internal(model.api),
          transport: HttpTransport.httpJson({ framing: { id: "failure", frame: () => Stream.fail(failure) } }),
        },
      })
      const error = yield* ai
        .generate(ai.request({ model: failing, prompt: "Hello" }))
        .pipe(Effect.provide(fixedResponse("wire bytes", { headers })), Effect.flip)

      expect(error.reason.body).toBe(failure.reason.body)
      expect(error.reason.cause).toBe(cause)
      expect(error.message).toBe(failure.message)
      expect(error.reason.http?.status).toBe(200)
      expect(error.reason.http?.headers).toEqual(headers)
    }),
  )

  it.effect("retains the original read error after successful response headers", () =>
    Effect.gen(function* () {
      const cause = new Error("socket disconnected")
      const error = yield* ai.generate(request).pipe(Effect.provide(truncatedStream([], cause)), Effect.flip)

      expect(error.reason).toMatchObject({ _tag: "Transport", operation: "read" })
      expect(error.reason.cause).toBe(cause)
      expect(error.reason.http?.status).toBe(200)
      expect(error.reason.body).toBeUndefined()
    }),
  )

  it.effect("retains successful response headers on an incomplete stream", () =>
    Effect.gen(function* () {
      const error = yield* ai.generate(request).pipe(Effect.provide(fixedResponse("", { headers })), Effect.flip)

      expect(error.reason).toMatchObject({ _tag: "InvalidProviderOutput", classification: "incomplete-stream" })
      expect(error.reason.http?.headers).toEqual(headers)
      expect(error.reason.body).toBeUndefined()
    }),
  )
})
