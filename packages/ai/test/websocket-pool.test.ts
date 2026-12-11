import { describe, expect, test } from "bun:test"
import { Duration, Effect, Fiber, Queue, Stream } from "effect"
import { Headers } from "effect/http"
import { TestClock } from "effect/testing"
import { ai, AIError, Message, WebSocket } from "../src/effect.js"
import { AI, WebSocket as PromiseWebSocket } from "../src/index.js"
import { OpenAI } from "../src/providers/openai.js"
import { HttpContext } from "../src/schema/index.js"
import type { ChannelObservation, WebSocketChannelExchange } from "../src/route/transport/index.js"
import { WebSocketPool } from "../src/route/transport/websocket-pool.js"
import { it } from "./lib/effect.js"

const model = OpenAI.openai({ apiKey: "test" }).model("gpt-5.3-codex")

// Answers each frame with `completed:<frame>` and records what each socket sent.
const sockets = () => {
  const opened: Array<{ session: string; sent: string[]; closed: number }> = []
  const connector: WebSocket.Connector = {
    connect: (session) =>
      Effect.gen(function* () {
        const messages = yield* Queue.unbounded<string, AIError>()
        const socket = { session, sent: [] as string[], closed: 0 }
        opened.push(socket)
        return {
          send: (frame) =>
            Effect.sync(() => (socket.sent.push(frame), Queue.offerUnsafe(messages, `completed:${frame}`))),
          receive: Stream.fromQueue(messages),
          close: Effect.sync(() => socket.closed++).pipe(Effect.andThen(Queue.shutdown(messages))),
        }
      }),
  }
  return { connector, opened }
}

