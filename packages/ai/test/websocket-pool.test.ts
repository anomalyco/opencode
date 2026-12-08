import { describe, expect, test } from "bun:test"
import { AI as PromiseAI, WebSocket as PromiseWebSocket } from "../src/index.js"
import { Effect, Fiber, Layer, Queue, Stream } from "effect"
import { Headers } from "effect/http"
import { TestClock } from "effect/testing"
import { AI, ai, AIError, InvalidRequestError, Message, TransportError, WebSocket } from "../src/effect.js"
import type { ChannelObservation, WebSocketChannelExchange } from "../src/route/transport/index.js"
import { WebSocketPool } from "../src/route/transport/websocket-pool.js"
import { OpenAI } from "../src/providers/openai.js"
import { it } from "./lib/effect.js"
import { noHttp } from "./lib/http.js"

const sockets = () => {
  const opened: Array<{ session: string; handshake: WebSocket.Handshake; sent: string[]; closed: number }> = []
  const connector: WebSocket.Connector = {
    connect: (session, handshake) =>
      Effect.gen(function* () {
        const messages = yield* Queue.unbounded<string, AIError>()
        const record = { session, handshake, sent: [] as string[], closed: 0 }
        opened.push(record)
        return {
          send: (frame) =>
            Effect.sync(() => {
              record.sent.push(frame)
              Queue.offerUnsafe(messages, `completed:${frame}`)
            }),
          receive: Stream.fromQueue(messages),
          close: Effect.sync(() => {
            record.closed++
          }).pipe(Effect.andThen(Queue.shutdown(messages)), Effect.asVoid),
        }
      }),
  }
  return { connector, opened }
}

const exchange = (
  id: string,
  input: {
    readonly headers?: Record<string, string>
    readonly rotateAfterMs?: number
    readonly checkpoints?: Array<unknown>
    readonly observe?: () => ChannelObservation
  } = {},
): WebSocketChannelExchange => ({
  connect: {
    url: "wss://provider.test/responses",
    headers: Headers.fromInput(input.headers),
    rotateAfterMs: input.rotateAfterMs,
  },
  fallback: () => Stream.make(`fallback:${id}`),
  driver: {
    create: (checkpoint) =>
      Effect.sync(() => {
        input.checkpoints?.push(checkpoint)
        return { message: id, mode: checkpoint ? "incremental" : "full" }
      }),
    observe: (_create, frame) =>
      Effect.succeed(input.observe?.() ?? { type: "completed", frame, checkpoint: { protocol: "test", value: id } }),
  },
})

const run = (pool: WebSocket.Pool, options: WebSocket.Options, item: WebSocketChannelExchange) =>
  Effect.gen(function* () {
    const execution = yield* WebSocketPool.executor(pool, options).execute(item)
    return Array.from(yield* Stream.runCollect(execution.frames.pipe(Stream.onEnd(execution.complete))))
  }).pipe(Effect.scoped)

const rejection = (recovery: "retry-full" | "rotate-and-retry-full"): ChannelObservation => ({
  type: "rejected",
  recovery,
  error: new AIError({
    reason: new TransportError({
      message: "rejected",
      transport: "websocket",
      operation: "read",
      phase: "receive",
      delivery: "rejected",
      recovery,
    }),
  }),
})

