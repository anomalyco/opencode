import { describe, expect } from "bun:test"
import { Deferred, Effect, Fiber, Layer, Stream } from "effect"
import * as TestClock from "effect/testing/TestClock"
import { AI, ai, Message } from "../src/effect.js"
import * as ProviderShared from "../src/protocols/shared.js"
import { WebSocketTransport, type WebSocketChannelExecutor } from "../src/route/transport/index.js"
import { OpenAI } from "../src/providers/openai.js"
import { dynamicResponse, noHttp } from "./lib/http.js"
import { it } from "./lib/effect.js"
import { session, through } from "./lib/websocket.js"

const SSE = { headers: { "content-type": "text/event-stream" } }
const model = OpenAI.openai({ baseURL: "https://api.openai.test/v1/", apiKey: "test" }).model("gpt-4.1-mini")

const gatedSse = (chunks: ReadonlyArray<string>) => {
  const requested = chunks.map(() => Deferred.makeUnsafe<void>())
  const released = chunks.map(() => Promise.withResolvers<void>())
  const layer = dynamicResponse((input) =>
    Effect.sync(() => {
      const encoder = new TextEncoder()
      let index = 0
      const body = new ReadableStream<Uint8Array>({
        async pull(controller) {
          const chunk = chunks[index]
          if (chunk === undefined) {
            await new Promise<void>(() => {})
            return
          }
          const current = index++
          Deferred.doneUnsafe(requested[current], Effect.void)
          await released[current].promise
          controller.enqueue(encoder.encode(chunk))
        },
      })
      return input.respond(body, SSE)
    }),
  )
  return {
    layer,
    requested,
    release: (index: number) => released[index].resolve(),
    cancel: () => released.forEach((gate) => gate.resolve()),
  }
}

const timedReceive = (frames: ReadonlyArray<{ readonly delay: string; readonly frame: unknown }>) => {
  const ready = frames.map(() => Deferred.makeUnsafe<void>())
  const settled = Deferred.makeUnsafe<void>()
  const stream = frames.reduceRight(
    (rest, item, index) =>
      Stream.concat(
        Stream.fromEffect(
          Effect.gen(function* () {
            yield* Deferred.succeed(ready[index], undefined)
            yield* Effect.sleep(item.delay)
            return ProviderShared.encodeJson(item.frame)
          }),
        ),
        rest,
      ),
    Stream.fromEffect(Deferred.succeed(settled, undefined).pipe(Effect.andThen(Effect.never))),
  )
  return { stream, ready, settled }
}

const responsesWebSocket = (frames: ReadonlyArray<{ readonly delay: string; readonly frame: unknown }>) => {
  const timed = timedReceive(frames)
  const executor = WebSocketTransport.makeDirect(() =>
    Effect.succeed({
      send: () => Effect.void,
      receive: timed.stream,
      close: Effect.void,
    }),
  )
  return { executor, ...timed }
}

const run = <A, E>(effect: Effect.Effect<A, E, any>, executor: WebSocketChannelExecutor) =>
  effect.pipe(Effect.provideContext(through(executor)), Effect.provide(AI.layer.pipe(Layer.provide(noHttp))))

const responsesRequest = (chunk: number | false) => ai.request({ model, prompt: "Hello", http: { timeout: { chunk } } })

describe("semantic stream chunk timeout", () => {
  it.effect("times out after SSE keepalive comments keep the HTTP body alive", () =>
    Effect.gen(function* () {
      const server = gatedSse([": keep-alive\n\n", ": keep-alive\n\n", ": keep-alive\n\n"])
      const fiber = yield* ai
        .generate(ai.request({ model, prompt: "Hello", http: { timeout: { chunk: 1_000 } } }))
        .pipe(Effect.provide(server.layer), Effect.flip, Effect.forkChild({ startImmediately: true }))
      yield* Deferred.await(server.requested[0])
      yield* TestClock.adjust("400 millis")
      server.release(0)
      yield* Deferred.await(server.requested[1])
      yield* TestClock.adjust("400 millis")
      server.release(1)
      yield* Deferred.await(server.requested[2])
      yield* TestClock.adjust("200 millis")
      const error = yield* Fiber.join(fiber)
      server.cancel()

      expect(error.reason).toMatchObject({
        _tag: "Timeout",
        operation: "read",
        scope: "chunk",
        timeoutMs: 1_000,
      })
    }),
  )

  it.effect("times out when OpenAI Responses only emits response.created and response.in_progress", () =>
    Effect.gen(function* () {
      const socket = responsesWebSocket([
        { delay: "400 millis", frame: { type: "response.created", response: { id: "resp_1" } } },
        { delay: "400 millis", frame: { type: "response.in_progress", response: { id: "resp_1" } } },
      ])
      const fiber = yield* run(
        ai.generate(responsesRequest(1_000), { webSocket: session }).pipe(Effect.flip),
        socket.executor,
      ).pipe(Effect.forkChild({ startImmediately: true }))
      yield* Deferred.await(socket.ready[0])
      yield* TestClock.adjust("400 millis")
      yield* Deferred.await(socket.ready[1])
      yield* TestClock.adjust("400 millis")
      yield* Deferred.await(socket.settled)
      yield* TestClock.adjust("200 millis")
      const error = yield* Fiber.join(fiber)

      expect(error.reason).toMatchObject({
        _tag: "Timeout",
        operation: "read",
        scope: "chunk",
        timeoutMs: 1_000,
      })
    }),
  )

  it.effect("resets the timer on semantic output events", () =>
    Effect.gen(function* () {
      const socket = responsesWebSocket([
        { delay: "200 millis", frame: { type: "response.created", response: { id: "resp_1" } } },
        {
          delay: "190 millis",
          frame: { type: "response.output_item.added", item: { type: "message", id: "msg_1" } },
        },
        {
          delay: "210 millis",
          frame: { type: "response.output_text.delta", item_id: "msg_1", delta: "Hi" },
        },
        { delay: "500 millis", frame: { type: "response.completed", response: { id: "resp_1" } } },
      ])
      const fiber = yield* run(ai.generate(responsesRequest(1_000), { webSocket: session }), socket.executor).pipe(
        Effect.forkChild({ startImmediately: true }),
      )
      yield* Deferred.await(socket.ready[0])
      yield* TestClock.adjust("200 millis")
      yield* Deferred.await(socket.ready[1])
      yield* TestClock.adjust("190 millis")
      yield* Deferred.await(socket.ready[2])
      yield* TestClock.adjust("210 millis")
      yield* Deferred.await(socket.ready[3])
      yield* TestClock.adjust("500 millis")
      const response = yield* Fiber.join(fiber)

      expect(Message.text(response.message)).toBe("Hi")
      expect(response.finish?.reason).toBe("stop")
    }),
  )

  it.effect("disables the semantic timer when chunk timeout is false", () =>
    Effect.gen(function* () {
      const socket = responsesWebSocket([
        { delay: "1 hour", frame: { type: "response.created", response: { id: "resp_1" } } },
        { delay: "2 hours", frame: { type: "response.completed", response: { id: "resp_1" } } },
      ])
      const fiber = yield* run(ai.generate(responsesRequest(false), { webSocket: session }), socket.executor).pipe(
        Effect.forkChild({ startImmediately: true }),
      )
      yield* Deferred.await(socket.ready[0])
      yield* TestClock.adjust("1 hour")
      yield* Deferred.await(socket.ready[1])
      yield* TestClock.adjust("2 hours")
      const response = yield* Fiber.join(fiber)

      expect(response.finish?.reason).toBe("stop")
    }),
  )
})
