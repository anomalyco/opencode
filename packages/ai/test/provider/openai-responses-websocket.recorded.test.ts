import { describe, expect } from "bun:test"
import { Effect, Stream } from "effect"
import { Socket } from "effect/socket"
import { ai, Message, ToolRuntime } from "../../src/effect.js"
import {
  WebSocketTransport,
  type ChannelCheckpoint,
  type ChannelObservation,
  type WebSocketChannelExchange,
  type WebSocketChannelExecutor,
  type WebSocketConnection,
} from "../../src/route/transport/index.js"
import { openai } from "../../src/providers/openai.js"
import { decodeJson } from "../../src/protocols/shared.js"
import { weatherRuntimeTool, weatherTool } from "../recorded-scenarios.js"
import { recordedTests } from "../recorded-test.js"
import { generateResponse } from "../lib/response.js"
import { session, through } from "../lib/websocket.js"

const model = openai({ apiKey: process.env.OPENAI_API_KEY ?? "fixture" }).model("gpt-5.5")
const recorded = recordedTests({
  prefix: "openai-responses-websocket",
  provider: "openai",
  protocol: "openai-responses",
  requires: ["OPENAI_API_KEY"],
  tags: ["transport:websocket"],
  metadata: { transport: "websocket", model: model.id },
})

const observationFrame = (observation: ChannelObservation) => {
  if (observation.type === "frame" || observation.type === "completed" || observation.type === "incomplete")
    return Effect.succeed(observation.frame)
  return Effect.fail(observation.error)
}

const terminal = (observation: ChannelObservation) => observation.type !== "frame"

// Whether the model emits an encrypted reasoning item ahead of its reply varies
// between recordings, so full-context assertions compare the conversation without it.
const conversation = (body: unknown) => {
  const input = (body as { input: ReadonlyArray<{ type?: string }> }).input
  return input.filter((item) => item.type !== "reasoning")
}

// This channel fixture supports sequential test traffic.
const makeChannel = Effect.gen(function* () {
  const constructor = yield* Socket.WebSocketConstructor
  let connection: WebSocketConnection | undefined
  let checkpoint: ChannelCheckpoint | undefined
  let pending: ChannelCheckpoint | undefined
  let opens = 0
  const sent: unknown[] = []

  const close = Effect.suspend(() => {
    const current = connection
    connection = undefined
    return current ? current.close : Effect.void
  })
  yield* Effect.addFinalizer(() => close)

  const executor: WebSocketChannelExecutor = {
    execute: (exchange: WebSocketChannelExchange) =>
      Effect.gen(function* () {
        if (!connection) {
          connection = yield* WebSocketTransport.open(exchange.connect).pipe(
            Effect.provideService(Socket.WebSocketConstructor, constructor),
          )
          opens += 1
        }
        const current = connection
        const create = yield* exchange.driver.create(checkpoint)
        if (create.mode === "full") checkpoint = undefined
        pending = undefined
        sent.push(decodeJson(create.message))
        yield* current.send(create.message)
        const decoder = new TextDecoder()
        return {
          frames: current.receive.pipe(
            Stream.map((message) => WebSocketTransport.messageText(message, decoder)),
            Stream.mapEffect((frame) => exchange.driver.observe(create, frame)),
            Stream.tap((observation) =>
              Effect.sync(() => {
                if (!terminal(observation)) return
                pending = observation.type === "completed" ? observation.checkpoint : undefined
                if (observation.type !== "completed") checkpoint = undefined
              }),
            ),
            Stream.takeUntil(terminal),
            Stream.mapEffect(observationFrame),
          ),
          complete: Effect.sync(() => {
            checkpoint = pending
            pending = undefined
          }),
        }
      }),
  }

  return {
    executor,
    sent,
    opens: () => opens,
    reconnect: (preserveCheckpoint = false) =>
      close.pipe(
        Effect.andThen(
          Effect.sync(() => {
            pending = undefined
            if (!preserveCheckpoint) checkpoint = undefined
          }),
        ),
      ),
  }
})

