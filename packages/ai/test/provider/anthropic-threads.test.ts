import { describe, expect } from "bun:test"
import { Effect, Stream } from "effect"
import { HttpClientRequest } from "effect/http"
import { ai, type Model, type TextRequest, Message, ToolDefinition, ToolResultPart } from "../../src/effect.js"
import { AnthropicMessages } from "../../src/protocols/anthropic-messages.js"
import { Auth } from "../../src/route/auth.js"
import type { ChannelCheckpoint, Continuation } from "../../src/route/transport/index.js"
import { it } from "../lib/effect.js"
import { dynamicResponse } from "../lib/http.js"
import { languageModel } from "../lib/model.js"
import { generateResponse, protocolStream } from "../lib/response.js"
import { sseEvents } from "../lib/sse.js"

const BETA = "message-threads-2026-08-12"

const api = AnthropicMessages.api.with({
  baseURL: "https://api.anthropic.test/v1/",
  auth: Auth.header("x-api-key", "test"),
  metadataKey: "anthropic",
})

const threaded = languageModel({
  id: "claude-opus-5-5",
  provider: "anthropic",
  api,
  capabilities: { messageThreads: true },
})

/** A model on Anthropic's own API, where threads are on unless `capabilities` turns them off. */
const anthropic = (capabilities?: Model["capabilities"]) =>
  languageModel({
    id: "claude-opus-5-5",
    provider: "anthropic",
    api: api.with({ baseURL: "https://api.anthropic.com/v1/" }),
    capabilities,
  })

const tool = ToolDefinition.make({
  name: "get_time",
  description: "Get the time.",
  inputSchema: { type: "object", properties: { zone: { type: "string" } } },
})

const first = (model: Model = threaded, system = "You are terse.") =>
  ai.request({ model, system, tools: [tool], prompt: "What time is it?", maxTokens: 100 })

type Overrides = Pick<Parameters<typeof ai.request>[0], "system" | "tools" | "native" | "toolChoice">

/** The conversation after `reply`: the request's history, the reply as replayed, and the tool's result. */
const next = (request: TextRequest, reply: Message, overrides: Overrides = {}) =>
  ai.request({
    model: request.model,
    system: request.system,
    tools: [tool],
    messages: [
      ...request.messages,
      reply,
      Message.tool(ToolResultPart.make({ id: "toolu_1", name: "get_time", result: "12:00" })),
    ],
    maxTokens: 200,
    ...overrides,
  })

/** In-memory continuation with the commit rules a caller such as a Session provides. */
const memory = () => {
  const state: { checkpoint?: ChannelCheckpoint; staged?: ChannelCheckpoint; attempt?: object; disabled: boolean } = {
    disabled: false,
  }
  const continuation: Continuation = {
    start: Effect.sync(() => {
      const attempt = {}
      const checkpoint = state.checkpoint
      state.checkpoint = undefined
      state.staged = undefined
      state.attempt = attempt
      return {
        checkpoint,
        disabled: state.disabled,
        stage: (staged) =>
          Effect.sync(() => {
            if (state.attempt === attempt) state.staged = staged
          }),
        disable: Effect.sync(() => {
          state.disabled = true
        }),
        complete: Effect.sync(() => {
          if (state.attempt !== attempt) return
          state.checkpoint = state.staged
        }),
      }
    }),
  }
  return { state, continuation }
}

const reply = (id: string) =>
  sseEvents(
    {
      type: "message_start",
      message: { id, type: "message", role: "assistant", content: [], usage: { input_tokens: 10 } },
    },
    { type: "content_block_start", index: 0, content_block: { type: "thinking", thinking: "", signature: "" } },
    { type: "content_block_delta", index: 0, delta: { type: "thinking_delta", thinking: "Check the clock." } },
    { type: "content_block_delta", index: 0, delta: { type: "signature_delta", signature: `sig-${id}` } },
    { type: "content_block_stop", index: 0 },
    { type: "content_block_start", index: 1, content_block: { type: "text", text: "" } },
    { type: "content_block_delta", index: 1, delta: { type: "text_delta", text: "Checking." } },
    { type: "content_block_stop", index: 1 },
    {
      type: "content_block_start",
      index: 2,
      content_block: { type: "tool_use", id: "toolu_1", name: "get_time", input: {} },
    },
    { type: "content_block_delta", index: 2, delta: { type: "input_json_delta", partial_json: '{"zone":' } },
    { type: "content_block_delta", index: 2, delta: { type: "input_json_delta", partial_json: '"UTC"}' } },
    { type: "content_block_stop", index: 2 },
    { type: "message_delta", delta: { stop_reason: "tool_use" }, usage: { output_tokens: 5 } },
    { type: "message_stop" },
  )

