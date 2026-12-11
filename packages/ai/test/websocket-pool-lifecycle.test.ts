import { describe, expect, test } from "bun:test"
import { Deferred, Effect, Exit, Fiber, Queue, Scope, Stream } from "effect"
import { Headers } from "effect/http"
import { TestClock } from "effect/testing"
import { AIError, WebSocket } from "../src/effect.js"
import { AI, WebSocket as PromiseWebSocket, type StreamEvent } from "../src/index.js"
import { OpenAI } from "../src/providers/openai.js"
import type { WebSocketChannelExchange } from "../src/route/transport/index.js"
import { WebSocketSource } from "../src/promise-websocket-source.js"
import { WebSocketPool } from "../src/route/transport/websocket-pool.js"
import { it } from "./lib/effect.js"

// Sockets the test answers by hand. `stubborn` sockets keep their receive stream open after close, like a custom
// channel whose iterator ignores it, so a reader the pool forgets to interrupt shows up as a leak.
const sockets = (options: { readonly stubborn?: boolean } = {}) => {
  const stats = { opened: 0, closed: 0, readers: 0, sent: [] as string[] }
  const open: Array<Queue.Queue<string, AIError>> = []
  const connector: WebSocket.Connector = {
    connect: () =>
      Effect.gen(function* () {
        const messages = yield* Queue.unbounded<string, AIError>()
        let closed = false
        open.push(messages)
        stats.opened++
        return {
          send: (frame) => Effect.sync(() => void stats.sent.push(frame)),
          receive: Stream.fromQueue(messages).pipe(
            Stream.onStart(Effect.sync(() => stats.readers++)),
            Stream.ensuring(Effect.sync(() => stats.readers--)),
          ),
          close: Effect.suspend(() => {
            if (closed) return Effect.void
            closed = true
            stats.closed++
            return options.stubborn ? Effect.void : Queue.shutdown(messages).pipe(Effect.asVoid)
          }),
        }
      }),
  }
  const reply = (frame: string, index = open.length - 1) => Effect.sync(() => Queue.offerUnsafe(open[index]!, frame))
  const fail = (code: string, index = open.length - 1) =>
    Effect.sync(() =>
      Queue.failCauseUnsafe(
        open[index]!,
        Exit.fail(
          new AIError({
            reason: new AIError.Network({
              message: code,
              transport: "websocket",
              operation: "read",
              code,
              phase: "close",
            }),
          }),
        ).cause,
      ),
    )
  return { connector, stats, reply, fail }
}

// A frame of `done` completes the exchange; anything else streams.
const exchange = (id: string, rotateAfterMs?: number): WebSocketChannelExchange => ({
  connect: { url: "wss://provider.test/responses", headers: Headers.empty, rotateAfterMs },
  fallback: () => Stream.make(`http:${id}`),
  driver: {
    create: () => Effect.succeed({ message: id, mode: "full" }),
    observe: (_create, frame) =>
      Effect.succeed(frame === "done" ? { type: "completed", frame } : { type: "frame", frame }),
  },
})

const run = (pool: WebSocket.Pool, item: WebSocketChannelExchange, session = "a") =>
  Effect.gen(function* () {
    const execution = yield* WebSocketPool.executor(pool, { session }).execute(item)
    return Array.from(yield* Stream.runCollect(execution.frames))
  }).pipe(Effect.scoped)

const started = (pool: WebSocket.Pool, item: WebSocketChannelExchange, stats: { sent: string[] }, session = "a") =>
  Effect.gen(function* () {
    const fiber = yield* run(pool, item, session).pipe(Effect.exit, Effect.forkChild({ startImmediately: true }))
    while (!stats.sent.includes(item.connect.url === "" ? "" : (yield* item.driver.create(undefined)).message))
      yield* Effect.yieldNow
    return fiber
  })

const leaks = (stats: { opened: number; closed: number; readers: number }) =>
  Effect.gen(function* () {
    for (let i = 0; i < 10 && stats.readers > 0; i++) yield* Effect.yieldNow
    return { open: stats.opened - stats.closed, readers: stats.readers }
  })