describe("OpenAI Responses WebSocket recorded", () => {
  recorded.effect.with("continues a tool call over one socket", { tags: ["tool", "continuation"] }, () =>
    Effect.gen(function* () {
      const channel = yield* makeChannel
      const request = ai.request({
        model,
        system: "Call get_weather once, then reply exactly: Paris is sunny.",
        prompt: "What is the weather in Paris?",
        tools: [weatherTool],
        maxTokens: 50,
        cache: "none",
      })
      const first = yield* generateResponse(request, { webSocket: session }).pipe(
        Effect.provideContext(through(channel.executor)),
      )
      const call = first.toolCalls[0]
      if (!call) yield* Effect.die("Expected get_weather tool call")
      const result = yield* ToolRuntime.dispatch([weatherRuntimeTool], call)
      const second = yield* generateResponse(
        {
          ...request,
          messages: [
            ...request.messages,
            first.message,
            Message.tool({ id: call.id, name: call.name, result: result.result }),
          ],
        },
        { webSocket: session },
      ).pipe(Effect.provideContext(through(channel.executor)))

      expect(second.text).toBe("Paris is sunny.")
      expect(channel.opens()).toBe(1)
      expect(channel.sent).toHaveLength(2)
      // The system prompt leads the first send's input, so the continuation does not repeat it.
      expect(channel.sent[1]).not.toHaveProperty("instructions")
      expect(channel.sent[1]).toMatchObject({
        previous_response_id: expect.any(String),
        input: [{ type: "function_call_output", call_id: call.id, output: expect.any(String) }],
      })
    }),
  )

  recorded.effect.with("reconstructs full context after reconnect", { tags: ["reconnect", "full-context"] }, () =>
    Effect.gen(function* () {
      const channel = yield* makeChannel
      const request = ai.request({
        model,
        system: "Follow the user's exact reply instruction.",
        prompt: "Reply exactly: Alpha.",
        maxTokens: 30,
        cache: "none",
      })
      const first = yield* generateResponse(request, { webSocket: session }).pipe(
        Effect.provideContext(through(channel.executor)),
      )
      yield* channel.reconnect()
      const second = yield* generateResponse(
        { ...request, messages: [...request.messages, first.message, Message.user("Reply exactly: Beta.")] },
        { webSocket: session },
      ).pipe(Effect.provideContext(through(channel.executor)))

      expect(first.text).toBe("Alpha.")
      expect(second.text).toBe("Beta.")
      expect(channel.opens()).toBe(2)
      expect(channel.sent[1]).not.toHaveProperty("previous_response_id")
      expect(conversation(channel.sent[1])).toMatchObject([
        { type: "message", role: "developer", content: "Follow the user's exact reply instruction." },
        { type: "message", role: "user", content: [{ type: "input_text", text: "Reply exactly: Alpha." }] },
        { role: "assistant", status: "completed", content: [{ type: "output_text", text: "Alpha." }] },
        { type: "message", role: "user", content: [{ type: "input_text", text: "Reply exactly: Beta." }] },
      ])
    }),
  )

  recorded.effect.with("recovers from explicit continuation rejection", { tags: ["continuation", "recovery"] }, () =>
    Effect.gen(function* () {
      const channel = yield* makeChannel
      const request = ai.request({
        model,
        system: "Follow the user's exact reply instruction.",
        prompt: "Reply exactly: Ready.",
        maxTokens: 30,
        cache: "none",
      })
      const first = yield* generateResponse(request, { webSocket: session }).pipe(
        Effect.provideContext(through(channel.executor)),
      )
      const continuation = {
        ...request,
        messages: [...request.messages, first.message, Message.user("Reply exactly: Recovered.")],
      }
      yield* channel.reconnect(true)
      const rejected = yield* ai
        .generate(continuation, { webSocket: session })
        .pipe(Effect.provideContext(through(channel.executor)), Effect.flip)
      const recovered = yield* generateResponse(continuation, { webSocket: session }).pipe(
        Effect.provideContext(through(channel.executor)),
      )

      expect(rejected).toMatchObject({
        reason: { _tag: "Transport", delivery: "rejected", recovery: "retry-full" },
      })
      expect(recovered.text).toBe("Recovered.")
      expect(channel.opens()).toBe(2)
      expect(channel.sent[1]).toHaveProperty("previous_response_id", expect.any(String))
      expect(channel.sent[2]).not.toHaveProperty("previous_response_id")
      expect(conversation(channel.sent[2])).toMatchObject([
        { type: "message", role: "developer", content: "Follow the user's exact reply instruction." },
        { type: "message", role: "user", content: [{ type: "input_text", text: "Reply exactly: Ready." }] },
        { role: "assistant", status: "completed", content: [{ type: "output_text", text: "Ready." }] },
        { type: "message", role: "user", content: [{ type: "input_text", text: "Reply exactly: Recovered." }] },
      ])
    }),
  )
})
