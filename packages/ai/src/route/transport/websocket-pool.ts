export * as WebSocketPool from "./websocket-pool.js"

import { Cause, Clock, Context, Duration, Effect, Fiber, Option, Queue, Scope, Semaphore, Stream, Tracer } from "effect"
import { Headers } from "effect/http"
import { Socket } from "effect/socket"
import {
  AIError,
  AIErrorReason,
  TransportError,
  type HttpContext,
  type TransportOperation,
} from "../../schema/index.js"
import type {
  ChannelCheckpoint,
  ChannelObservation,
  WebSocketChannelExchange,
  WebSocketChannelExecution,
  WebSocketChannelExecutor,
} from "./websocket-channel.js"
import { WebSocketTransport } from "./websocket.js"

/** Where a channel connects: the URL and handshake headers, after the handshake hooks ran. */
export interface Handshake {
  readonly url: string
  readonly headers: Readonly<Record<string, string>>
}

/** One open socket: send text frames, receive text frames, close it. */
export interface Channel {
  readonly send: (frame: string) => Effect.Effect<void, AIError>
  /** Every frame the socket receives, in order. Fails when the socket errors or closes. */
  readonly receive: Stream.Stream<string, AIError>
  readonly close: Effect.Effect<void>
  /** The upgrade response, when the connector has it; errors and the call's `http` carry it. */
  readonly http?: HttpContext
}

/** Opens channels. A pool calls it when a session needs a new socket. */
export interface Connector {
  readonly connect: (session: string, handshake: Handshake) => Effect.Effect<Channel, AIError>
}

export interface Hooks {
  /** Runs before a connection is chosen; the result selects the socket, so changed headers open a new one. */
  readonly onHandshake?: (input: Handshake & { readonly session: string }) => Effect.Effect<Handshake>
  /** Sees each outbound `response.create` frame and returns the frame to send. */
  readonly onSend?: (input: { readonly session: string; readonly frame: string }) => Effect.Effect<string>
  /** Sees each inbound frame before it is decoded and returns the frame to decode. */
  readonly onReceive?: (input: { readonly session: string; readonly frame: string }) => Effect.Effect<string>
}

/**
 * What a session does when WebSocket fails: `"sticky"` keeps it on HTTP until it is closed, `"request"` uses HTTP for
 * that request only, `"never"` fails the request instead.
 */
export type Fallback = "sticky" | "request" | "never"

export type EventType =
  | "connect"
  | "connect_failure"
  | "reuse"
  | "rotation"
  | "reconnect"
  | "send"
  | "terminal"
  | "rejection"
  | "cancellation"
  | "ambiguous_delivery"
  | "protocol_failure"
  | "fallback"
  | "close"

/** A pool lifecycle event: `attributes` holds its detail, such as `reason` for `rotation` and `fallback`. */
export interface Event {
  readonly type: EventType
  readonly session: string
  readonly attributes: Readonly<Record<string, string>>
}

export interface Settings extends Hooks {
  /** Opens sockets; defaults to the `WebSocketConstructor` in context, else the global `WebSocket`. */
  readonly connector?: Connector
  /** Milliseconds to open a socket before falling back; 15 seconds by default. */
  readonly connectTimeout?: number
  /** Milliseconds without a frame before a request fails; 30 minutes by default, `false` for no limit. */
  readonly idleTimeout?: number | false
  /** Milliseconds after which a socket is replaced before the next send; defaults to the provider's (55 minutes). */
  readonly rotateAfter?: number
  /** `"sticky"` by default. */
  readonly fallback?: Fallback
  readonly onEvent?: (event: Event) => Effect.Effect<void>
}

/** Per-call WebSocket options: the session whose socket carries the call. Hooks run inside the pool's. */
export interface Options extends Hooks {
  readonly session: string
  /** Overrides the pool's `idleTimeout` for this call. */
  readonly idleTimeout?: number | false
}

export interface Pool {
  /** Closes the session's socket and forgets its state, HTTP fallback included. */
  readonly close: (session: string) => Effect.Effect<void>
  /** Closes every session. The pool stays usable. */
  readonly closeAll: Effect.Effect<void>
  readonly [executorKey]: (options: Options) => WebSocketChannelExecutor
}

export const executorKey = Symbol.for("@opencode/ai/WebSocket.executor")

/** A pool, or a connector that opens one socket per request. */
export type Source = Pool | Connector