describe("WebSocket pool", () => {
  it.effect("reuses one socket per session and keeps sessions apart", () =>
    Effect.gen(function* () {
      const fixture = sockets()
      const events: WebSocket.Event[] = []
      const pool = yield* WebSocket.pool({
        connector: fixture.connector,
        onEvent: (event) => Effect.sync(() => events.push(event)),
      })
      yield* run(pool, { session: "a" }, exchange("first"))
      yield* run(pool, { session: "a" }, exchange("second"))
      yield* run(pool, { session: "b" }, exchange("third"))

      expect(fixture.opened.map((socket) => [socket.session, socket.sent])).toEqual([
        ["a", ["first", "second"]],
        ["b", ["third"]],
      ])
      expect(events.filter((event) => event.session === "a").map((event) => event.type)).toEqual([
        "connect",
        "send",
        "terminal",
        "reuse",
        "send",
        "terminal",
      ])
      expect(events.find((event) => event.type === "terminal")?.attributes).toEqual({ type: "completed" })
    }),
  )

  it.effect("rotates a socket once it reaches the provider's age limit", () =>
    Effect.gen(function* () {
      const fixture = sockets()
      const events: WebSocket.Event[] = []
      const checkpoints: unknown[] = []
      const pool = yield* WebSocket.pool({
        connector: fixture.connector,
        onEvent: (event) => Effect.sync(() => events.push(event)),
      })
      yield* run(pool, { session: "a" }, exchange("first", { rotateAfterMs: 1_000, checkpoints }))
      yield* TestClock.adjust(999)
      yield* run(pool, { session: "a" }, exchange("second", { rotateAfterMs: 1_000, checkpoints }))
      yield* TestClock.adjust(1)
      yield* run(pool, { session: "a" }, exchange("third", { rotateAfterMs: 1_000, checkpoints }))

      expect(fixture.opened.map((socket) => socket.sent)).toEqual([["first", "second"], ["third"]])
      expect(fixture.opened[0]?.closed).toBe(1)
      // A checkpoint belongs to its socket: the rotated request is sent in full.
      expect(checkpoints).toEqual([undefined, { protocol: "test", value: "first" }, undefined])
      expect(events.find((event) => event.type === "rotation")?.attributes).toEqual({ reason: "age" })
    }),
  )

  it.effect("selects the socket from the handshake, call hooks before pool hooks", () =>
    Effect.gen(function* () {
      const fixture = sockets()
      const tokens = ["one", "one", "two"]
      const pool = yield* WebSocket.pool({
        connector: fixture.connector,
        onHandshake: (input) =>
          Effect.succeed({ url: input.url, headers: { ...input.headers, authorization: `Bearer ${tokens.shift()}` } }),
        onSend: (input) => Effect.succeed(`${input.frame}>pool`),
        onReceive: (input) => Effect.succeed(`${input.frame}>pool`),
      })
      const call: WebSocket.Options = {
        session: "a",
        onHandshake: (input) =>
          Effect.succeed({ url: input.url, headers: { ...input.headers, "x-call": input.session } }),
        onSend: (input) => Effect.succeed(`${input.frame}>call`),
        onReceive: (input) => Effect.succeed(`${input.frame}>call`),
      }
      const frames = yield* run(pool, call, exchange("first"))
      yield* run(pool, call, exchange("second"))
      yield* run(pool, call, exchange("third"))

      expect(frames).toEqual(["completed:first>call>pool>pool>call"])
      expect(fixture.opened.map((socket) => socket.handshake.headers)).toEqual([
        { "x-call": "a", authorization: "Bearer one" },
        { "x-call": "a", authorization: "Bearer two" },
      ])
      expect(fixture.opened.map((socket) => socket.sent)).toEqual([
        ["first>call>pool", "second>call>pool"],
        ["third>call>pool"],
      ])
    }),
  )

  it.effect("commits a checkpoint only after the call completes", () =>
    Effect.gen(function* () {
      const fixture = sockets()
      const checkpoints: unknown[] = []
      const pool = yield* WebSocket.pool({ connector: fixture.connector })
      const executor = WebSocketPool.executor(pool, { session: "a" })
      yield* run(pool, { session: "a" }, exchange("first", { checkpoints }))
      // Read to the end without acknowledging completion: the staged checkpoint is dropped.
      yield* Effect.gen(function* () {
        const execution = yield* executor.execute(exchange("second", { checkpoints }))
        yield* Stream.runDrain(execution.frames)
      }).pipe(Effect.scoped)
      yield* run(pool, { session: "a" }, exchange("third", { checkpoints }))

      expect(checkpoints).toEqual([undefined, { protocol: "test", value: "first" }, undefined])
      expect(fixture.opened).toHaveLength(1)
    }),
  )

  it.effect("drops the socket after a rejection so the retry is sent in full on a new one", () =>
    Effect.gen(function* () {
      for (const recovery of ["retry-full", "rotate-and-retry-full"] as const) {
        const fixture = sockets()
        const checkpoints: unknown[] = []
        const events: WebSocket.Event[] = []
        const pool = yield* WebSocket.pool({
          connector: fixture.connector,
          onEvent: (event) => Effect.sync(() => events.push(event)),
        })
        yield* run(pool, { session: "a" }, exchange("first", { checkpoints }))
        const error = yield* run(
          pool,
          { session: "a" },
          exchange("rejected", { checkpoints, observe: () => rejection(recovery) }),
        ).pipe(Effect.flip)
        yield* run(pool, { session: "a" }, exchange("retry", { checkpoints }))

        expect(error.reason._tag === "Transport" && error.reason.recovery).toBe(recovery)
        expect(checkpoints).toEqual([undefined, { protocol: "test", value: "first" }, undefined])
        expect(fixture.opened.map((socket) => socket.sent)).toEqual([["first", "rejected"], ["retry"]])
        expect(events.find((event) => event.type === "rejection")?.attributes).toEqual({ recovery })
      }
    }),
  )

  it.effect("falls back to HTTP when a socket cannot open, by fallback mode", () =>
    Effect.gen(function* () {
      const attempts = { count: 0 }
      const connector: WebSocket.Connector = {
        connect: () =>
          Effect.suspend(() => {
            attempts.count++
            return Effect.fail(
              new AIError({
                reason: new TransportError({
                  message: "refused",
                  transport: "websocket",
                  operation: "request",
                  phase: "connect",
                  delivery: "not-sent",
                }),
              }),
            )
          }),
      }
      const twice = (fallback: WebSocket.Fallback) =>
        Effect.gen(function* () {
          attempts.count = 0
          const pool = yield* WebSocket.pool({ connector, fallback })
          const first = yield* run(pool, { session: "a" }, exchange("first")).pipe(Effect.result)
          const second = yield* run(pool, { session: "a" }, exchange("second")).pipe(Effect.result)
          return { first, second, attempts: attempts.count }
        }).pipe(Effect.scoped)

      const sticky = yield* twice("sticky")
      expect(sticky.attempts).toBe(1)
      expect(sticky.second._tag === "Success" && sticky.second.success).toEqual(["fallback:second"])

      const request = yield* twice("request")
      expect(request.attempts).toBe(2)
      expect(request.second._tag === "Success" && request.second.success).toEqual(["fallback:second"])

      const never = yield* twice("never")
      expect(never.attempts).toBe(2)
      expect(never.first._tag === "Failure" && never.first.failure.reason._tag).toBe("Transport")
    }),
  )

  it.effect("falls back to HTTP and opens no socket once a connect times out", () =>
    Effect.gen(function* () {
      const opened = { count: 0 }
      const pool = yield* WebSocket.pool({
        connectTimeout: 100,
        connector: { connect: () => Effect.sync(() => opened.count++).pipe(Effect.andThen(Effect.never)) },
      })
      const fiber = yield* run(pool, { session: "a" }, exchange("first")).pipe(
        Effect.forkChild({ startImmediately: true }),
      )
      yield* TestClock.adjust(100)
      expect(yield* Fiber.join(fiber)).toEqual(["fallback:first"])
      expect(yield* run(pool, { session: "a" }, exchange("second"))).toEqual(["fallback:second"])
      expect(opened.count).toBe(1)
    }),
  )

  it.effect("closes one session or all of them, and forgets their fallback", () =>
    Effect.gen(function* () {
      const fixture = sockets()
      const pool = yield* WebSocket.pool({ connector: fixture.connector })
      yield* run(pool, { session: "a" }, exchange("a"))
      yield* run(pool, { session: "b" }, exchange("b"))
      yield* pool.close("a")
      expect(fixture.opened.map((socket) => socket.closed)).toEqual([1, 0])
      yield* run(pool, { session: "a" }, exchange("again"))
      yield* pool.closeAll
      expect(fixture.opened.map((socket) => socket.closed)).toEqual([1, 1, 1])
      yield* run(pool, { session: "b" }, exchange("after"))
      expect(fixture.opened).toHaveLength(4)
    }),
  )

  it.effect("closes its sockets when its scope closes", () =>
    Effect.gen(function* () {
      const fixture = sockets()
      yield* Effect.gen(function* () {
        const pool = yield* WebSocket.pool({ connector: fixture.connector })
        yield* run(pool, { session: "a" }, exchange("first"))
      }).pipe(Effect.scoped)
      expect(fixture.opened.map((socket) => socket.closed)).toEqual([1])
    }),
  )
})