describe("WebSocket pool lifecycle", () => {
  it.effect("close(session) mid-stream fails the call, frees the socket and the next call reconnects", () =>
    Effect.gen(function* () {
      const fixture = sockets({ stubborn: true })
      const pool = yield* WebSocket.pool({ connector: fixture.connector })
      const fiber = yield* started(pool, exchange("first"), fixture.stats)
      yield* fixture.reply("partial")
      yield* pool.close("a")
      const exit = yield* Fiber.join(fiber)
      expect(Exit.isFailure(exit) && JSON.stringify(exit.cause)).toContain('"code":"close"')
      expect(yield* leaks(fixture.stats)).toEqual({ open: 0, readers: 0 })
      const next = yield* started(pool, exchange("second"), fixture.stats)
      yield* fixture.reply("done")
      expect(yield* Fiber.join(next)).toEqual(Exit.succeed(["done"]))
      expect(fixture.stats.opened).toBe(2)
    }),
  )

  it.effect("closeAll and the pool's scope end in-flight calls on every session", () =>
    Effect.gen(function* () {
      const fixture = sockets({ stubborn: true })
      const scope = yield* Scope.make()
      const pool = yield* WebSocket.pool({ connector: fixture.connector }).pipe(Scope.provide(scope))
      const a = yield* started(pool, exchange("a"), fixture.stats, "a")
      const b = yield* started(pool, exchange("b"), fixture.stats, "b")
      yield* pool.closeAll
      expect([Exit.isFailure(yield* Fiber.join(a)), Exit.isFailure(yield* Fiber.join(b))]).toEqual([true, true])
      expect(yield* leaks(fixture.stats)).toEqual({ open: 0, readers: 0 })

      const c = yield* started(pool, exchange("c"), fixture.stats, "c")
      yield* Scope.close(scope, Exit.void)
      expect(Exit.isFailure(yield* Fiber.join(c))).toBe(true)
      expect(yield* leaks(fixture.stats)).toEqual({ open: 0, readers: 0 })
    }),
  )

  it.effect("an interrupted call poisons and closes its socket, wherever it stops", () =>
    Effect.gen(function* () {
      const fixture = sockets({ stubborn: true })
      const sent = yield* Deferred.make<void>()
      const pool = yield* WebSocket.pool({
        connector: fixture.connector,
        // Holds the call between a successful send and the first frame read.
        onEvent: (event) =>
          event.type === "send" && fixture.stats.sent.length === 1 ? Deferred.await(sent) : Effect.void,
      })
      const held = yield* run(pool, exchange("held")).pipe(Effect.forkChild({ startImmediately: true }))
      while (fixture.stats.sent.length === 0) yield* Effect.yieldNow
      yield* Fiber.interrupt(held)
      expect(yield* leaks(fixture.stats)).toEqual({ open: 0, readers: 0 })

      const streaming = yield* started(pool, exchange("streaming"), fixture.stats)
      yield* fixture.reply("partial")
      yield* Fiber.interrupt(streaming)
      expect(yield* leaks(fixture.stats)).toEqual({ open: 0, readers: 0 })

      // A completed call leaves its socket open for the next one.
      const done = yield* started(pool, exchange("done"), fixture.stats)
      yield* fixture.reply("done")
      yield* Fiber.join(done)
      expect(yield* leaks(fixture.stats)).toEqual({ open: 1, readers: 1 })
      expect(fixture.stats.opened).toBe(3)
    }),
  )

  it.effect("rotates an aged socket only between calls, never under a running stream", () =>
    Effect.gen(function* () {
      const fixture = sockets()
      const pool = yield* WebSocket.pool({ connector: fixture.connector })
      const first = yield* started(pool, exchange("first", 1_000), fixture.stats)
      yield* TestClock.adjust(2_000)
      yield* fixture.reply("late")
      yield* fixture.reply("done")
      expect(yield* Fiber.join(first)).toEqual(Exit.succeed(["late", "done"]))
      expect(fixture.stats.opened).toBe(1)
      const second = yield* started(pool, exchange("second", 1_000), fixture.stats)
      yield* fixture.reply("done")
      yield* Fiber.join(second)
      expect(fixture.stats).toMatchObject({ opened: 2, closed: 1, readers: 1 })
    }),
  )

  it.effect("serializes concurrent calls on one session without interleaving frames", () =>
    Effect.gen(function* () {
      const fixture = sockets()
      const pool = yield* WebSocket.pool({ connector: fixture.connector })
      const first = yield* started(pool, exchange("first"), fixture.stats)
      const second = yield* run(pool, exchange("second")).pipe(
        Effect.exit,
        Effect.forkChild({ startImmediately: true }),
      )
      yield* fixture.reply("one")
      for (let i = 0; i < 10; i++) yield* Effect.yieldNow
      expect(fixture.stats.sent).toEqual(["first"])
      yield* fixture.reply("done")
      expect(yield* Fiber.join(first)).toEqual(Exit.succeed(["one", "done"]))
      while (fixture.stats.sent.length < 2) yield* Effect.yieldNow
      yield* fixture.reply("two")
      yield* fixture.reply("done")
      expect(yield* Fiber.join(second)).toEqual(Exit.succeed(["two", "done"]))
      expect(fixture.stats.opened).toBe(1)
    }),
  )

  it.effect("server close codes: 1009 moves a sticky session to HTTP, others drop the socket", () =>
    Effect.gen(function* () {
      const fixture = sockets()
      const pool = yield* WebSocket.pool({ connector: fixture.connector })
      const dropped = yield* started(pool, exchange("dropped"), fixture.stats)
      yield* fixture.reply("partial")
      yield* fixture.fail("1011")
      expect(Exit.isFailure(yield* Fiber.join(dropped))).toBe(true)
      const large = yield* started(pool, exchange("large"), fixture.stats)
      yield* fixture.fail("1009")
      expect(yield* Fiber.join(large)).toEqual(Exit.succeed(["http:large"]))
      expect(yield* run(pool, exchange("after"))).toEqual(["http:after"])
      // A socket would get the same oversized request, so the session stays on HTTP past the cooldown.
      yield* TestClock.adjust("1 hour")
      expect(yield* run(pool, exchange("later"))).toEqual(["http:later"])
      expect(yield* leaks(fixture.stats)).toEqual({ open: 0, readers: 0 })
      // Closing the session forgets its HTTP fallback.
      yield* pool.close("a")
      const back = yield* started(pool, exchange("back"), fixture.stats)
      yield* fixture.reply("done")
      expect(yield* Fiber.join(back)).toEqual(Exit.succeed(["done"]))
      expect(fixture.stats.opened).toBe(3)
    }),
  )

  it.effect("a send that never left reports a fallback and no cancellation", () =>
    Effect.gen(function* () {
      const events: string[] = []
      const pool = yield* WebSocket.pool({
        fallback: "request",
        onEvent: (event) => Effect.sync(() => events.push(event.type)),
        connector: {
          connect: () =>
            Effect.succeed({
              send: () =>
                Effect.fail(
                  new AIError({
                    reason: new AIError.Network({
                      message: "not open",
                      transport: "websocket",
                      operation: "write",
                      phase: "send",
                      delivery: "not-sent",
                    }),
                  }),
                ),
              receive: Stream.never,
              close: Effect.void,
            }),
        },
      })
      expect(yield* run(pool, exchange("first"))).toEqual(["http:first"])
      expect(events).toEqual(["connect", "close", "fallback"])
    }),
  )

  it.effect("falls back when the network refuses the connection", () =>
    Effect.gen(function* () {
      const pool = yield* WebSocket.pool({
        connector: {
          connect: () =>
            Effect.fail(
              new AIError({
                reason: new AIError.Network({
                  message: "refused",
                  transport: "websocket",
                  operation: "request",
                  code: "ECONNREFUSED",
                  phase: "connect",
                  delivery: "not-sent",
                }),
              }),
            ),
        },
      })
      expect(yield* run(pool, exchange("first"))).toEqual(["http:first"])
    }),
  )

  it.effect("closeIdleAfter closes a socket left unused between calls, and the next call reconnects", () =>
    Effect.gen(function* () {
      const fixture = sockets()
      const events: string[] = []
      const pool = yield* WebSocket.pool({
        connector: fixture.connector,
        closeIdleAfter: "1 minute",
        onEvent: (event) => Effect.sync(() => void events.push(event.type)),
      })
      const first = yield* started(pool, exchange("first"), fixture.stats)
      // A running call is never idle.
      yield* TestClock.adjust("2 minutes")
      yield* fixture.reply("done")
      expect(yield* Fiber.join(first)).toEqual(Exit.succeed(["done"]))

      // Each call restarts the wait.
      yield* TestClock.adjust("59 seconds")
      const second = yield* started(pool, exchange("second"), fixture.stats)
      yield* fixture.reply("done")
      yield* Fiber.join(second)
      yield* TestClock.adjust("59 seconds")
      expect(yield* leaks(fixture.stats)).toEqual({ open: 1, readers: 1 })

      yield* TestClock.adjust("1 second")
      expect(yield* leaks(fixture.stats)).toEqual({ open: 0, readers: 0 })

      const third = yield* started(pool, exchange("third"), fixture.stats)
      yield* fixture.reply("done")
      expect(yield* Fiber.join(third)).toEqual(Exit.succeed(["done"]))
      expect(fixture.stats.opened).toBe(2)
      expect(events).toEqual([
        ...["connect", "send", "terminal"],
        ...["reuse", "send", "terminal"],
        "close",
        ...["connect", "send", "terminal"],
      ])
    }),
  )

  it.effect("a call that waits on an idle close keeps the session, so close(session) still reaches its socket", () =>
    Effect.gen(function* () {
      const fixture = sockets()
      const gate = yield* Deferred.make<void>()
      const events: string[] = []
      const pool = yield* WebSocket.pool({
        connector: {
          connect: (session, handshake) =>
            fixture.connector
              .connect(session, handshake)
              .pipe(
                Effect.map((channel) => ({
                  ...channel,
                  close: Deferred.await(gate).pipe(Effect.andThen(channel.close)),
                })),
              ),
        },
        closeIdleAfter: "1 minute",
        onEvent: (event) => Effect.sync(() => void events.push(event.type)),
      })
      const first = yield* started(pool, exchange("first"), fixture.stats)
      yield* fixture.reply("done")
      yield* Fiber.join(first)

      // The idle close holds the session's lock until its socket finishes closing.
      yield* TestClock.adjust("1 minute")
      while (!events.includes("close")) yield* Effect.yieldNow
      const second = yield* run(pool, exchange("second")).pipe(
        Effect.exit,
        Effect.forkChild({ startImmediately: true }),
      )
      yield* Deferred.succeed(gate, undefined)
      while (!fixture.stats.sent.includes("second")) yield* Effect.yieldNow

      yield* pool.close("a")
      expect(yield* leaks(fixture.stats)).toEqual({ open: 0, readers: 0 })
      const exit = yield* Fiber.join(second)
      expect(Exit.isFailure(exit) && JSON.stringify(exit.cause)).toContain('"code":"close"')
    }),
  )
})