/** The source the AI layer routes `webSocket: { session }` calls through. */
export class Service extends Context.Service<Service, Source>()("@opencode/ai/WebSocket") {}

const ROTATE_AFTER_MS = 55 * 60 * 1000
const CONNECT_TIMEOUT_MS = 15_000
// Reasoning models can stream nothing for several minutes while still working.
const IDLE_TIMEOUT_MS = 30 * 60 * 1000
/** Consecutive exchanges lost to the socket before a sticky session stays on HTTP. */
const MAX_STREAM_FAILURES = 5

interface Active {
  readonly queue: Queue.Queue<string, AIError>
  delivery: "send-attempted" | "provider-observed" | "terminal"
}

interface Connection {
  readonly affinity: string
  readonly channel: Channel
  readonly openedAt: number
  active?: Active
  closing: boolean
  checkpoint?: ChannelCheckpoint
  pending?: { readonly token: object; readonly checkpoint: ChannelCheckpoint }
  reader?: Fiber.Fiber<unknown, unknown>
}

interface State {
  readonly lock: Semaphore.Semaphore
  closed: boolean
  httpFallback: boolean
  streamFailures: number
  socket?: Connection
}

interface Interceptor {
  readonly handshake?: (connect: Handshake) => Effect.Effect<Handshake>
  readonly send?: (frame: string) => Effect.Effect<string>
  readonly receive?: (frame: string) => Effect.Effect<string>
}

/** The executor for one call: a pool's session, or a fresh socket from a connector. */
export const executor = (source: Source, options: Options): WebSocketChannelExecutor =>
  executorKey in source ? source[executorKey](options) : direct(source, options)

/** One socket per request from `connector`, closed when the request ends. Always sends the full request. */
const direct = (connector: Connector, options: Options): WebSocketChannelExecutor => {
  const interceptor = intercept(undefined, options)
  return WebSocketTransport.makeDirect({
    open: (input) =>
      Effect.gen(function* () {
        const handshake = interceptor.handshake
          ? yield* interceptor.handshake({ url: input.url, headers: { ...input.headers } })
          : { url: input.url, headers: { ...input.headers } }
        const channel = yield* connector.connect(options.session, handshake)
        return {
          sendText: (message: string) =>
            (interceptor.send ? interceptor.send(message) : Effect.succeed(message)).pipe(Effect.flatMap(channel.send)),
          messages: interceptor.receive ? channel.receive.pipe(Stream.mapEffect(interceptor.receive)) : channel.receive,
          close: channel.close,
          http: channel.http,
        }
      }),
  })
}

/** A connector over a `WebSocketConstructor`: the one in context, else the global `WebSocket`. */
const defaultConnector = Effect.gen(function* () {
  const constructor = Option.getOrElse(
    yield* Effect.serviceOption(Socket.WebSocketConstructor),
    () => globalConstructor,
  )
  return fromConstructor(constructor)
})

const fromConstructor = (constructor: Socket.WebSocketConstructor["Service"]): Connector => ({
  connect: (_session, handshake) =>
    WebSocketTransport.open({ url: handshake.url, headers: Headers.fromInput(handshake.headers) }).pipe(
      Effect.provideService(Socket.WebSocketConstructor, constructor),
      Effect.map((connection) => ({
        send: connection.sendText,
        receive: connection.messages.pipe(
          Stream.mapEffect((message) =>
            typeof message === "string"
              ? Effect.succeed(message)
              : Effect.fail(
                  transportError("Unsupported binary WebSocket frame", {
                    url: handshake.url,
                    operation: "read",
                    code: "message",
                    phase: "receive",
                  }),
                ),
          ),
        ),
        close: connection.close,
      })),
    ),
})

// Bun and Node accept handshake headers as a second argument; browsers cannot send them.
const globalConstructor: Socket.WebSocketConstructor["Service"] = (url, options) =>
  // oxlint-disable-next-line typescript-eslint/no-unsafe-type-assertion -- Bun and Node extend the browser constructor with handshake options.
  new (globalThis.WebSocket as unknown as new (url: string, options: unknown) => globalThis.WebSocket)(url, options)