const exchange = (
  id: string,
  input: { readonly checkpoints?: unknown[]; readonly observe?: () => ChannelObservation } = {},
): WebSocketChannelExchange => ({
  connect: { url: "wss://provider.test/responses", headers: Headers.empty, rotateAfterMs: 1_000 },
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

const run = (
  source: WebSocketPool.Source,
  session: string,
  item: WebSocketChannelExchange,
  idleTimeout?: Duration.Input | false,
) =>
  Effect.gen(function* () {
    const execution = yield* WebSocketPool.executor(source, { session, idleTimeout }).execute(item)
    return Array.from(yield* Stream.runCollect(execution.frames.pipe(Stream.onEnd(execution.complete))))
  }).pipe(Effect.scoped)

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

// Refuses to connect with `status` until `reachable` is set, then opens `sockets()`.
const unreachable = (status: number, headers: Record<string, string> = {}) => {
  const state = {
    sockets: sockets(),
    attempts: 0,
    reachable: false,
    connector: {
      connect: (session, handshake) =>
        Effect.suspend(() => {
          state.attempts++
          if (state.reachable) return state.sockets.connector.connect(session, handshake)
          return Effect.fail(
            new AIError({
              reason: new AIError.Network({
                message: `Expected 101 status code: ${status}`,
                transport: "websocket",
                operation: "request",
                phase: "connect",
                delivery: "not-sent",
                http: new HttpContext({ url: handshake.url, status, headers }),
              }),
            }),
          )
        }),
    } satisfies WebSocket.Connector,
  }
  return state
}

describe("WebSocket pool", () => {
  it.effect("reuses one socket per session", () =>
    Effect.gen(function* () {
      const fixture = sockets()
      const events: string[] = []
      const pool = yield* WebSocket.pool({
        connector: fixture.connector,
        onEvent: (event) => Effect.sync(() => events.push(`${event.session}:${event.type}`)),
      })
      yield* run(pool, "a", exchange("first"))
      yield* run(pool, "a", exchange("second"))
      yield* run(pool, "b", exchange("third"))
      expect(fixture.opened.map((socket) => [socket.session, socket.sent])).toEqual([
        ["a", ["first", "second"]],
        ["b", ["third"]],
      ])
      expect(events.filter((event) => event.startsWith("a:"))).toEqual(
        ["connect", "send", "terminal", "reuse", "send", "terminal"].map((type) => `a:${type}`),
      )
    }),
  )

  it.effect("rotates an aged socket and sends the next call in full", () =>
    Effect.gen(function* () {
      const fixture = sockets()
      const checkpoints: unknown[] = []
      const pool = yield* WebSocket.pool({ connector: fixture.connector })
      yield* run(pool, "a", exchange("first", { checkpoints }))
      yield* TestClock.adjust(999)
      yield* run(pool, "a", exchange("second", { checkpoints }))
      yield* TestClock.adjust(1)
      yield* run(pool, "a", exchange("third", { checkpoints }))
      expect(fixture.opened.map((socket) => [socket.sent, socket.closed])).toEqual([
        [["first", "second"], 1],
        [["third"], 0],
      ])
      expect(checkpoints).toEqual([undefined, { protocol: "test", value: "first" }, undefined])
    }),
  )

  it.effect("retries a rejected continuation in full on a new socket", () =>
    Effect.gen(function* () {
      for (const recovery of ["retry-full", "rotate-and-retry-full"] as const) {
        const fixture = sockets()
        const checkpoints: unknown[] = []
        const pool = yield* WebSocket.pool({ connector: fixture.connector })
        const error = new AIError({
          reason: new AIError.Network({
            message: "rejected",
            transport: "websocket",
            operation: "read",
            phase: "receive",
            delivery: "rejected",
            recovery,
          }),
        })
        yield* run(pool, "a", exchange("first", { checkpoints }))
        yield* run(
          pool,
          "a",
          exchange("rejected", { checkpoints, observe: () => ({ type: "rejected", recovery, error }) }),
        ).pipe(Effect.flip)
        yield* run(pool, "a", exchange("retry", { checkpoints }))
        expect(checkpoints).toEqual([undefined, { protocol: "test", value: "first" }, undefined])
        expect(fixture.opened.map((socket) => socket.sent)).toEqual([["first", "rejected"], ["retry"]])
      }
    }),
  )

  it.effect("falls back to HTTP when a socket cannot open", () =>
    Effect.gen(function* () {
      const calls = (fallback: WebSocket.Fallback) =>
        Effect.gen(function* () {
          let attempts = 0
          const pool = yield* WebSocket.pool({
            fallback,
            connector: { connect: (...args) => Effect.suspend(() => (attempts++, refused.connect(...args))) },
          })
          const results = [
            yield* run(pool, "a", exchange("first")).pipe(Effect.result),
            yield* run(pool, "a", exchange("second")).pipe(Effect.result),
          ]
          return { attempts, results: results.map((result) => (result._tag === "Success" ? result.success : "error")) }
        }).pipe(Effect.scoped)
      expect(yield* calls("sticky")).toEqual({ attempts: 1, results: [["fallback:first"], ["fallback:second"]] })
      expect(yield* calls("request")).toEqual({ attempts: 2, results: [["fallback:first"], ["fallback:second"]] })
      expect(yield* calls("never")).toEqual({ attempts: 2, results: ["error", "error"] })
    }),
  )

  it.effect("retries the socket after the fallback cooldown, or the server's Retry-After when longer", () =>
    Effect.gen(function* () {
      const cooldown = (headers: Record<string, string>, wait: Duration.Input) =>
        Effect.gen(function* () {
          const flaky = unreachable(503, headers)
          const pool = yield* WebSocket.pool({ connector: flaky.connector })
          expect(yield* run(pool, "a", exchange("first"))).toEqual(["fallback:first"])
          flaky.reachable = true
          yield* TestClock.adjust(Duration.subtract(Duration.fromInputUnsafe(wait), Duration.millis(1)))
          expect(yield* run(pool, "a", exchange("second"))).toEqual(["fallback:second"])
          yield* TestClock.adjust(1)
          expect(yield* run(pool, "a", exchange("third"))).toEqual(["completed:third"])
          // The new socket gets the full request, the same one HTTP would send.
          expect({ attempts: flaky.attempts, sent: flaky.sockets.opened.map((socket) => socket.sent) }).toEqual({
            attempts: 2,
            sent: [["third"]],
          })
        }).pipe(Effect.scoped)
      yield* cooldown({}, "5 minutes")
      yield* cooldown({ "retry-after": "60" }, "5 minutes")
      yield* cooldown({ "retry-after": "600" }, "10 minutes")
    }),
  )

  it.effect("keeps a session on HTTP for good after a refused upgrade", () =>
    Effect.gen(function* () {
      const refusing = unreachable(426)
      const pool = yield* WebSocket.pool({ connector: refusing.connector })
      expect(yield* run(pool, "a", exchange("first"))).toEqual(["fallback:first"])
      refusing.reachable = true
      yield* TestClock.adjust("1 hour")
      expect(yield* run(pool, "a", exchange("second"))).toEqual(["fallback:second"])
      expect(refusing.attempts).toBe(1)
    }),
  )

  it.effect("times out a call after its idle timeout", () =>
    Effect.gen(function* () {
      const pool = yield* WebSocket.pool({
        connector: {
          connect: () => Effect.succeed({ send: () => Effect.void, receive: Stream.never, close: Effect.void }),
        },
      })
      const request = ai.request({ model, prompt: "hi", http: { timeout: { chunk: 100 } } })
      const fiber = yield* run(pool, "a", { ...exchange("first"), request }).pipe(
        Effect.flip,
        Effect.forkChild({ startImmediately: true }),
      )
      yield* TestClock.adjust(100)
      const error = yield* Fiber.join(fiber)
      expect(error.reason._tag === "Network" && error.reason.code).toBe("idle-timeout")
      // A call's own idleTimeout wins over the request's.
      const override = yield* run(pool, "b", { ...exchange("second"), request }, 50).pipe(
        Effect.flip,
        Effect.forkChild({ startImmediately: true }),
      )
      yield* TestClock.adjust(50)
      expect((yield* Fiber.join(override)).reason._tag).toBe("Network")
    }),
  )

  it.effect("takes Durations for its connect timeout, rotation age and idle timeout", () =>
    Effect.gen(function* () {
      const fixture = sockets()
      const events: string[] = []
      const pool = yield* WebSocket.pool({
        connector: fixture.connector,
        rotateAfter: Duration.seconds(10),
        onEvent: (event) => Effect.sync(() => events.push(event.type)),
      })
      yield* run(pool, "a", exchange("first"))
      // The pool's 10 seconds win over the exchange's 1 second.
      yield* TestClock.adjust("5 seconds")
      yield* run(pool, "a", exchange("second"))
      yield* TestClock.adjust("5 seconds")
      yield* run(pool, "a", exchange("third"))
      expect(events.filter((type) => type === "rotation")).toHaveLength(1)

      const hanging = yield* WebSocket.pool({
        connector: { connect: () => Effect.never },
        connectTimeout: "2 seconds",
        fallback: "never",
      })
      const connect = yield* run(hanging, "b", exchange("hung")).pipe(
        Effect.flip,
        Effect.forkChild({ startImmediately: true }),
      )
      yield* TestClock.adjust("2 seconds")
      expect((yield* Fiber.join(connect)).reason).toMatchObject({ _tag: "Network", code: "connect-timeout" })

      const silent = yield* WebSocket.pool({
        connector: {
          connect: () => Effect.succeed({ send: () => Effect.void, receive: Stream.never, close: Effect.void }),
        },
      })
      const idle = yield* run(silent, "c", exchange("idle"), Duration.seconds(3)).pipe(
        Effect.flip,
        Effect.forkChild({ startImmediately: true }),
      )
      yield* TestClock.adjust("2999 millis")
      expect(idle.pollUnsafe()).toBeUndefined()
      yield* TestClock.adjust("1 millis")
      expect((yield* Fiber.join(idle)).reason).toMatchObject({ _tag: "Network", code: "idle-timeout" })
    }),
  )

  it.effect("closes one session, all of them, and everything when its scope closes", () =>
    Effect.gen(function* () {
      const fixture = sockets()
      yield* Effect.gen(function* () {
        const pool = yield* WebSocket.pool({ connector: fixture.connector })
        yield* run(pool, "a", exchange("a"))
        yield* run(pool, "b", exchange("b"))
        yield* pool.close("a")
        expect(fixture.opened.map((socket) => socket.closed)).toEqual([1, 0])
        yield* pool.closeAll
        expect(fixture.opened.map((socket) => socket.closed)).toEqual([1, 1])
        yield* run(pool, "a", exchange("again"))
      }).pipe(Effect.scoped)
      expect(fixture.opened.map((socket) => socket.closed)).toEqual([1, 1, 1])
    }),
  )

  it.effect("direct connector rejects binary frames", () =>
    Effect.gen(function* () {
      const connector: WebSocket.Connector = {
        connect: () =>
          Effect.succeed({
            send: () => Effect.void,
            receive: Stream.make(new TextEncoder().encode("completed:first")),
            close: Effect.void,
          }),
      }
      const error = yield* run(connector, "a", exchange("first")).pipe(Effect.flip)
      expect(error.reason).toMatchObject({
        _tag: "Network",
        code: "message",
        phase: "receive",
        delivery: "accepted",
      })
    }),
  )

  it.effect("direct connector enforces idleTimeout and request chunk timeout", () =>
    Effect.gen(function* () {
      const silent: WebSocket.Connector = {
        connect: () => Effect.succeed({ send: () => Effect.void, receive: Stream.never, close: Effect.void }),
      }
      const request = ai.request({ model, prompt: "hi", http: { timeout: { chunk: 100 } } })
      const fromRequest = yield* run(silent, "a", { ...exchange("first"), request }).pipe(
        Effect.flip,
        Effect.forkChild({ startImmediately: true }),
      )
      yield* TestClock.adjust(100)
      expect((yield* Fiber.join(fromRequest)).reason).toMatchObject({
        _tag: "Network",
        code: "idle-timeout",
        phase: "receive",
        delivery: "ambiguous",
      })

      // A call's own idleTimeout wins over the request's.
      const override = yield* run(silent, "b", { ...exchange("second"), request }, 50).pipe(
        Effect.flip,
        Effect.forkChild({ startImmediately: true }),
      )
      yield* TestClock.adjust(49)
      expect(override.pollUnsafe()).toBeUndefined()
      yield* TestClock.adjust(1)
      expect((yield* Fiber.join(override)).reason).toMatchObject({
        _tag: "Network",
        code: "idle-timeout",
        phase: "receive",
        delivery: "ambiguous",
      })

      // Stalling after an observed frame reports delivery: "accepted".
      const partial = yield* Queue.unbounded<string, AIError>()
      const stalled: WebSocket.Connector = {
        connect: () =>
          Effect.succeed({
            send: () => Effect.void,
            receive: Stream.fromQueue(partial),
            close: Queue.shutdown(partial),
          }),
      }
      const afterFrame = yield* run(
        stalled,
        "c",
        { ...exchange("partial", { observe: () => ({ type: "frame", frame: "part" }) }), request },
        50,
      ).pipe(Effect.flip, Effect.forkChild({ startImmediately: true }))
      yield* Queue.offer(partial, "part")
      yield* Effect.yieldNow
      yield* TestClock.adjust(50)
      expect((yield* Fiber.join(afterFrame)).reason).toMatchObject({
        _tag: "Network",
        code: "idle-timeout",
        phase: "receive",
        delivery: "accepted",
      })

      // idleTimeout: false disables the idle timeout.
      const messages = yield* Queue.unbounded<string, AIError>()
      const manual: WebSocket.Connector = {
        connect: () =>
          Effect.succeed({
            send: () => Effect.void,
            receive: Stream.fromQueue(messages),
            close: Queue.shutdown(messages),
          }),
      }
      const disabled = yield* run(manual, "d", { ...exchange("third"), request }, false).pipe(
        Effect.forkChild({ startImmediately: true }),
      )
      yield* TestClock.adjust("1 hour")
      expect(disabled.pollUnsafe()).toBeUndefined()
      yield* Queue.offer(messages, "completed:third")
      expect(yield* Fiber.join(disabled)).toEqual(["completed:third"])
    }),
  )
})

describe("WebSocket calls", () => {
  test("continue a session with previous_response_id and only the new input", async () => {
    const sent: Array<Record<string, unknown>> = []
    const connector: PromiseWebSocket.Connector = {
      connect: () => {
        const frames: string[] = []
        let wake = () => {}
        return {
          send: (frame) => {
            sent.push(JSON.parse(frame))
            const id = `resp_${sent.length}`
            const item = { type: "message", id: `msg_${sent.length}`, role: "assistant", status: "completed" }
            const content = [{ type: "output_text", text: `answer ${sent.length}`, annotations: [] }]
            frames.push(
              JSON.stringify({ type: "response.created", response: { id } }),
              JSON.stringify({ type: "response.output_item.done", output_index: 0, item: { ...item, content } }),
              JSON.stringify({ type: "response.completed", response: { id, status: "completed" } }),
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
          close: () => {},
        }
      },
    }
    const served: unknown[] = []
    const pool = PromiseWebSocket.pool({
      connector,
      onSend: ({ session, request, frame }) => (served.push([session, request?.model.id]), frame),
    })
    const client = AI.make({ fetch: () => Promise.reject(new Error("unexpected HTTP")), webSocket: pool })
    const first = await client.generate({ model, prompt: "hello" }, { webSocket: { session: "chat" } })
    const messages = [Message.user("hello"), first.message, Message.user("more")]
    expect(Message.text((await client.generate({ model, messages }, { webSocket: { session: "chat" } })).message)).toBe(
      "answer 2",
    )
    expect(sent.map((frame) => [frame.type, frame.previous_response_id])).toEqual([
      ["response.create", undefined],
      ["response.create", "resp_1"],
    ])
    expect(sent[1]?.input).toEqual([{ type: "message", role: "user", content: [{ type: "input_text", text: "more" }] }])
    expect(served).toEqual([
      ["chat", "gpt-5.3-codex"],
      ["chat", "gpt-5.3-codex"],
    ])
    await pool.closeAll()
    await client.dispose()
  })

  test("rejects binary frames from a direct Promise connector", async () => {
    const frames = [
      JSON.stringify({ type: "response.created", response: { id: "r1", status: "in_progress" } }),
      JSON.stringify({ type: "response.completed", response: { id: "r1", status: "completed", output: [] } }),
    ]
    const client = AI.make({
      fetch: () => Promise.reject(new Error("unexpected HTTP")),
      webSocket: {
        connect: () => ({
          send: () => {},
          close: () => {},
          receive: (async function* () {
            const encoder = new TextEncoder()
            for (const frame of frames) yield encoder.encode(frame)
          })(),
        }),
      },
    })
    const error = await client
      .text({ model, prompt: "hi" }, { webSocket: { session: "s1" } })
      .catch((cause: unknown) => cause)
    expect(error).toBeInstanceOf(AIError)
    expect((error as AIError).reason).toMatchObject({
      _tag: "Network",
      code: "message",
      phase: "receive",
      delivery: "accepted",
    })
    await client.dispose()
  })
})