// A local server that starts a response to every frame, then never finishes it.
const hangingServer = () => {
  const state = { opens: 0, closes: 0 }
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    fetch: (request, server) => (server.upgrade(request) ? undefined : new Response("upgrade", { status: 426 })),
    websocket: {
      open: () => void state.opens++,
      close: () => void state.closes++,
      message: (socket) => {
        socket.send(JSON.stringify({ type: "response.created", response: { id: "resp_1" } }))
        socket.send(
          JSON.stringify({
            type: "response.output_item.added",
            output_index: 0,
            item: { type: "message", id: "msg_1" },
          }),
        )
        socket.send(
          JSON.stringify({ type: "response.output_text.delta", item_id: "msg_1", output_index: 0, delta: "Hi" }),
        )
      },
    },
  })
  return {
    server,
    state,
    model: OpenAI.openai({ apiKey: "test", baseURL: server.url.toString() }).model("gpt-5.3-codex"),
  }
}

const until = async (predicate: () => boolean) => {
  for (let i = 0; i < 2000 && !predicate(); i++) await Bun.sleep(1)
  expect(predicate()).toBe(true)
}

describe("Promise WebSocket lifecycle", () => {
  test("dispose ends an in-flight stream on the client's own pool and closes its socket", async () => {
    const fixture = hangingServer()
    const client = AI.make({ fetch: () => Promise.reject(new Error("unexpected HTTP")), webSocket: true })
    const events: StreamEvent[] = []
    const reading = (async () => {
      for await (const event of client.stream(
        { model: fixture.model, prompt: "hi" },
        { webSocket: { session: "chat" } },
      ))
        events.push(event)
    })()
    await until(() => events.some((event) => event.type === "text-delta"))
    await client.dispose()
    await expect(reading).rejects.toBeDefined()
    await until(() => fixture.state.closes === 1)
    expect(fixture.state.opens).toBe(1)
    await fixture.server.stop(true)
  })

  test("an aborted call closes its socket on a shared pool, which stays usable", async () => {
    const fixture = hangingServer()
    const pool = PromiseWebSocket.pool()
    const client = AI.make({ fetch: () => Promise.reject(new Error("unexpected HTTP")), webSocket: pool })
    const abort = new AbortController()
    const events: StreamEvent[] = []
    const reading = (async () => {
      for await (const event of client.stream(
        { model: fixture.model, prompt: "hi" },
        { webSocket: { session: "chat" }, signal: abort.signal },
      ))
        events.push(event)
    })()
    await until(() => events.some((event) => event.type === "text-delta"))
    abort.abort()
    await expect(reading).rejects.toBeDefined()
    await until(() => fixture.state.closes === 1)
    await pool.closeAll()
    await client.dispose()
    expect(fixture.state.opens).toBe(1)
    await fixture.server.stop(true)
  })

  test("aborting a call whose custom channel never settles still releases it", async () => {
    let closed = 0
    const connector: PromiseWebSocket.Connector = {
      connect: () => {
        const frames: string[] = []
        let wake = () => {}
        return {
          send: () => {
            frames.push(
              JSON.stringify({ type: "response.created", response: { id: "resp_1" } }),
              JSON.stringify({
                type: "response.output_item.added",
                output_index: 0,
                item: { type: "message", id: "m" },
              }),
              JSON.stringify({ type: "response.output_text.delta", item_id: "m", output_index: 0, delta: "Hi" }),
            )
            wake()
          },
          receive: {
            async *[Symbol.asyncIterator]() {
              while (true) {
                const frame = frames.shift()
                if (frame !== undefined) yield frame
                else await new Promise<void>((resolve) => (wake = resolve))
              }
            },
          },
          close: () => void closed++,
        }
      },
    }
    const pool = PromiseWebSocket.pool({ connector })
    const client = AI.make({ fetch: () => Promise.reject(new Error("unexpected HTTP")), webSocket: pool })
    const abort = new AbortController()
    const events: StreamEvent[] = []
    const model = OpenAI.openai({ apiKey: "test" }).model("gpt-5.3-codex")
    const reading = (async () => {
      for await (const event of client.stream(
        { model, prompt: "hi" },
        { webSocket: { session: "chat" }, signal: abort.signal },
      ))
        events.push(event)
    })()
    await until(() => events.some((event) => event.type === "text-delta"))
    abort.abort()
    await expect(reading).rejects.toBeDefined()
    expect(closed).toBe(1)
    await pool.closeAll()
    await client.dispose()
  })
})

describe("Promise WebSocket pool", () => {
  test("closing a session whose channel's close rejects resolves", async () => {
    const pool = PromiseWebSocket.pool({
      connector: {
        connect: () => {
          const frames: string[] = []
          let wake = () => {}
          return {
            send: () => {
              frames.push("done")
              wake()
            },
            receive: {
              async *[Symbol.asyncIterator]() {
                while (true) {
                  const frame = frames.shift()
                  if (frame !== undefined) yield frame
                  else await new Promise<void>((resolve) => (wake = resolve))
                }
              },
            },
            close: () => Promise.reject(new Error("close failed")),
          }
        },
      },
    })
    expect(await Effect.runPromise(run(pool[WebSocketSource.poolKey], exchange("one")))).toEqual(["done"])
    await expect(pool.close("a")).resolves.toBeUndefined()
  })
})