const failure = (status: number, code: string | undefined, message = "rejected") =>
  JSON.stringify({
    type: "error",
    error: {
      type: "invalid_request_error",
      message,
      ...(code === undefined ? {} : { details: { error_code: code } }),
    },
  })

interface Sent {
  readonly beta: string
  readonly body: Record<string, any>
}

/** A server that answers each request with the next response and records what it was sent. */
const server = (responses: ReadonlyArray<{ readonly status?: number; readonly body: string }>) => {
  const sent: Array<Sent> = []
  const layer = dynamicResponse((input) =>
    Effect.gen(function* () {
      const web = yield* HttpClientRequest.toWeb(input.request).pipe(Effect.orDie)
      sent.push({ beta: web.headers.get("anthropic-beta") ?? "", body: JSON.parse(input.text) })
      const response = responses[sent.length - 1] ?? { status: 500, body: failure(500, undefined, "unexpected") }
      return input.respond(response.body, {
        status: response.status ?? 200,
        headers: { "content-type": response.status ? "application/json" : "text/event-stream" },
      })
    }),
  )
  return { sent, layer }
}

const ok = (id: string) => ({ body: reply(id) })

describe("Anthropic message threads", () => {
  it.effect("creates a thread, then sends only the new messages", () => {
    const http = server([ok("msg_1"), ok("msg_2")])
    return Effect.gen(function* () {
      const { continuation, state } = memory()
      const request = first()
      const response = yield* generateResponse(request, { continuation })
      expect(state.checkpoint?.protocol).toBe("anthropic-messages.thread.v1")
      yield* generateResponse(next(request, response.message), { continuation })

      const [create, cont] = http.sent
      expect(create.beta.split(",")).toContain(BETA)
      expect(create.body.thread).toEqual({ type: "create" })
      expect(create.body.system).toBeDefined()
      expect(create.body.tools).toHaveLength(1)

      expect(cont.beta.split(",")).toContain(BETA)
      expect(cont.body.thread).toEqual({ type: "continue", previous_message_id: "msg_1" })
      expect(cont.body.system).toBeUndefined()
      expect(cont.body.tools).toBeUndefined()
      expect(cont.body.model).toBe("claude-opus-5-5")
      expect(cont.body.max_tokens).toBe(200)
      expect(cont.body.messages).toHaveLength(1)
      expect(cont.body.messages[0]).toMatchObject({
        role: "user",
        content: [{ type: "tool_result", tool_use_id: "toolu_1" }],
      })
      // The cache policy moved its marker from the first user message to the new last one.
      expect(create.body.messages[0].content.at(-1).cache_control).toBeDefined()
    }).pipe(Effect.provide(http.layer))
  })

  it.effect("sends without a thread when no continuation is bound or the model doesn't keep threads", () => {
    const http = server([ok("msg_1"), ok("msg_2"), ok("msg_3")])
    return Effect.gen(function* () {
      yield* generateResponse(first())
      // Another host keeps threads only when the model says so.
      yield* generateResponse(first(languageModel({ id: "claude-opus-5-5", provider: "anthropic", api })), {
        continuation: memory().continuation,
      })
      yield* generateResponse(first(anthropic({ messageThreads: false })), { continuation: memory().continuation })
      expect(http.sent.map((sent) => sent.body.thread)).toEqual([undefined, undefined, undefined])
      expect(http.sent.every((sent) => !sent.beta.includes(BETA))).toBe(true)
    }).pipe(Effect.provide(http.layer))
  })

  it.effect("uses threads on api.anthropic.com by default", () => {
    const http = server([ok("msg_1")])
    return Effect.gen(function* () {
      yield* generateResponse(first(anthropic()), { continuation: memory().continuation })
      expect(http.sent[0].body.thread).toEqual({ type: "create" })
      expect(http.sent[0].beta.split(",")).toContain(BETA)
    }).pipe(Effect.provide(http.layer))
  })

  it.effect("starts a new thread when a fixed field changes", () => {
    const changes: ReadonlyArray<Overrides> = [
      { system: "You are verbose." },
      { tools: [tool, ToolDefinition.make({ name: "other", description: "Other.", inputSchema: { type: "object" } })] },
      { native: { thinking: { type: "enabled", budgetTokens: 1024 } } },
      { toolChoice: "none" },
    ]
    return Effect.forEach(changes, (change) => {
      const http = server([ok("msg_1"), ok("msg_2")])
      return Effect.gen(function* () {
        const { continuation } = memory()
        const request = first()
        const response = yield* generateResponse(request, { continuation })
        yield* generateResponse(next(request, response.message, change), { continuation })
        expect(http.sent[1].body.thread).toEqual({ type: "create" })
        expect(http.sent[1].body.messages).toHaveLength(3)
      }).pipe(Effect.provide(http.layer))
    })
  })

  it.effect("starts a new thread when the history does not extend the thread", () => {
    const http = server([ok("msg_1"), ok("msg_2"), ok("msg_3")])
    return Effect.gen(function* () {
      const { continuation } = memory()
      const request = first()
      const response = yield* generateResponse(request, { continuation })
      // The reply as replayed lost its thinking signature, so the thread holds something the history doesn't.
      const unsigned = Message.assistant(
        response.message.content.map((part) => (part.type === "reasoning" ? { ...part, native: undefined } : part)),
      )
      yield* generateResponse(next(request, unsigned), { continuation })
      // The same request again has nothing new to send.
      yield* generateResponse(next(request, unsigned), { continuation })
      expect(http.sent.map((sent) => sent.body.thread)).toEqual([
        { type: "create" },
        { type: "create" },
        { type: "create" },
      ])
    }).pipe(Effect.provide(http.layer))
  })

  it.effect("never continues a reply whose response failed or was not read to the end", () => {
    const broken = sseEvents(
      { type: "message_start", message: { id: "msg_1", type: "message", role: "assistant", content: [] } },
      { type: "error", error: { type: "overloaded_error", message: "Overloaded" } },
    )
    const http = server([{ body: broken }, ok("msg_2"), ok("msg_3"), ok("msg_4")])
    return Effect.gen(function* () {
      const { continuation, state } = memory()
      const request = first()
      yield* generateResponse(request, { continuation }).pipe(Effect.exit)
      expect(state.checkpoint).toBeUndefined()
      const response = yield* generateResponse(request, { continuation })
      // A reader that stops early leaves the next request to start a new thread.
      yield* protocolStream(next(request, response.message), { continuation }).pipe(Stream.take(1), Stream.runDrain)
      expect(state.checkpoint).toBeUndefined()
      yield* generateResponse(next(request, response.message), { continuation })
      expect(http.sent.map((sent) => sent.body.thread?.type)).toEqual(["create", "create", "continue", "create"])
    }).pipe(Effect.provide(http.layer))
  })

  for (const [status, code] of [
    [400, "thread_already_continued"],
    [404, "thread_not_found"],
    [409, "thread_continue_in_flight"],
    [400, "thread_fingerprint_mismatch"],
  ] as const)
    it.effect(`starts a new thread when a continue is rejected with ${code}`, () => {
      const http = server([ok("msg_1"), { status, body: failure(status, code) }, ok("msg_2"), ok("msg_3")])
      return Effect.gen(function* () {
        const { continuation } = memory()
        const request = first()
        const response = yield* generateResponse(request, { continuation })
        const second = yield* generateResponse(next(request, response.message), { continuation })
        expect(second.text).toBe("Checking.")
        expect(http.sent.map((sent) => sent.body.thread?.type)).toEqual(["create", "continue", "create"])
        expect(http.sent[2].body.messages).toHaveLength(3)
      }).pipe(Effect.provide(http.layer))
    })

  for (const [name, rejection] of [
    ["thread_unsupported_request", { status: 400, body: failure(400, "thread_unsupported_request") }],
    [
      "a code-less rejection of the field",
      { status: 400, body: failure(400, undefined, "thread: Extra inputs are not permitted") },
    ],
  ] as const)
    it.effect(`stops using threads after ${name}`, () => {
      const http = server([rejection, ok("msg_1"), ok("msg_2")])
      return Effect.gen(function* () {
        const { continuation, state } = memory()
        const request = first()
        const response = yield* generateResponse(request, { continuation })
        yield* generateResponse(next(request, response.message), { continuation })
        expect(state.disabled).toBe(true)
        expect(http.sent.map((sent) => sent.body.thread?.type)).toEqual(["create", undefined, undefined])
        expect(http.sent.slice(1).every((sent) => !sent.beta.includes(BETA))).toBe(true)
      }).pipe(Effect.provide(http.layer))
    })

  it.effect("leaves other failures to the caller", () => {
    const http = server([ok("msg_1"), { status: 400, body: failure(400, undefined, "prompt is too long") }])
    return Effect.gen(function* () {
      const { continuation, state } = memory()
      const request = first()
      const response = yield* generateResponse(request, { continuation })
      const exit = yield* generateResponse(next(request, response.message), { continuation }).pipe(Effect.exit)
      expect(exit._tag).toBe("Failure")
      expect(http.sent).toHaveLength(2)
      expect(state.checkpoint).toBeUndefined()
      expect(state.disabled).toBe(false)
    }).pipe(Effect.provide(http.layer))
  })
})
