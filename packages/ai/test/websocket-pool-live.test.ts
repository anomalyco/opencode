import { describe, expect, test } from "bun:test"
import { Effect, Fiber, Stream } from "effect"
import { Headers } from "effect/http"
import { WebSocket, type AIError } from "../src/effect.js"
import type { ChannelObservation, WebSocketChannelExchange } from "../src/route/transport/index.js"
import { WebSocketPool } from "../src/route/transport/websocket-pool.js"
import { makeWebSocketServer, type WebSocketServerFixture, type WebSocketServerOptions } from "./lib/websocket-server"

// The pool over a real local WebSocket server and the default connector.
const sessionID = "ses_live_websocket"

const exchange = (server: WebSocketServerFixture, id: string): WebSocketChannelExchange => ({
  connect: {
    url: server.url,
    headers: Headers.fromInput({ authorization: "Bearer local-secret", "x-handshake": "visible" }),
  },
  fallback: () => Stream.die("Unexpected HTTP fallback"),
  driver: {
    create: () => Effect.succeed({ message: id, mode: "full" }),
    observe: (_create, frame): Effect.Effect<ChannelObservation, AIError> =>
      Effect.succeed({ type: "completed", frame }),
  },
})

const withServer = <A>(
  options: WebSocketServerOptions,
  effect: (server: WebSocketServerFixture, pool: WebSocket.Pool) => Effect.Effect<A, unknown>,
) =>
  Effect.runPromise(
    Effect.gen(function* () {
      const server = yield* makeWebSocketServer(options)
      return yield* effect(server, yield* WebSocket.pool())
    }).pipe(Effect.scoped),
  )

const collect = (pool: WebSocket.Pool, item: WebSocketChannelExchange) =>
  Effect.gen(function* () {
    const execution = yield* WebSocketPool.executor(pool, { session: sessionID }).execute(item)
    return Array.from(yield* Stream.runCollect(execution.frames.pipe(Stream.onEnd(execution.complete))))
  }).pipe(Effect.scoped)

const waitFor = (predicate: () => boolean, remaining = 100): Effect.Effect<void> => {
  if (predicate()) return Effect.void
  if (remaining === 0) return Effect.die("Timed out waiting for local WebSocket server")
  return Effect.sleep("5 millis").pipe(Effect.andThen(Effect.suspend(() => waitFor(predicate, remaining - 1))))
}

describe("WebSocket pool over a local server", () => {
  // The browser-compatible client surface cannot originate ping frames, so the server sends one and verifies pong.
  test("reuses one real connection with handshake headers and ping/pong", async () => {
    await withServer(
      {
        open: (socket) => socket.ping("health"),
        message: (socket, message) => socket.send(`completed:${message.toString()}`),
      },
      (server, transport) =>
        Effect.gen(function* () {
          expect(yield* collect(transport, exchange(server, "first"))).toEqual(["completed:first"])
          expect(yield* collect(transport, exchange(server, "second"))).toEqual(["completed:second"])
          yield* waitFor(() => server.state.pongs === 1)

          expect(server.state.opens).toBe(1)
          expect(server.state.messages).toEqual(["first", "second"])
          expect(server.state.headers[0]).toMatchObject({
            authorization: "Bearer local-secret",
            "x-handshake": "visible",
          })
        }),
    )
  })

  test("closes a real active connection on cancellation", async () => {
    await withServer({ message: () => {} }, (server, transport) =>
      Effect.gen(function* () {
        const running = yield* collect(transport, exchange(server, "blocked")).pipe(
          Effect.forkChild({ startImmediately: true }),
        )
        yield* waitFor(() => server.state.messages.length === 1)

        yield* Fiber.interrupt(running)
        yield* waitFor(() => server.state.closes === 1)

        expect(server.state.messages).toEqual(["blocked"])
      }),
    )
  })

  test("poisons a real connection after an unsupported binary frame", async () => {
    await withServer({ message: (socket) => socket.sendBinary(new Uint8Array([1, 2, 3])) }, (server, transport) =>
      Effect.gen(function* () {
        const result = yield* Effect.result(collect(transport, exchange(server, "binary")))
        yield* waitFor(() => server.state.closes === 1)

        expect(result).toMatchObject({
          _tag: "Failure",
          failure: { reason: { _tag: "Network", code: "message", delivery: "accepted" } },
        })
      }),
    )
  })

  // 16 MiB of one byte compresses to kilobytes: sent raw, the frame waited on the socket's backpressure for up to tens of
  // seconds before the client had all of it. Compressed, it arrives in one read and the client inflates it past the limit.
  test("closes a real connection after an oversized frame", async () => {
    const closed = Promise.withResolvers<void>()
    await withServer(
      {
        compress: true,
        message: (socket) => socket.send("x".repeat(16 * 1024 * 1024 + 1), true),
        close: () => closed.resolve(),
      },
      (server, transport) =>
        Effect.gen(function* () {
          const result = yield* Effect.result(collect(transport, exchange(server, "oversized")))
          yield* Effect.promise(() => closed.promise)

          expect(server.state.closes).toBe(1)
          expect(result).toMatchObject({
            _tag: "Failure",
            failure: { reason: { _tag: "Network", code: "message-too-large", delivery: "ambiguous" } },
          })
        }),
    )
  })

  // Effect's browser-compatible constructor does not expose upgrade response bodies or headers.
  // The real 426 fixture therefore pins the observable contract: a not-sent connect failure and one HTTP fallback.
  test("falls back once after a real rejected upgrade", async () => {
    let fallbacks = 0
    await withServer({ upgrade: () => false }, (server, transport) =>
      Effect.gen(function* () {
        const item = exchange(server, "fallback")
        const result = yield* collect(transport, {
          ...item,
          fallback: () => {
            fallbacks++
            return Stream.make("http")
          },
        })

        expect(result).toEqual(["http"])
        expect(fallbacks).toBe(1)
        expect(server.state.opens).toBe(0)
      }),
    )
  })

  // Bun reports the status only in the error message; the pool reads it to keep a refused session on HTTP.
  test("reports the status of a real rejected upgrade", async () => {
    await withServer({ upgrade: () => false }, (server) =>
      Effect.gen(function* () {
        const failure = yield* collect(yield* WebSocket.pool({ fallback: "never" }), exchange(server, "refused")).pipe(
          Effect.flip,
        )
        expect(failure.reason.http?.status).toBe(426)
      }),
    )
  })
})
