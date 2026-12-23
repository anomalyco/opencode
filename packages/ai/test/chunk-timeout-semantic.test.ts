import { describe, expect } from "bun:test"
import { Deferred, Duration, Effect, Fiber, Layer, Logger, Queue, Stream } from "effect"
import * as TestClock from "effect/testing/TestClock"
import { AI, AIError, ai, Message, StreamEvent, WebSocket } from "../src/effect.js"
import * as ProviderShared from "../src/protocols/shared.js"
import { Api } from "../src/effect-api.js"
import { Api as PromiseApi } from "../src/promise-api.js"
import { WebSocketTransport, type WebSocketChannelExecutor } from "../src/route/transport/index.js"
import { OpenAI } from "../src/providers/openai.js"
import { dynamicResponse, noHttp } from "./lib/http.js"
import { it } from "./lib/effect.js"
import { languageModel } from "./lib/model.js"
import { sseEvents } from "./lib/sse.js"
import { session, through } from "./lib/websocket.js"

const SSE = { headers: { "content-type": "text/event-stream" } }
const model = OpenAI.openai({ baseURL: "https://api.openai.test/v1/", apiKey: "test" }).model("gpt-4.1-mini")

const gatedSse = (chunks: ReadonlyArray<string>, options?: { readonly onCancel?: () => void }) => {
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
        cancel() {
          options?.onCancel?.()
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

const runWithPool = <A, E>(effect: Effect.Effect<A, E, any>, pool: WebSocket.Pool, http = noHttp) =>
  effect.pipe(Effect.provideService(WebSocket.Service, pool), Effect.provide(AI.layer.pipe(Layer.provide(http))))

const captureWarnings = () => {
  const warnings: Array<Record<string, unknown>> = []
  const logger = Logger.make<unknown, void>((options) => {
    const parts = Array.isArray(options.message) ? options.message : [options.message]
    for (const part of parts as ReadonlyArray<unknown>)
      if (typeof part === "object" && part !== null && "lastEvent" in part)
        warnings.push(part as Record<string, unknown>)
  })
  return { logger, warnings }
}

const responsesRequest = (chunk: number | false, includeRaw = false) =>
  ai.request({ model, prompt: "Hello", includeRaw, http: { timeout: { chunk } } })

const promiseModel = (api: ReturnType<typeof PromiseApi.make>) =>
  languageModel({
    id: api.name,
    provider: "local",
    api: api as unknown as Parameters<typeof languageModel>[0]["api"],
  })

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
      const error = yield* Fiber.join(fiber).pipe(Effect.ensuring(Effect.sync(() => server.cancel())))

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

  it.effect("emits raw events without resetting the timer and reports raw as the last event", () =>
    Effect.gen(function* () {
      const first = captureWarnings()
      const firstSocket = responsesWebSocket([
        { delay: "400 millis", frame: { type: "response.created", response: { id: "resp_1" } } },
        { delay: "400 millis", frame: { type: "response.in_progress", response: { id: "resp_1" } } },
      ])
      const firstSeen: Array<string> = []
      const firstFiber = yield* run(
        ai.stream(responsesRequest(1_000, true), { webSocket: session }).pipe(
          Stream.tap((event) => Effect.sync(() => firstSeen.push(event.type))),
          Stream.runDrain,
          Effect.flip,
        ),
        firstSocket.executor,
      ).pipe(Effect.provide(Logger.layer([first.logger])), Effect.forkChild({ startImmediately: true }))
      yield* Deferred.await(firstSocket.ready[0])
      yield* TestClock.adjust("400 millis")
      yield* Deferred.await(firstSocket.ready[1])
      yield* TestClock.adjust("400 millis")
      yield* Deferred.await(firstSocket.settled)
      yield* TestClock.adjust("200 millis")
      const firstError = yield* Fiber.join(firstFiber)

      expect(firstError.reason).toMatchObject({
        _tag: "Timeout",
        scope: "chunk",
        timeoutMs: 1_000,
        message: "Timed out waiting for first model output",
      })
      expect(firstSeen).toContain("raw")
      expect(firstSeen.filter((type) => type === "raw").length).toBeGreaterThanOrEqual(2)
      expect(first.warnings.at(-1)).toMatchObject({
        phase: "ttft",
        lastEvent: "raw",
        timeoutMs: 1_000,
      })

      const second = captureWarnings()
      const secondSocket = responsesWebSocket([
        { delay: "100 millis", frame: { type: "response.created", response: { id: "resp_1" } } },
        {
          delay: "100 millis",
          frame: { type: "response.output_item.added", item: { type: "message", id: "msg_1" } },
        },
        {
          delay: "100 millis",
          frame: { type: "response.output_text.delta", item_id: "msg_1", delta: "Hi" },
        },
        { delay: "400 millis", frame: { type: "response.in_progress", response: { id: "resp_1" } } },
        { delay: "400 millis", frame: { type: "response.in_progress", response: { id: "resp_1" } } },
      ])
      const secondSeen: Array<string> = []
      const secondFiber = yield* run(
        ai.stream(responsesRequest(1_000, true), { webSocket: session }).pipe(
          Stream.tap((event) => Effect.sync(() => secondSeen.push(event.type))),
          Stream.runDrain,
          Effect.flip,
        ),
        secondSocket.executor,
      ).pipe(Effect.provide(Logger.layer([second.logger])), Effect.forkChild({ startImmediately: true }))
      yield* Deferred.await(secondSocket.ready[0])
      yield* TestClock.adjust("100 millis")
      yield* Deferred.await(secondSocket.ready[1])
      yield* TestClock.adjust("100 millis")
      yield* Deferred.await(secondSocket.ready[2])
      yield* TestClock.adjust("100 millis")
      yield* Deferred.await(secondSocket.ready[3])
      yield* TestClock.adjust("400 millis")
      yield* Deferred.await(secondSocket.ready[4])
      yield* TestClock.adjust("400 millis")
      yield* Deferred.await(secondSocket.settled)
      yield* TestClock.adjust("200 millis")
      const secondError = yield* Fiber.join(secondFiber)

      expect(secondError.reason).toMatchObject({
        _tag: "Timeout",
        scope: "chunk",
        timeoutMs: 1_000,
        message: "Timed out waiting for model output",
      })
      expect(secondSeen).toContain("raw")
      expect(secondSeen).toContain("text-delta")
      expect(second.warnings.at(-1)).toMatchObject({
        phase: "idle",
        lastEvent: "raw",
        timeoutMs: 1_000,
      })
    }),
  )

  it.effect("Promise Api.make times out SSE keepalives and cancels the upstream body", () =>
    Effect.gen(function* () {
      const canceled = Deferred.makeUnsafe<void>()
      let generatorClosed = false
      const server = gatedSse([": keep-alive\n\n", ": keep-alive\n\n", ": keep-alive\n\n"], {
        onCancel: () => Deferred.doneUnsafe(canceled, Effect.void),
      })
      const api = PromiseApi.make({
        name: "promise-keepalive",
        kind: "language",
        async *stream(_request, { fetch }) {
          const response = await fetch("https://custom.test/v1/keepalive", { method: "POST", body: "{}" })
          const reader = response.body!.getReader()
          try {
            while (true) {
              const chunk = await reader.read()
              if (chunk.done) break
            }
          } finally {
            generatorClosed = true
          }
        },
      })
      const fiber = yield* ai
        .generate(ai.request({ model: promiseModel(api), prompt: "Hello", http: { timeout: { chunk: 1_000 } } }))
        .pipe(Effect.provide(server.layer), Effect.flip, Effect.forkChild({ startImmediately: true }))
      yield* Deferred.await(server.requested[0])
      yield* TestClock.adjust("400 millis")
      server.release(0)
      yield* Deferred.await(server.requested[1])
      yield* TestClock.adjust("400 millis")
      server.release(1)
      yield* Deferred.await(server.requested[2])
      yield* TestClock.adjust("200 millis")
      const error = yield* Fiber.join(fiber).pipe(Effect.ensuring(Effect.sync(() => server.cancel())))

      expect(error.reason).toMatchObject({ _tag: "Timeout", operation: "read", scope: "chunk", timeoutMs: 1_000 })
      yield* Deferred.await(canceled)
      expect(generatorClosed).toBe(true)
    }),
  )

  it.effect("suspends the semantic timer while an Api.make request waits for headers", () =>
    Effect.gen(function* () {
      const slowHeaders = dynamicResponse((input) =>
        Effect.sleep("5 seconds").pipe(
          Effect.as(input.respond("Hello", { headers: { "content-type": "text/plain" } })),
        ),
      )
      const api = PromiseApi.make({
        name: "promise-slow-headers",
        kind: "language",
        async *stream(_request, { fetch }) {
          const response = await fetch("https://custom.test/v1/slow", { method: "POST", body: "{}" })
          const text = await response.text()
          yield StreamEvent.textDelta({ id: "text-0", text })
          yield StreamEvent.finish({ reason: "stop" })
        },
      })
      const fiber = yield* ai
        .generate(
          ai.request({
            model: promiseModel(api),
            prompt: "Hello",
            http: { timeout: { chunk: 1_000, headers: 10_000 } },
          }),
        )
        .pipe(Effect.provide(slowHeaders), Effect.forkChild({ startImmediately: true }))
      yield* TestClock.adjust("5 seconds")
      const response = yield* Fiber.join(fiber)

      expect(Message.text(response.message)).toBe("Hello")
      expect(response.finish?.reason).toBe("stop")
    }),
  )

  it.effect("honors per-call webSocket idleTimeout false and numeric overrides", () =>
    Effect.gen(function* () {
      const disabledFrames = [
        { delay: "600 millis", frame: { type: "response.created", response: { id: "resp_1" } } },
        { delay: "600 millis", frame: { type: "response.in_progress", response: { id: "resp_1" } } },
        {
          delay: "100 millis",
          frame: { type: "response.output_item.added", item: { type: "message", id: "msg_1" } },
        },
        {
          delay: "100 millis",
          frame: { type: "response.output_text.delta", item_id: "msg_1", delta: "Hi" },
        },
        { delay: "1 millis", frame: { type: "response.completed", response: { id: "resp_1", status: "completed" } } },
      ]
      const disabledTimed = timedReceive(disabledFrames)
      const disabledPool = yield* WebSocket.pool({
        connector: {
          connect: () => Effect.succeed({ send: () => Effect.void, receive: disabledTimed.stream, close: Effect.void }),
        },
      })
      const disabledFiber = yield* runWithPool(
        ai.generate(responsesRequest(1_000), { webSocket: { session: "disabled", idleTimeout: false } }),
        disabledPool,
      ).pipe(Effect.forkChild({ startImmediately: true }))
      for (let index = 0; index < disabledFrames.length; index++) {
        yield* Deferred.await(disabledTimed.ready[index])
        yield* TestClock.adjust(disabledFrames[index].delay)
      }
      const disabledResponse = yield* Fiber.join(disabledFiber)

      expect(Message.text(disabledResponse.message)).toBe("Hi")
      expect(disabledResponse.finish?.reason).toBe("stop")

      const overrideFrames = [
        { delay: "1 millis", frame: { type: "response.created", response: { id: "resp_1" } } },
        { delay: "30 millis", frame: { type: "response.in_progress", response: { id: "resp_1" } } },
        { delay: "30 millis", frame: { type: "response.in_progress", response: { id: "resp_1" } } },
        { delay: "30 millis", frame: { type: "response.in_progress", response: { id: "resp_1" } } },
        { delay: "500 millis", frame: { type: "response.completed", response: { id: "resp_1", status: "completed" } } },
      ]
      const overrideTimed = timedReceive(overrideFrames)
      const overridePool = yield* WebSocket.pool({
        connector: {
          connect: () => Effect.succeed({ send: () => Effect.void, receive: overrideTimed.stream, close: Effect.void }),
        },
      })
      const overrideFiber = yield* runWithPool(
        ai.generate(responsesRequest(1_000), { webSocket: { session: "override", idleTimeout: 100 } }),
        overridePool,
      ).pipe(Effect.flip, Effect.forkChild({ startImmediately: true }))
      for (let index = 0; index < 4; index++) {
        yield* Deferred.await(overrideTimed.ready[index])
        yield* TestClock.adjust(overrideFrames[index].delay)
      }
      yield* Deferred.await(overrideTimed.ready[4])
      yield* TestClock.adjust("10 millis")
      const overrideError = yield* Fiber.join(overrideFiber)

      expect(overrideError.reason).toMatchObject({
        _tag: "Timeout",
        operation: "read",
        scope: "chunk",
        timeoutMs: 100,
      })
    }),
  )

  it.effect("does not charge WebSocket connect or HTTP fallback header waits to the semantic timer", () =>
    Effect.gen(function* () {
      const connectedFrames = [
        { type: "response.created", response: { id: "resp_1" } },
        { type: "response.output_item.added", item: { type: "message", id: "msg_1" } },
        { type: "response.output_text.delta", item_id: "msg_1", delta: "Hi" },
        { type: "response.completed", response: { id: "resp_1", status: "completed" } },
      ]
      const connecting = Deferred.makeUnsafe<void>()
      const connectingPool = yield* WebSocket.pool({
        connector: {
          connect: () =>
            Effect.gen(function* () {
              yield* Deferred.succeed(connecting, undefined)
              yield* Effect.sleep("5 seconds")
              const messages = yield* Queue.unbounded<string, AIError>()
              return {
                send: () =>
                  Effect.sync(() => {
                    for (const frame of connectedFrames) Queue.offerUnsafe(messages, ProviderShared.encodeJson(frame))
                  }),
                receive: Stream.fromQueue(messages),
                close: Queue.shutdown(messages),
              }
            }),
        },
      })
      const connectingFiber = yield* runWithPool(
        ai.generate(responsesRequest(1_000), { webSocket: { session: "connect" } }),
        connectingPool,
      ).pipe(Effect.forkChild({ startImmediately: true }))
      yield* Deferred.await(connecting)
      yield* TestClock.adjust("5 seconds")
      const connectingResponse = yield* Fiber.join(connectingFiber)

      expect(Message.text(connectingResponse.message)).toBe("Hi")

      const body = sseEvents(
        { type: "response.created", response: { id: "resp_1" } },
        { type: "response.output_item.added", item: { type: "message", id: "msg_1" } },
        { type: "response.output_text.delta", item_id: "msg_1", delta: "Hi" },
        { type: "response.completed", response: { id: "resp_1", status: "completed" } },
      )
      const headersRequested = Deferred.makeUnsafe<void>()
      const slowHeaders = dynamicResponse((input) =>
        Deferred.succeed(headersRequested, undefined).pipe(
          Effect.andThen(Effect.sleep("5 seconds")),
          Effect.as(input.respond(body, SSE)),
        ),
      )
      const refused: WebSocket.Connector = {
        connect: () =>
          Effect.fail(
            new AIError({
              reason: new AIError.Network({
                message: "refused",
                transport: "websocket",
                operation: "request",
                phase: "connect",
                delivery: "not-sent",
              }),
            }),
          ),
      }
      const fallbackPool = yield* WebSocket.pool({ connector: refused })
      const fallbackFiber = yield* runWithPool(
        ai.generate(ai.request({ model, prompt: "Hello", http: { timeout: { chunk: 1_000, headers: 10_000 } } }), {
          webSocket: { session: "fallback" },
        }),
        fallbackPool,
        slowHeaders,
      ).pipe(Effect.forkChild({ startImmediately: true }))
      yield* Deferred.await(headersRequested)
      yield* TestClock.adjust("5 seconds")
      const fallbackResponse = yield* Fiber.join(fallbackFiber)

      expect(Message.text(fallbackResponse.message)).toBe("Hi")
    }),
  )

  it.effect("fails cleanly with AIError.Timeout for fractional and sub-ms chunk durations", () =>
    Effect.gen(function* () {
      const server = dynamicResponse((input) =>
        Effect.sync(() =>
          input.respond(
            new ReadableStream<Uint8Array>({
              pull() {
                return new Promise<void>(() => {})
              },
            }),
            SSE,
          ),
        ),
      )
      const cases = [
        { chunk: 1.5, timeoutMs: 2, adjust: "2 millis" },
        { chunk: Duration.millis(0.5), timeoutMs: 1, adjust: "1 millis" },
      ] as const
      for (const item of cases) {
        const fiber = yield* ai
          .generate(ai.request({ model, prompt: "Hello", http: { timeout: { chunk: item.chunk } } }))
          .pipe(Effect.provide(server), Effect.flip, Effect.forkChild({ startImmediately: true }))
        yield* TestClock.adjust(item.adjust)
        const error = yield* Fiber.join(fiber)
        expect(error.reason).toMatchObject({
          _tag: "Timeout",
          operation: "read",
          scope: "chunk",
          timeoutMs: item.timeoutMs,
        })
      }
    }),
  )

  it.effect("does not charge a downstream consumer pause between pulls to the semantic timer", () =>
    Effect.gen(function* () {
      const queue = yield* Queue.unbounded<StreamEvent, AIError>()
      const api = Api.make({
        name: "slow-consumer",
        kind: "language",
        stream: () => Stream.fromQueue(queue).pipe(Stream.takeUntil((event) => event.type === "finish")),
      })
      const paused = Deferred.makeUnsafe<void>()
      const seen: Array<string> = []
      let pausedOnce = false
      const fiber = yield* ai
        .stream(
          ai.request({
            model: languageModel({ id: "slow-consumer", provider: "local", api }),
            prompt: "Hello",
            http: { timeout: { chunk: 1_000 } },
          }),
        )
        .pipe(
          Stream.runForEach((event) =>
            Effect.gen(function* () {
              seen.push(event.type)
              if (pausedOnce) return
              pausedOnce = true
              yield* Deferred.succeed(paused, undefined)
              yield* Effect.sleep("5 seconds")
            }),
          ),
        )
        .pipe(Effect.provide(AI.layer.pipe(Layer.provide(noHttp))), Effect.forkChild({ startImmediately: true }))
      yield* Queue.offer(queue, StreamEvent.textDelta({ id: "text-0", text: "Hi" }))
      yield* Deferred.await(paused)
      yield* TestClock.adjust("5 seconds")
      yield* Queue.offer(queue, StreamEvent.textDelta({ id: "text-0", text: " there" }))
      yield* Queue.offer(queue, StreamEvent.finish({ reason: "stop" }))
      yield* Fiber.join(fiber)

      expect(seen).toEqual(["text-delta", "text-delta", "finish"])
    }),
  )
})
