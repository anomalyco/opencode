import { describe, expect, test } from "bun:test"
import { Cause, Context, Deferred, Effect, Fiber, Layer, Queue, Stream } from "effect"
import { TestClock } from "effect/testing"
import { Headers } from "effect/http"
import { AIError, HttpContext, WebSocket } from "../src/effect.js"
import type {
  ChannelObservation,
  WebSocketChannelExchange,
  WebSocketChannelExecutor,
  Channel,
  Connector,
} from "../src/route/transport/index.js"
import { WebSocketPool } from "../src/route/transport/websocket-pool.js"

// Session behavior of the pool, ported from OpenCode core's former transport tests. `Transport` binds a session with
// per-call taps the way core does: the pool's hooks read the call's interceptor from the call's context.
interface Interceptor {
  readonly handshake?: (connect: { url: string; headers: Record<string, string> }) => Effect.Effect<WebSocket.Handshake>
  readonly send?: (frame: string) => Effect.Effect<string>
  readonly receive?: (frame: string) => Effect.Effect<string>
}
const Current = Context.Reference<Interceptor | undefined>("test/Interceptor", { defaultValue: () => undefined })

interface TransportInterface {
  readonly bind: (session: string, interceptor?: Interceptor, idleTimeout?: number | false) => WebSocketChannelExecutor
  readonly close: (session: string) => Effect.Effect<void>
  readonly closeAll: Effect.Effect<void>
}
class TransportService extends Context.Service<TransportService, TransportInterface>()("test/Transport") {}
const Transport = {
  Service: TransportService,
  makeLayer: (connector: Connector) =>
    Layer.effect(
      TransportService,
      Effect.gen(function* () {
        const pool = yield* WebSocket.pool({
          connector,
          onHandshake: (input) =>
            Effect.flatMap(Current, (tap) =>
              tap?.handshake ? tap.handshake({ url: input.url, headers: { ...input.headers } }) : Effect.succeed(input),
            ),
          onSend: (input) => Effect.flatMap(Current, (tap) => tap?.send?.(input.frame) ?? Effect.succeed(input.frame)),
          onReceive: (input) =>
            Effect.flatMap(Current, (tap) => tap?.receive?.(input.frame) ?? Effect.succeed(input.frame)),
        })
        return TransportService.of({
          bind: (session, interceptor, idleTimeout) => {
            const executor = WebSocketPool.executor(pool, { session, idleTimeout })
            return {
              execute: (exchange) =>
                executor.execute(exchange).pipe(
                  Effect.map((execution) => ({
                    complete: execution.complete,
                    get http() {
                      return execution.http
                    },
                    frames: execution.frames.pipe(Stream.provideService(Current, interceptor)),
                  })),
                ),
            }
          },
          close: pool.close,
          closeAll: pool.closeAll,
        })
      }),
    ),
}

const session = "ses_transport"
const otherSession = "ses_transport_other"
const queue = <A, E = never>() => Effect.runSync(Queue.unbounded<A, E>())

const error = (message: string, delivery?: AIError.Network["delivery"]) =>
  new AIError({
    reason: new AIError.Network({ message, transport: "websocket", operation: "write", phase: "send", delivery }),
  })

const exchange = (
  id: string,
  input: {
    readonly headers?: Record<string, string>
    readonly fallback?: () => Stream.Stream<string, AIError>
    readonly rotateAfterMs?: number
  } = {},
): WebSocketChannelExchange => ({
  connect: {
    url: "wss://provider.test/responses",
    headers: Headers.fromInput(input.headers),
    rotateAfterMs: input.rotateAfterMs,
  },
  fallback: input.fallback ?? (() => Stream.make(`fallback:${id}`)),
  driver: {
    create: () => Effect.succeed({ message: id, mode: "full" }),
    observe: (_create, frame): Effect.Effect<ChannelObservation, AIError> =>
      Effect.succeed({ type: "completed", frame }),
  },
})

const run = <A, E>(connector: Connector, effect: Effect.Effect<A, E, Transport.Service>) =>
  Effect.runPromise(effect.pipe(Effect.provide(Transport.makeLayer(connector)), Effect.scoped))