const model = OpenAI.openai({ apiKey: "test" }).model("gpt-5.3-codex")

// Answers every `response.create` with one text response, numbered per socket.
const responses = () => {
  const sent: unknown[] = []
  let count = 0
  const connector: WebSocket.Connector = {
    connect: () =>
      Effect.gen(function* () {
        const messages = yield* Queue.unbounded<string, AIError>()
        return {
          send: (frame) =>
            Effect.sync(() => {
              sent.push(JSON.parse(frame))
              const id = `resp_${++count}`
              for (const event of [
                { type: "response.created", response: { id } },
                {
                  type: "response.output_text.delta",
                  item_id: `msg_${count}`,
                  output_index: 0,
                  delta: `answer ${count}`,
                },
                {
                  type: "response.output_item.done",
                  output_index: 0,
                  item: {
                    type: "message",
                    id: `msg_${count}`,
                    role: "assistant",
                    status: "completed",
                    content: [{ type: "output_text", text: `answer ${count}`, annotations: [] }],
                  },
                },
                { type: "response.completed", response: { id, status: "completed" } },
              ])
                Queue.offerUnsafe(messages, JSON.stringify(event))
            }),
          receive: Stream.fromQueue(messages),
          close: Queue.shutdown(messages).pipe(Effect.asVoid),
        }
      }),
  }
  return { connector, sent }
}