/** A pool of one socket per session, closed when the scope closes. */
export const make = Effect.fn("WebSocketPool.make")(function* (settings: Settings = {}) {
  const scope = yield* Scope.Scope
  const connector = settings.connector ?? (yield* defaultConnector)
  const fallbackMode = settings.fallback ?? "sticky"
  const states = new Map<string, State>()
  const state = (session: string) => {
    const current = states.get(session)
    if (current) return current
    const created: State = { lock: Semaphore.makeUnsafe(1), closed: false, httpFallback: false, streamFailures: 0 }
    states.set(session, created)
    return created
  }
  const emit = (session: string, type: EventType, attributes: Record<string, string> = {}) =>
    settings.onEvent ? settings.onEvent({ type, session, attributes }) : Effect.void

  const closeSocket = Effect.fn("WebSocketPool.closeSocket")(function* (
    session: string,
    owner: State,
    socket: Connection,
  ) {
    if (owner.socket === socket) owner.socket = undefined
    if (socket.closing) return
    socket.closing = true
    if (socket.reader) yield* Fiber.interrupt(socket.reader)
    yield* socket.channel.close
    if (socket.active)
      Queue.failCauseUnsafe(
        socket.active.queue,
        Cause.fail(
          transportError("Session WebSocket closed", {
            operation: "read",
            code: "close",
            phase: "close",
            delivery:
              socket.active.delivery === "provider-observed" || socket.active.delivery === "terminal"
                ? "accepted"
                : "ambiguous",
          }),
        ),
      )
    yield* emit(session, "close")
  })

  const poison = Effect.fn("WebSocketPool.poison")(function* (
    session: string,
    owner: State,
    socket: Connection,
    error: AIError,
  ) {
    if (owner.socket === socket) owner.socket = undefined
    if (socket.closing) return
    socket.closing = true
    yield* Effect.logDebug("session websocket poisoned", {
      sessionTransport: "websocket",
      code: error.reason._tag === "Transport" ? error.reason.code : error.reason._tag,
      active: socket.active !== undefined,
    })
    if (socket.active) {
      Queue.failCauseUnsafe(socket.active.queue, Cause.fail(error))
      yield* streamFailure(session, owner)
    }
    yield* emit(session, "protocol_failure")
    yield* socket.channel.close
  })

  // A socket that keeps dying mid-exchange costs a retry every step; after enough consecutive
  // losses a sticky session stays on HTTP.
  const streamFailure = Effect.fn("WebSocketPool.streamFailure")(function* (session: string, owner: State) {
    owner.streamFailures++
    if (owner.streamFailures < MAX_STREAM_FAILURES || fallbackMode !== "sticky") return
    owner.httpFallback = true
    yield* Effect.logWarning("session websocket failed repeatedly; using http", {
      sessionTransport: "websocket",
      failures: owner.streamFailures,
    })
    yield* emit(session, "fallback", { reason: "stream_failures" })
  })

  const open = Effect.fn("WebSocketPool.open")(function* (
    session: string,
    owner: State,
    handshake: Handshake,
    key: string,
  ) {
    return yield* Effect.uninterruptibleMask((restore) =>
      Effect.gen(function* () {
        const channel = yield* restore(
          connector.connect(session, handshake).pipe(
            Effect.timeoutOrElse({
              duration: settings.connectTimeout ?? CONNECT_TIMEOUT_MS,
              orElse: () =>
                transportError("Timed out opening the Session WebSocket", {
                  url: handshake.url,
                  operation: "request",
                  code: "connect-timeout",
                  phase: "connect",
                  delivery: "not-sent",
                }),
            }),
            Effect.withSpan("WebSocketPool.connect"),
          ),
        )
        if (owner.closed) {
          yield* channel.close
          return yield* transportError("Session WebSocket owner closed while connecting", {
            operation: "request",
            code: "owner-closed",
            phase: "connect",
            delivery: "not-sent",
          })
        }
        const socket: Connection = {
          affinity: key,
          channel,
          openedAt: yield* Clock.currentTimeMillis,
          closing: false,
        }
        owner.socket = socket
        socket.reader = yield* channel.receive.pipe(
          Stream.runForEach((message) =>
            Effect.gen(function* () {
              const active = socket.active
              if (!active)
                return yield* transportError("WebSocket data arrived without an active exchange", {
                  url: handshake.url,
                  operation: "read",
                  code: "idle-data",
                  phase: "receive",
                })
              active.delivery = "provider-observed"
              Queue.offerUnsafe(active.queue, message)
            }),
          ),
          Effect.catch((error) =>
            socket.closing
              ? Effect.void
              : poison(
                  session,
                  owner,
                  socket,
                  annotate(error, {
                    phase: error.reason._tag === "Transport" && error.reason.phase === "close" ? "close" : "receive",
                    delivery:
                      socket.active?.delivery === "provider-observed" || socket.active?.delivery === "terminal"
                        ? "accepted"
                        : error.reason._tag === "Transport" && error.reason.code === "1009"
                          ? "rejected"
                          : "ambiguous",
                  }),
                ),
          ),
          withoutParentSpan,
          Effect.forkIn(scope, { startImmediately: true }),
        )
        yield* Effect.logDebug("session websocket connected", {
          sessionTransport: "websocket",
          phase: "connect",
        })
        yield* emit(session, "connect")
        return socket
      }),
    )
  })

  const fallback = (exchange: WebSocketChannelExchange): WebSocketChannelExecution => ({
    frames: exchange.fallback(),
    complete: Effect.void,
  })

  const start = Effect.fn("WebSocketPool.start")(function* (
    session: string,
    owner: State,
    input: WebSocketChannelExchange,
    interceptor: Interceptor,
    idleTimeout: number | false,
  ) {
    if (owner.closed)
      return yield* transportError("Session WebSocket owner is closed", {
        operation: "request",
        code: "owner-closed",
        phase: "queue",
        delivery: "not-sent",
      })
    if (owner.httpFallback) return fallback(input)
    const selected = interceptor.handshake
      ? yield* interceptor.handshake({ url: input.connect.url, headers: { ...input.connect.headers } })
      : undefined
    const exchange: WebSocketChannelExchange = selected
      ? { ...input, connect: { ...input.connect, url: selected.url, headers: Headers.fromInput(selected.headers) } }
      : input
    const handshake = { url: exchange.connect.url, headers: { ...exchange.connect.headers } }
    const key = affinity(handshake)
    const now = yield* Clock.currentTimeMillis
    const current = owner.socket
    const rotateAfter = settings.rotateAfter ?? exchange.connect.rotateAfterMs ?? ROTATE_AFTER_MS
    const rotation = current
      ? current.affinity !== key
        ? "affinity"
        : now - current.openedAt >= rotateAfter
          ? "age"
          : undefined
      : undefined
    if (current && rotation) {
      yield* Effect.logDebug("session websocket rotating", {
        sessionTransport: "websocket",
        phase: "connect",
        reason: rotation,
      })
      yield* emit(session, "rotation", { reason: rotation })
      yield* emit(session, "reconnect")
      yield* closeSocket(session, owner, current)
    }

    if (owner.socket)
      yield* Effect.logDebug("session websocket reused", {
        sessionTransport: "websocket",
        phase: "connect",
      })
    if (owner.socket) yield* emit(session, "reuse")
    const socket = owner.socket
      ? owner.socket
      : yield* open(session, owner, handshake, key).pipe(
          Effect.catch((error) => {
            if (error.reason._tag === "Transport" && error.reason.code === "owner-closed") return Effect.fail(error)
            if (fallbackMode === "never")
              return Effect.fail(annotate(error, { phase: "connect", delivery: "not-sent" }))
            // A sticky session stays on HTTP after any connect failure, transient or not: a network that refuses
            // the upgrade would otherwise charge every step for a failed connect.
            if (fallbackMode === "sticky") owner.httpFallback = true
            return Effect.logWarning("session websocket connect failed; using http", {
              sessionTransport: "websocket",
              phase: "connect",
              delivery: "not-sent",
              code: error.reason._tag === "Transport" ? error.reason.code : error.reason._tag,
            }).pipe(
              Effect.andThen(emit(session, "connect_failure")),
              Effect.andThen(emit(session, "fallback")),
              Effect.as(undefined),
            )
          }),
        )
    if (!socket) return fallback(exchange)

    if (socket.pending) {
      socket.pending = undefined
      socket.checkpoint = undefined
    }

    const create = yield* exchange.driver.create(socket.checkpoint).pipe(
      Effect.tapError(() => closeSocket(session, owner, socket)),
      Effect.onInterrupt(() => closeSocket(session, owner, socket)),
    )
    if (create.mode === "full") socket.checkpoint = undefined
    const message = interceptor.send
      ? yield* interceptor.send(create.message).pipe(Effect.onInterrupt(() => closeSocket(session, owner, socket)))
      : create.message
    yield* Effect.logDebug("session websocket sending", {
      sessionTransport: "websocket",
      phase: "send",
      mode: create.mode,
    })
    const active: Active = {
      queue: yield* Queue.unbounded<string, AIError>(),
      delivery: "send-attempted",
    }
    socket.active = active
    const sent = yield* socket.channel.send(message).pipe(
      Effect.withSpan("WebSocketPool.send"),
      Effect.onInterrupt(() => closeSocket(session, owner, socket)),
      Effect.result,
    )
    if (sent._tag === "Failure") {
      const failure = new AIError({
        reason: AIErrorReason.make({
          ...sent.failure.reason,
          message: sent.failure.message,
          cause: sent.failure.reason.cause,
          http: sent.failure.reason.http ?? socket.channel.http,
        }),
      })
      const notSent = failure.reason._tag === "Transport" && failure.reason.delivery === "not-sent"
      yield* closeSocket(session, owner, socket)
      if (notSent && fallbackMode !== "never") {
        yield* emit(session, "fallback")
        return fallback(exchange)
      }
      if (notSent) return yield* failure
      yield* emit(session, "ambiguous_delivery")
      yield* streamFailure(session, owner)
      return yield* annotate(failure, { phase: "send", delivery: "ambiguous" })
    }
    yield* emit(session, "send")

    let terminal: ChannelObservation | undefined
    const token = {}
    const frames = Stream.fromQueue(active.queue).pipe(
      Stream.timeoutOrElse({
        duration: idleTimeout === false ? Duration.infinity : idleTimeout,
        orElse: () =>
          Stream.fail(
            transportError("Timed out waiting for WebSocket data", {
              url: exchange.connect.url,
              operation: "read",
              code: "idle-timeout",
              phase: "receive",
              delivery: active.delivery === "provider-observed" ? "accepted" : "ambiguous",
            }),
          ),
      }),
      Stream.mapEffect((frame) => (interceptor.receive ? interceptor.receive(frame) : Effect.succeed(frame))),
      Stream.mapEffect((frame) => exchange.driver.observe(create, frame)),
      Stream.tap((observation) =>
        Effect.sync(() => {
          if (!observationTerminal(observation)) return
          terminal = observation
          active.delivery = "terminal"
          const staged = observation.type === "completed" ? observation.checkpoint : undefined
          if (staged) socket.pending = { token, checkpoint: staged }
          if (observation.type !== "completed" || !staged) socket.checkpoint = undefined
        }),
      ),
      Stream.takeUntil(observationTerminal),
      Stream.mapEffect(observationFrame),
      Stream.ensuring(
        Effect.gen(function* () {
          if (socket.active === active) socket.active = undefined
          const pending = yield* Queue.size(active.queue)
          yield* Queue.shutdown(active.queue)
          if (terminal && pending === 0) {
            owner.streamFailures = 0
            yield* emit(session, "terminal", { type: terminal.type })
            if (terminal.type === "rejected") yield* emit(session, "rejection", { recovery: terminal.recovery })
            // The Codex backend stops serving a connection after any error frame: the next request is never answered
            // and the socket dies with 1006. api.openai.com keeps it open, so reconnecting costs one handshake there.
            // Drop the socket after every error so retries never race that.
            if (terminal.type !== "completed" && terminal.type !== "incomplete")
              yield* closeSocket(session, owner, socket)
            return
          }
          yield* emit(session, "cancellation")
          socket.checkpoint = undefined
          socket.pending = undefined
          const error = terminal
            ? transportError("WebSocket data arrived after the terminal event", {
                url: exchange.connect.url,
                operation: "read",
                code: "idle-data",
                phase: "receive",
                delivery: "accepted",
              })
            : transportError("Session WebSocket exchange did not reach a terminal event", {
                url: exchange.connect.url,
                operation: "read",
                code: "incomplete",
                phase: "receive",
                delivery: active.delivery === "provider-observed" ? "accepted" : "ambiguous",
              })
          yield* poison(session, owner, socket, error)
        }),
      ),
      Stream.catch((error) => {
        if (
          fallbackMode === "never" ||
          error.reason._tag !== "Transport" ||
          error.reason.code !== "1009" ||
          error.reason.delivery !== "rejected"
        )
          return Stream.fail(error)
        if (fallbackMode === "sticky") owner.httpFallback = true
        return Stream.unwrap(
          Effect.logWarning("session websocket request too large; using http", {
            sessionTransport: "websocket",
            phase: "close",
            delivery: "rejected",
            code: error.reason.code,
          }).pipe(
            Effect.andThen(emit(session, "fallback", { reason: "message_too_large" })),
            Effect.as(exchange.fallback()),
          ),
        )
      }),
    )
    const complete = Effect.sync(() => {
      if (owner.socket !== socket || socket.pending?.token !== token) return
      socket.checkpoint = socket.pending.checkpoint
      socket.pending = undefined
    })
    return { frames, complete, http: socket.channel.http }
  })

  const bind = (options: Options): WebSocketChannelExecutor => {
    const interceptor = intercept(settings, options)
    const idleTimeout = options.idleTimeout ?? settings.idleTimeout ?? IDLE_TIMEOUT_MS
    return {
      execute: (exchange) => {
        const owner = state(options.session)
        let execution: WebSocketChannelExecution | undefined
        return Effect.succeed({
          get http() {
            return execution?.http
          },
          frames: Stream.unwrap(
            Effect.acquireRelease(owner.lock.take(1), () => owner.lock.release(1), { interruptible: true }).pipe(
              Effect.andThen(start(options.session, owner, exchange, interceptor, idleTimeout)),
              Effect.tap((started) =>
                Effect.sync(() => {
                  execution = started
                }),
              ),
              Effect.map((started) => started.frames),
            ),
          ),
          complete: Effect.suspend(() => execution?.complete ?? Effect.void),
        })
      },
    }
  }

  const close = Effect.fn("WebSocketPool.close")(function* (session: string) {
    const owner = states.get(session)
    if (!owner) return
    states.delete(session)
    owner.closed = true
    if (owner.socket) yield* closeSocket(session, owner, owner.socket)
  })
  const closeAll = Effect.suspend(() => {
    const owners = Array.from(states)
    states.clear()
    return Effect.forEach(
      owners,
      ([session, owner]) => {
        owner.closed = true
        return owner.socket ? closeSocket(session, owner, owner.socket) : Effect.void
      },
      { discard: true },
    )
  })

  yield* Effect.addFinalizer(() => closeAll)
  const pool: Pool = { close, closeAll, [executorKey]: bind }
  return pool
})