const runWithTestClock = <A, E>(connector: Connector, effect: Effect.Effect<A, E, Transport.Service>) =>
  Effect.runPromise(
    effect.pipe(Effect.provide(Transport.makeLayer(connector)), Effect.scoped, Effect.provide(TestClock.layer())),
  )

const collect = (executor: WebSocketChannelExecutor, item: WebSocketChannelExchange) =>
  Effect.gen(function* () {
    const execution = yield* executor.execute(item)
    return Array.from(yield* Stream.runCollect(execution.frames))
  }).pipe(Effect.scoped)

const collectComplete = (executor: WebSocketChannelExecutor, item: WebSocketChannelExchange) =>
  Effect.gen(function* () {
    const execution = yield* executor.execute(item)
    return Array.from(yield* Stream.runCollect(execution.frames.pipe(Stream.onEnd(execution.complete))))
  }).pipe(Effect.scoped)

const automatic = () => {
  const connections: Array<{
    readonly messages: Queue.Queue<string | Uint8Array, AIError>
    readonly headers: Readonly<Record<string, string>>
    closed: number
    sent: string[]
  }> = []
  const connector: Connector = {
    connect: (_session, input) =>
      Effect.gen(function* () {
        const messages = yield* Queue.unbounded<string | Uint8Array, AIError>()
        const record = { messages, headers: input.headers, closed: 0, sent: [] as string[] }
        connections.push(record)
        const connection: Channel = {
          send: (message) =>
            Effect.sync(() => {
              record.sent.push(message)
              Queue.offerUnsafe(messages, `completed:${message}`)
            }),
          receive: Stream.fromQueue(messages),
          close: Effect.sync(() => {
            record.closed++
          }).pipe(Effect.andThen(Queue.shutdown(messages)), Effect.asVoid),
        }
        return connection
      }),
  }
  return { connector, connections }
}