describe("WebSocket calls", () => {
  it.effect("continues a session over the pool in context", () => {
    const fixture = responses()
    return Effect.gen(function* () {
      const request = ai.request({ model, prompt: "hello" })
      const first = yield* ai.generate(request, { webSocket: { session: "chat" } })
      expect(Message.text(first.message)).toBe("answer 1")
      const second = yield* ai.generate(
        { ...request, messages: [...request.messages, first.message, Message.user("more")] },
        { webSocket: { session: "chat" } },
      )
      expect(Message.text(second.message)).toBe("answer 2")
      const frames = fixture.sent as Array<Record<string, unknown>>
      expect(frames.map((frame) => [frame.type, frame.previous_response_id])).toEqual([
        ["response.create", undefined],
        ["response.create", "resp_1"],
      ])
      expect(frames[1]?.input).toEqual([
        { type: "message", role: "user", content: [{ type: "input_text", text: "more" }] },
      ])
    }).pipe(Effect.provide(Layer.mergeAll(AI.layerWith(noHttp), WebSocket.layer({ connector: fixture.connector }))))
  })

  it.effect("fails a session call when no WebSocket pool is in context", () =>
    Effect.gen(function* () {
      const error = yield* ai
        .generate({ model, prompt: "hello" }, { webSocket: { session: "chat" } })
        .pipe(Effect.provide(AI.layerWith(noHttp)), Effect.flip)
      expect(error.reason).toBeInstanceOf(InvalidRequestError)
    }),
  )
})

// The same responder as `responses`, as a Promise connector over an async iterable.
const promiseResponses = () => {
  const sent: Array<Record<string, unknown>> = []
  const sockets: Array<{ closed: boolean }> = []
  let count = 0
  const connector: PromiseWebSocket.Connector = {
    connect: () => {
      const frames: string[] = []
      const socket = { closed: false }
      sockets.push(socket)
      let wake: (() => void) | undefined
      return {
        send: (frame) => {
          sent.push(JSON.parse(frame))
          const id = `resp_${++count}`
          frames.push(
            JSON.stringify({ type: "response.created", response: { id } }),
            JSON.stringify({
              type: "response.output_item.done",
              output_index: 0,
              item: {
                type: "message",
                id: `msg_${count}`,
                role: "assistant",
                status: "completed",
                content: [{ type: "output_text", text: `answer ${count}`, annotations: [] }],
              },
            }),
            JSON.stringify({ type: "response.completed", response: { id, status: "completed" } }),
          )
          wake?.()
        },
        receive: {
          async *[Symbol.asyncIterator]() {
            while (!socket.closed) {
              const frame = frames.shift()
              if (frame !== undefined) yield frame
              else await new Promise<void>((resolve) => (wake = resolve))
            }
          },
        },
        close: () => {
          socket.closed = true
          wake?.()
        },
      }
    },
  }
  return { connector, sent, sockets }
}

const noFetch = () => Promise.reject(new Error("unexpected HTTP request"))

describe("Promise WebSocket", () => {
  test("a shared pool reuses the session's socket and closes it on request", async () => {
    const fixture = promiseResponses()
    const events: string[] = []
    const pool = PromiseWebSocket.pool({
      connector: fixture.connector,
      onEvent: (event) => events.push(event.type),
      onSend: async (input) => input.frame,
    })
    const client = PromiseAI.make({ fetch: noFetch, webSocket: pool })
    const request = { model, prompt: "hello" }
    const first = await client.generate(request, { webSocket: { session: "chat" } })
    await client.generate(
      { model, messages: [Message.user("hello"), first.message, Message.user("more")] },
      { webSocket: { session: "chat" } },
    )
    expect(fixture.sent.map((frame) => frame.previous_response_id)).toEqual([undefined, "resp_1"])
    expect(fixture.sockets).toEqual([{ closed: false }])
    await pool.close("chat")
    expect(fixture.sockets).toEqual([{ closed: true }])
    expect(events).toEqual(["connect", "send", "terminal", "reuse", "send", "terminal", "close"])
    await client.dispose()
  })

  test("a connector opens one socket per request and sends it in full", async () => {
    const fixture = promiseResponses()
    const client = PromiseAI.make({ fetch: noFetch, webSocket: fixture.connector })
    const first = await client.generate({ model, prompt: "hello" }, { webSocket: { session: "chat" } })
    await client.generate(
      { model, messages: [Message.user("hello"), first.message, Message.user("more")] },
      { webSocket: { session: "chat" } },
    )
    expect(fixture.sent.map((frame) => frame.previous_response_id)).toEqual([undefined, undefined])
    expect(fixture.sockets).toEqual([{ closed: true }, { closed: true }])
    await client.dispose()
  })
})