// Outbound frames pass the call's hook, then the pool's; inbound frames the pool's, then the call's.
const intercept = (pool: Hooks | undefined, call: Options): Interceptor => {
  const session = call.session
  const handshakes = [call.onHandshake, pool?.onHandshake].filter((hook) => hook !== undefined)
  const sends = [call.onSend, pool?.onSend].filter((hook) => hook !== undefined)
  const receives = [pool?.onReceive, call.onReceive].filter((hook) => hook !== undefined)
  const frames = (hooks: typeof sends) => (frame: string) =>
    Effect.reduce(
      hooks,
      () => frame,
      (current, hook) => hook({ session, frame: current }),
    )
  return {
    handshake:
      handshakes.length === 0
        ? undefined
        : (connect) =>
            Effect.reduce(
              handshakes,
              () => connect,
              (current, hook) => hook({ session, url: current.url, headers: current.headers }),
            ),
    send: sends.length === 0 ? undefined : frames(sends),
    receive: receives.length === 0 ? undefined : frames(receives),
  }
}

const affinity = (handshake: Handshake) =>
  `${handshake.url}:${JSON.stringify(Object.entries(handshake.headers).sort(([a], [b]) => a.localeCompare(b)))}`

const transportError = (
  message: string,
  input: {
    readonly operation: TransportOperation
    readonly url?: string
    readonly code?: string
    readonly phase?: TransportError["phase"]
    readonly delivery?: TransportError["delivery"]
  },
) =>
  new AIError({
    reason: new TransportError({ message, transport: "websocket", ...input }),
  })

const annotate = (
  error: AIError,
  input: { readonly phase: TransportError["phase"]; readonly delivery: TransportError["delivery"] },
) => {
  if (error.reason._tag !== "Transport") return error
  return new AIError({
    reason: new TransportError({
      ...error.reason,
      message: error.message,
      cause: error.reason.cause,
      ...input,
    }),
  })
}

const observationFrame = (observation: ChannelObservation) => {
  if (observation.type === "frame" || observation.type === "completed" || observation.type === "incomplete")
    return Effect.succeed(observation.frame)
  return Effect.fail(observation.error)
}

const observationTerminal = (observation: ChannelObservation) => observation.type !== "frame"

// Readers outlive the request that opened their socket, so they must not hang under its span.
const withoutParentSpan = <A, E, R>(effect: Effect.Effect<A, E, R>) =>
  effect.pipe(
    Effect.updateContext(
      (context: Context.Context<R>) => Context.omit(Tracer.ParentSpan)(context) as Context.Context<R>,
    ),
  )