describe("WebSocket pool sessions", () => {
  test("exposes response metadata once the lazy connection opens", async () => {
    const http = new HttpContext({
      url: "https://provider.test/responses",
      status: 101,
      headers: { "x-request-id": "upgrade-request" },
    })
    const messages = queue<string | Uint8Array, AIError>()
    const connector: Connector = {
      connect: () =>
        Effect.succeed({
          http,
          send: () => Effect.sync(() => Queue.offerUnsafe(messages, "completed")).pipe(Effect.asVoid),
          receive: Stream.fromQueue(messages),
          close: Queue.shutdown(messages).pipe(Effect.asVoid),
        }),
    }
    await run(
      connector,
      Effect.gen(function* () {
        const transport = yield* Transport.Service
        const execution = yield* transport.bind(session).execute(exchange("first"))
        expect(execution.http).toBeUndefined()
        yield* execution.frames.pipe(Stream.runForEach(() => Effect.sync(() => expect(execution.http).toBe(http))))
        expect(execution.http).toBe(http)
      }).pipe(Effect.scoped),
    )
  })

  test("commits checkpoints only after successful outer completion", async () => {
    const messages = queue<string | Uint8Array, AIError>()
    const checkpoints: Array<unknown> = []
    const candidate = { protocol: "test", value: { response: "one" } }
    const connector: Connector = {
      connect: () =>
        Effect.succeed({
          send: (message) => Effect.sync(() => Queue.offerUnsafe(messages, `completed:${message}`)).pipe(Effect.asVoid),
          receive: Stream.fromQueue(messages),
          close: Queue.shutdown(messages).pipe(Effect.asVoid),
        }),
    }
    const item = (id: string): WebSocketChannelExchange => ({
      ...exchange(id),
      driver: {
        create: (checkpoint) =>
          Effect.sync(() => {
            checkpoints.push(checkpoint)
            return { message: id, mode: checkpoint ? "incremental" : "full" }
          }),
        observe: (_create, frame) => Effect.succeed({ type: "completed", frame, checkpoint: candidate }),
      },
    })

    await run(
      connector,
      Effect.gen(function* () {
        const transport = yield* Transport.Service
        const executor = transport.bind(session)
        yield* collectComplete(executor, item("first"))
        yield* collect(executor, item("second"))
        yield* collect(executor, item("third"))

        expect(checkpoints).toEqual([undefined, candidate, undefined])
      }),
    )
  })

  test("selects the connection from the handshake and reopens when it changes", async () => {
    const fixture = automatic()
    const tokens = ["one", "one", "two"]
    await run(
      fixture.connector,
      Effect.gen(function* () {
        const transport = yield* Transport.Service
        const executor = transport.bind(session, {
          handshake: (connect) =>
            Effect.succeed({
              url: connect.url,
              headers: { ...connect.headers, authorization: `Bearer ${tokens.shift()}` },
            }),
        })
        yield* collect(executor, exchange("first", { headers: { "api-key": "k" } }))
        yield* collect(executor, exchange("second", { headers: { "api-key": "k" } }))
        yield* collect(executor, exchange("third", { headers: { "api-key": "k" } }))

        // Same minted token reuses the socket; a rotated token changes the affinity key and reopens it.
        expect(fixture.connections).toHaveLength(2)
        expect(fixture.connections.map((item) => item.headers.authorization)).toEqual(["Bearer one", "Bearer two"])
        expect(fixture.connections.map((item) => item.sent)).toEqual([["first", "second"], ["third"]])
      }),
    )
  })

  test("sends the frame the send tap returns and observes the frame the receive tap returns", async () => {
    const fixture = automatic()
    const seen: Array<{ tap: "send" | "receive"; frame: string }> = []
    await run(
      fixture.connector,
      Effect.gen(function* () {
        const transport = yield* Transport.Service
        const executor = transport.bind(session, {
          send: (frame) => {
            seen.push({ tap: "send", frame })
            return Effect.succeed(`${frame}:rewritten`)
          },
          receive: (frame) => {
            seen.push({ tap: "receive", frame })
            return Effect.succeed(`${frame}:observed`)
          },
        })
        const frames = yield* collect(executor, exchange("first"))

        // The wire carries the rewritten outbound frame; the driver sees the rewritten inbound frame.
        expect(fixture.connections.map((item) => item.sent)).toEqual([["first:rewritten"]])
        expect(frames).toEqual(["completed:first:rewritten:observed"])
        expect(seen).toEqual([
          { tap: "send", frame: "first" },
          { tap: "receive", frame: "completed:first:rewritten" },
        ])
      }),
    )
  })

  test("does not carry a checkpoint across physical connection rotation", async () => {
    const fixture = automatic()
    const checkpoints: Array<unknown> = []
    const candidate = { protocol: "test", value: { response: "one" } }
    const item = (id: string, authorization: string): WebSocketChannelExchange => ({
      ...exchange(id, { headers: { authorization } }),
      driver: {
        create: (checkpoint) =>
          Effect.sync(() => {
            checkpoints.push(checkpoint)
            return { message: id, mode: checkpoint ? "incremental" : "full" }
          }),
        observe: (_create, frame) => Effect.succeed({ type: "completed", frame, checkpoint: candidate }),
      },
    })

    await run(
      fixture.connector,
      Effect.gen(function* () {
        const transport = yield* Transport.Service
        const executor = transport.bind(session)
        yield* collectComplete(executor, item("first", "one"))
        yield* collect(executor, item("second", "two"))

        expect(checkpoints).toEqual([undefined, undefined])
        expect(fixture.connections).toHaveLength(2)
      }),
    )
  })

  test("closes the connection after a provider error frame so the next call reconnects", async () => {
    const fixture = automatic()
    const failed: WebSocketChannelExchange = {
      ...exchange("failed"),
      driver: {
        create: () => Effect.succeed({ message: "failed", mode: "full" }),
        observe: () =>
          Effect.succeed({
            type: "provider-failure",
            error: new AIError({ reason: new AIError.InvalidRequest({ message: "unsupported model" }) }),
          }),
      },
    }

    await run(
      fixture.connector,
      Effect.gen(function* () {
        const transport = yield* Transport.Service
        const executor = transport.bind(session)
        const result = yield* Effect.result(collect(executor, failed))
        expect(result._tag).toBe("Failure")
        expect(yield* collect(executor, exchange("next"))).toEqual(["completed:next"])

        expect(fixture.connections).toHaveLength(2)
        expect(fixture.connections[0]?.closed).toBe(1)
      }),
    )
  })

  test("isolates connections and permits concurrency across Sessions", async () => {
    const started = queue<string>()
    const release = Deferred.makeUnsafe<void>()
    let opened = 0
    const connector: Connector = {
      connect: () =>
        Effect.gen(function* () {
          opened++
          const messages = yield* Queue.unbounded<string | Uint8Array, AIError>()
          return {
            send: (message) =>
              Effect.gen(function* () {
                Queue.offerUnsafe(started, message)
                yield* Deferred.await(release)
                Queue.offerUnsafe(messages, `completed:${message}`)
              }),
            receive: Stream.fromQueue(messages),
            close: Queue.shutdown(messages).pipe(Effect.asVoid),
          }
        }),
    }

    await run(
      connector,
      Effect.gen(function* () {
        const transport = yield* Transport.Service
        const first = yield* collect(transport.bind(session), exchange("first")).pipe(
          Effect.forkChild({ startImmediately: true }),
        )
        const second = yield* collect(transport.bind(otherSession), exchange("second")).pipe(
          Effect.forkChild({ startImmediately: true }),
        )
        expect(new Set([yield* Queue.take(started), yield* Queue.take(started)])).toEqual(new Set(["first", "second"]))
        expect(opened).toBe(2)
        yield* Deferred.succeed(release, undefined)
        yield* Fiber.join(first)
        yield* Fiber.join(second)
      }),
    )
  })

  test("cancels a queued call without affecting the active exchange", async () => {
    const started = Deferred.makeUnsafe<void>()
    const release = Deferred.makeUnsafe<void>()
    const messages = queue<string | Uint8Array, AIError>()
    const sent: string[] = []
    const connector: Connector = {
      connect: () =>
        Effect.succeed({
          send: (message) =>
            Effect.gen(function* () {
              sent.push(message)
              yield* Deferred.succeed(started, undefined)
              yield* Deferred.await(release)
              Queue.offerUnsafe(messages, `completed:${message}`)
            }),
          receive: Stream.fromQueue(messages),
          close: Queue.shutdown(messages).pipe(Effect.asVoid),
        }),
    }

    await run(
      connector,
      Effect.gen(function* () {
        const transport = yield* Transport.Service
        const executor = transport.bind(session)
        const active = yield* collect(executor, exchange("active")).pipe(Effect.forkChild({ startImmediately: true }))
        yield* Deferred.await(started)
        const queued = yield* collect(executor, exchange("queued")).pipe(Effect.forkChild({ startImmediately: true }))
        yield* Fiber.interrupt(queued)
        expect(sent).toEqual(["active"])
        yield* Deferred.succeed(release, undefined)
        expect(yield* Fiber.join(active)).toEqual(["completed:active"])
      }),
    )
  })

  test.each([false, true])("classifies active and queued close (observed: %s)", async (observed) => {
    const started = Deferred.makeUnsafe<void>()
    const messages = queue<string | Uint8Array, AIError>()
    let closed = 0
    const connector: Connector = {
      connect: () =>
        Effect.succeed({
          send: () =>
            observed
              ? Queue.offer(messages, "frame").pipe(Effect.asVoid)
              : Deferred.succeed(started, undefined).pipe(Effect.asVoid),
          receive: Stream.fromQueue(messages),
          close: Effect.sync(() => closed++).pipe(Effect.andThen(Queue.shutdown(messages)), Effect.asVoid),
        }),
    }

    await run(
      connector,
      Effect.gen(function* () {
        const transport = yield* Transport.Service
        const executor = transport.bind(session)
        const item = exchange("active")
        const running = yield* collect(executor, {
          ...item,
          driver: {
            ...item.driver,
            observe: (_create, frame) => Deferred.succeed(started, undefined).pipe(Effect.as({ type: "frame", frame })),
          },
        }).pipe(Effect.result, Effect.forkChild({ startImmediately: true }))
        yield* Deferred.await(started)
        const queued = yield* collect(executor, exchange("queued")).pipe(
          Effect.result,
          Effect.forkChild({ startImmediately: true }),
        )

        yield* transport.close(session)

        expect(yield* Fiber.join(running)).toMatchObject({
          _tag: "Failure",
          failure: { reason: { _tag: "Network", code: "close", delivery: observed ? "accepted" : "ambiguous" } },
        })
        expect(yield* Fiber.join(queued)).toMatchObject({
          _tag: "Failure",
          failure: { reason: { _tag: "Network", code: "owner-closed", phase: "queue", delivery: "not-sent" } },
        })
        expect(closed).toBe(1)
      }),
    )
  })

  test("times out a hanging connect and falls back to http", async () => {
    const connector: Connector = { connect: () => Effect.never }

    await runWithTestClock(
      connector,
      Effect.gen(function* () {
        const transport = yield* Transport.Service
        const running = yield* collect(transport.bind(session), exchange("slow")).pipe(
          Effect.forkChild({ startImmediately: true }),
        )
        yield* Effect.yieldNow
        yield* TestClock.adjust("15 seconds")
        expect(yield* Fiber.join(running)).toEqual(["fallback:slow"])
      }),
    )
  })

  test("times out an idle accepted request and poisons its socket", async () => {
    const started = Deferred.makeUnsafe<void>()
    const messages = queue<string | Uint8Array, AIError>()
    let closed = 0
    const connector: Connector = {
      connect: () =>
        Effect.succeed({
          send: () => Deferred.succeed(started, undefined),
          receive: Stream.fromQueue(messages),
          close: Effect.sync(() => closed++).pipe(Effect.andThen(Queue.shutdown(messages)), Effect.asVoid),
        }),
    }

    await runWithTestClock(
      connector,
      Effect.gen(function* () {
        const transport = yield* Transport.Service
        const running = yield* collect(transport.bind(session), exchange("idle")).pipe(
          Effect.forkChild({ startImmediately: true }),
        )
        yield* Deferred.await(started)
        yield* Effect.yieldNow

        yield* TestClock.adjust("30 minutes")
        const result = yield* Effect.result(Fiber.join(running))

        expect(result).toMatchObject({
          _tag: "Failure",
          failure: { reason: { _tag: "Network", code: "idle-timeout", delivery: "ambiguous" } },
        })
        expect(closed).toBe(1)
      }),
    )
  })

  test("disables the idle timeout when chunkTimeout is false", async () => {
    const started = Deferred.makeUnsafe<void>()
    const messages = queue<string | Uint8Array, AIError>()
    const connector: Connector = {
      connect: () =>
        Effect.succeed({
          send: () => Deferred.succeed(started, undefined),
          receive: Stream.fromQueue(messages),
          close: Queue.shutdown(messages),
        }),
    }

    await runWithTestClock(
      connector,
      Effect.gen(function* () {
        const transport = yield* Transport.Service
        const running = yield* collect(transport.bind(session, undefined, false), exchange("patient")).pipe(
          Effect.forkChild({ startImmediately: true }),
        )
        yield* Deferred.await(started)
        yield* Effect.yieldNow

        yield* TestClock.adjust("2 hours")
        yield* Queue.offer(messages, "completed:patient")

        expect(yield* Fiber.join(running)).toEqual(["completed:patient"])
      }),
    )
  })

  test("closes a newly opened connection when request creation is interrupted", async () => {
    const opened = Deferred.makeUnsafe<void>()
    const messages = queue<string | Uint8Array, AIError>()
    let closed = 0
    const connector: Connector = {
      connect: () =>
        Deferred.succeed(opened, undefined).pipe(
          Effect.as({
            send: () => Effect.void,
            receive: Stream.fromQueue(messages),
            close: Effect.sync(() => closed++).pipe(Effect.andThen(Queue.shutdown(messages)), Effect.asVoid),
          }),
        ),
    }

    await run(
      connector,
      Effect.gen(function* () {
        const transport = yield* Transport.Service
        const item = exchange("first")
        const fiber = yield* collect(transport.bind(session), {
          ...item,
          driver: { create: () => Effect.never, observe: item.driver.observe },
        }).pipe(Effect.forkChild({ startImmediately: true }))
        yield* Deferred.await(opened)
        yield* Fiber.interrupt(fiber)
        expect(closed).toBe(1)
      }),
    )
  })

  test("closes a connection returned after its owner closes during setup", async () => {
    const connecting = Deferred.makeUnsafe<void>()
    const release = Deferred.makeUnsafe<void>()
    let closed = 0
    const connector: Connector = {
      connect: () =>
        Deferred.succeed(connecting, undefined).pipe(
          Effect.andThen(Deferred.await(release)),
          Effect.as({
            send: () => Effect.die("Unexpected send after owner close"),
            receive: Stream.never,
            close: Effect.sync(() => closed++).pipe(Effect.asVoid),
          }),
        ),
    }

    await run(
      connector,
      Effect.gen(function* () {
        const transport = yield* Transport.Service
        const running = yield* collect(
          transport.bind(session),
          exchange("first", { fallback: () => Stream.die("Unexpected fallback after owner close") }),
        ).pipe(Effect.result, Effect.forkChild({ startImmediately: true }))
        yield* Deferred.await(connecting)
        yield* transport.close(session)
        yield* Deferred.succeed(release, undefined)

        expect(yield* Fiber.join(running)).toMatchObject({
          _tag: "Failure",
          failure: { reason: { _tag: "Network", code: "owner-closed", phase: "connect", delivery: "not-sent" } },
        })
        expect(closed).toBe(1)
      }),
    )
  })

  test("keeps the Session on HTTP after repeated mid-stream socket losses", async () => {
    let opens = 0
    const connector: Connector = {
      connect: () =>
        Effect.gen(function* () {
          opens++
          const messages = yield* Queue.unbounded<string | Uint8Array, AIError>()
          return {
            send: () =>
              Effect.sync(() => {
                Queue.failCauseUnsafe(messages, Cause.fail(error("socket dropped")))
              }),
            receive: Stream.fromQueue(messages),
            close: Queue.shutdown(messages).pipe(Effect.asVoid),
          }
        }),
    }

    await run(
      connector,
      Effect.gen(function* () {
        const transport = yield* Transport.Service
        const executor = transport.bind(session)
        for (let attempt = 0; attempt < 5; attempt++) {
          const result = yield* Effect.result(collect(executor, exchange(`attempt-${attempt}`)))
          expect(result._tag).toBe("Failure")
        }
        expect(opens).toBe(5)
        expect(yield* collect(executor, exchange("sixth"))).toEqual(["fallback:sixth"])
        expect(opens).toBe(5)
      }),
    )
  })

  test("falls back to HTTP after close code 1009 and keeps the Session on HTTP", async () => {
    const messages = queue<string | Uint8Array, AIError>()
    let opened = 0
    let fallbacks = 0
    let closed = 0
    const connector: Connector = {
      connect: () =>
        Effect.sync(() => {
          opened++
          return {
            send: () =>
              Effect.sync(() => {
                Queue.failCauseUnsafe(
                  messages,
                  Cause.fail(
                    new AIError({
                      reason: new AIError.Network({
                        message: "message too big",
                        transport: "websocket",
                        operation: "read",
                        code: "1009",
                        phase: "close",
                      }),
                    }),
                  ),
                )
              }),
            receive: Stream.fromQueue(messages),
            close: Effect.sync(() => closed++).pipe(Effect.andThen(Queue.shutdown(messages)), Effect.asVoid),
          }
        }),
    }
    const item = (id: string) =>
      exchange(id, {
        fallback: () => {
          fallbacks++
          return Stream.make(`http:${id}`)
        },
      })

    await run(
      connector,
      Effect.gen(function* () {
        const transport = yield* Transport.Service
        const executor = transport.bind(session)

        expect(yield* collect(executor, item("first"))).toEqual(["http:first"])
        expect(yield* collect(executor, item("second"))).toEqual(["http:second"])
        expect(opened).toBe(1)
        expect(fallbacks).toBe(2)
        expect(closed).toBe(1)
      }),
    )
  })

  test("falls back to HTTP after the provider rejects the connection generation", async () => {
    const fixture = automatic()
    const rejected: WebSocketChannelExchange = {
      ...exchange("rejected"),
      driver: {
        create: () => Effect.succeed({ message: "rejected", mode: "incremental" }),
        observe: () =>
          Effect.succeed({
            type: "rejected",
            recovery: "rotate-and-retry-full",
            error: new AIError({
              reason: new AIError.Network({
                message: "connection limit",
                transport: "websocket",
                operation: "read",
                phase: "receive",
                delivery: "rejected",
                recovery: "rotate-and-retry-full",
              }),
            }),
          }),
      },
    }

    await run(
      fixture.connector,
      Effect.gen(function* () {
        const transport = yield* Transport.Service
        const executor = transport.bind(session)

        expect(yield* collect(executor, rejected)).toEqual(["fallback:rejected"])
        expect(yield* collect(executor, exchange("retry"))).toEqual(["fallback:retry"])
        expect(fixture.connections).toHaveLength(1)
        expect(fixture.connections[0]?.closed).toBe(1)
      }),
    )
  })

  test("does not fall back after a rejected connection has emitted a frame", async () => {
    const messages = queue<string | Uint8Array, AIError>()
    let fallbacks = 0
    const connector: Connector = {
      connect: () =>
        Effect.succeed({
          send: () =>
            Effect.sync(() => {
              Queue.offerUnsafe(messages, "first")
              Queue.offerUnsafe(messages, "second")
            }),
          receive: Stream.fromQueue(messages),
          close: Queue.shutdown(messages).pipe(Effect.asVoid),
        }),
    }
    const rejected: WebSocketChannelExchange = {
      ...exchange("rejected"),
      driver: {
        create: () => Effect.succeed({ message: "rejected", mode: "incremental" }),
        observe: (_create, frame) =>
          Effect.succeed(
            frame === "first"
              ? { type: "frame", frame }
              : {
                  type: "rejected",
                  recovery: "rotate-and-retry-full",
                  error: new AIError({
                    reason: new AIError.Network({
                      message: "connection limit",
                      transport: "websocket",
                      operation: "read",
                      phase: "receive",
                      delivery: "rejected",
                      recovery: "rotate-and-retry-full",
                    }),
                  }),
                },
          ),
      },
      fallback: () => {
        fallbacks++
        return Stream.make("http")
      },
    }

    await run(
      connector,
      Effect.gen(function* () {
        const transport = yield* Transport.Service
        const executor = transport.bind(session)

        expect(yield* Effect.result(collect(executor, rejected))).toMatchObject({ _tag: "Failure" })
        expect(fallbacks).toBe(0)
      }),
    )
  })

  for (const fromConnection of [false, true]) {
    test(`preserves ${fromConnection ? "connection" : "error"} HTTP context on an ambiguous send failure without fallback`, async () => {
      const messages = queue<string | Uint8Array, AIError>()
      const cause = new Error("socket write failed")
      const http = new HttpContext({
        url: "https://provider.test/responses",
        status: 101,
        headers: { "x-request-id": "one" },
      })
      const failure = new AIError({
        reason: new AIError.Network({
          message: "send failed",
          transport: "websocket",
          operation: "write",
          code: "ECONNRESET",
          body: '{"error":"connection reset"}',
          http: fromConnection ? undefined : http,
          cause,
        }),
      })
      let fallbacks = 0
      let closed = 0
      const connector: Connector = {
        connect: () =>
          Effect.succeed({
            http: fromConnection ? http : undefined,
            send: () => Effect.fail(failure),
            receive: Stream.fromQueue(messages),
            close: Effect.sync(() => closed++).pipe(Effect.andThen(Queue.shutdown(messages)), Effect.asVoid),
          }),
      }

      await run(
        connector,
        Effect.gen(function* () {
          const transport = yield* Transport.Service
          const result = yield* Effect.result(
            collect(
              transport.bind(session),
              exchange("first", {
                fallback: () => {
                  fallbacks++
                  return Stream.make("http")
                },
              }),
            ),
          )
          expect(result).toMatchObject({
            _tag: "Failure",
            failure: {
              message: "send failed",
              reason: {
                _tag: "Network",
                message: "send failed",
                body: failure.reason.body,
                http,
                phase: "send",
                delivery: "ambiguous",
                code: "ECONNRESET",
              },
            },
          })
          if (result._tag !== "Failure") throw new Error("Expected transport failure")
          expect(result.failure.reason).toBeInstanceOf(AIError.Network)
          expect(result.failure.reason).toBeInstanceOf(Error)
          expect(result.failure.cause).toBe(result.failure.reason)
          expect(result.failure.reason.cause).toBe(cause)
          expect(fallbacks).toBe(0)
          expect(closed).toBe(1)
        }),
      )
    })
  }

  test("rotates when refreshed authorization changes handshake affinity", async () => {
    const fixture = automatic()

    await run(
      fixture.connector,
      Effect.gen(function* () {
        const transport = yield* Transport.Service
        const executor = transport.bind(session)
        yield* collect(executor, exchange("first", { headers: { authorization: "one" } }))
        yield* collect(executor, exchange("second", { headers: { authorization: "one" } }))
        yield* collect(executor, exchange("third", { headers: { authorization: "two" } }))
        expect(fixture.connections).toHaveLength(2)
        expect(fixture.connections[0]?.closed).toBe(1)
        expect(fixture.connections.map((item) => item.headers.authorization)).toEqual(["one", "two"])
      }),
    )
  })

  test("poisons a socket that receives data while idle", async () => {
    const fixture = automatic()

    await run(
      fixture.connector,
      Effect.gen(function* () {
        const transport = yield* Transport.Service
        const executor = transport.bind(session)
        yield* collect(executor, exchange("first"))
        const connection = fixture.connections[0]
        if (!connection) throw new Error("Expected connection")
        Queue.offerUnsafe(connection.messages, "late")
        yield* Effect.yieldNow
        yield* collect(executor, exchange("second"))
        expect(fixture.connections).toHaveLength(2)
        expect(fixture.connections[0]?.closed).toBe(1)
      }),
    )
  })

  test("buffers a synchronous burst of frames larger than any fixed capacity", async () => {
    // Bun dispatches every frame in a read buffer in one tick; a large tool call streams thousands
    // of small argument deltas, so the exchange must absorb the whole burst before it can consume.
    const burst = 1500
    const messages = queue<string | Uint8Array, AIError>()
    let closed = 0
    const connector: Connector = {
      connect: () =>
        Effect.succeed({
          send: () =>
            Effect.sync(() => {
              for (let index = 0; index < burst; index++) Queue.offerUnsafe(messages, `frame:${index}`)
              Queue.offerUnsafe(messages, "completed")
            }),
          receive: Stream.fromQueue(messages),
          close: Effect.sync(() => closed++).pipe(Effect.andThen(Queue.shutdown(messages)), Effect.asVoid),
        }),
    }

    await run(
      connector,
      Effect.gen(function* () {
        const transport = yield* Transport.Service
        const item = exchange("first")
        const frames = yield* collect(transport.bind(session), {
          ...item,
          driver: {
            create: item.driver.create,
            observe: (_create, frame) =>
              Effect.succeed(
                frame === "completed" ? { type: "completed" as const, frame } : { type: "frame" as const, frame },
              ),
          },
        })
        expect(frames).toHaveLength(burst + 1)
        expect(frames.slice(0, 3)).toEqual(["frame:0", "frame:1", "frame:2"])
        expect(frames.at(-2)).toBe(`frame:${burst - 1}`)
        expect(frames.at(-1)).toBe("completed")
        expect(closed).toBe(0)
      }),
    )
  })
})
