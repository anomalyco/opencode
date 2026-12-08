export * as WebSocketPool from "./websocket-pool.js"

import { Cause, Clock, Context, Duration, Effect, Fiber, Option, Queue, Scope, Semaphore, Stream, Tracer } from "effect"
import { Headers } from "effect/http"
import { Socket } from "effect/socket"
import { AIError, AIErrorReason, TransportError, timeoutConfig } from "../../schema/index.js"
import type { HttpContext, LLMRequest } from "../../schema/index.js"
import type {
  ChannelCheckpoint,
  ChannelObservation,
  WebSocketChannelExchange,
  WebSocketChannelExecution,
  WebSocketChannelExecutor,
} from "./websocket-channel.js"
import { WebSocketTransport } from "./websocket.js"

export interface Handshake {
  readonly url: string
  readonly headers: Readonly<Record<string, string>>
}

/** One open socket. `receive` fails when the socket errors or closes. */
export interface Channel {
  readonly send: (frame: string) => Effect.Effect<void, AIError>
  readonly receive: Stream.Stream<string, AIError>
  readonly close: Effect.Effect<void>
  readonly http?: HttpContext
}

export interface Connector {
  readonly connect: (session: string, handshake: Handshake) => Effect.Effect<Channel, AIError>
}

/** `"sticky"` keeps a failed session on HTTP until it is closed, `"request"` falls back once, `"never"` fails. */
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

export interface Event {
  readonly type: EventType
  readonly session: string
  readonly attributes: Readonly<Record<string, string>>
}

export interface Settings {
  /** Defaults to the `WebSocketConstructor` in context, else the global `WebSocket`. */
  readonly connector?: Connector
  /** Milliseconds; 15 seconds by default. */
  readonly connectTimeout?: number
  /** Milliseconds before a socket is replaced; defaults to the provider's (55 minutes). */
  readonly rotateAfter?: number
  readonly fallback?: Fallback
  readonly onEvent?: (event: Event) => Effect.Effect<void>
  /** Its result selects the socket, so changed headers open a new one. */
  readonly onHandshake?: (input: Handshake & Served) => Effect.Effect<Handshake>
  readonly onSend?: (input: Served & { readonly frame: string }) => Effect.Effect<string>
  readonly onReceive?: (input: Served & { readonly frame: string }) => Effect.Effect<string>
}

/** A hook's session, and the request with its model's options merged (set by every built-in API). */
export type Served = { readonly session: string; readonly request?: LLMRequest }

export interface Options {
  readonly session: string
  /** Milliseconds, `false` for none; defaults to the request's chunk timeout, else 30 minutes. */
  readonly idleTimeout?: number | false
}

export interface Pool {
  /** Closes the session's socket and forgets its state, HTTP fallback included. */
  readonly close: (session: string) => Effect.Effect<void>
  readonly closeAll: Effect.Effect<void>
  readonly [executorKey]: (options: Options) => WebSocketChannelExecutor
}

export const executorKey = Symbol.for("@opencode/ai/WebSocket.executor")

/** A pool, or a connector that opens one socket per call. */
export type Source = Pool | Connector

export class Service extends Context.Service<Service, Source>()("@opencode/ai/WebSocket") {}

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
  readonly session: string
  readonly lock: Semaphore.Semaphore
  closed: boolean
  httpFallback: boolean
  streamFailures: number
  socket?: Connection
}

export const executor = (source: Source, options: Options): WebSocketChannelExecutor =>
  executorKey in source
    ? source[executorKey](options)
    : WebSocketTransport.makeDirect({
        open: (input) =>
          source
            .connect(options.session, { url: input.url, headers: { ...input.headers } })
            .pipe(Effect.map((channel) => ({ ...channel, sendText: channel.send, messages: channel.receive }))),
      })

/** A pool of one socket per session, closed when the scope closes. */
export const make = Effect.fn("WebSocketPool.make")(function* (settings: Settings = {}) {
  const scope = yield* Scope.Scope
  const connector = settings.connector ?? fromConstructor(yield* Effect.serviceOption(Socket.WebSocketConstructor))
  const fallbackMode = settings.fallback ?? "sticky"
  const states = new Map<string, State>()
  const emit = (owner: State, type: EventType, attributes: Record<string, string> = {}) =>
    settings.onEvent ? settings.onEvent({ type, session: owner.session, attributes }) : Effect.void

  const closeSocket = Effect.fn("WebSocketPool.closeSocket")(function* (owner: State, socket: Connection) {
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
            delivery: socket.active.delivery === "send-attempted" ? "ambiguous" : "accepted",
          }),
        ),
      )
    yield* emit(owner, "close")
  })

  const poison = Effect.fn("WebSocketPool.poison")(function* (owner: State, socket: Connection, error: AIError) {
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
      yield* streamFailure(owner)
    }
    yield* emit(owner, "protocol_failure")
    yield* socket.channel.close
  })

  // A socket that keeps dying mid-exchange costs a retry every step; after enough consecutive losses a sticky
  // session stays on HTTP.
  const streamFailure = Effect.fn("WebSocketPool.streamFailure")(function* (owner: State) {
    owner.streamFailures++
    if (owner.streamFailures < MAX_STREAM_FAILURES || fallbackMode !== "sticky") return
    owner.httpFallback = true
    yield* Effect.logWarning("session websocket failed repeatedly; using http", {
      sessionTransport: "websocket",
      failures: owner.streamFailures,
    })
    yield* emit(owner, "fallback", { reason: "stream_failures" })
  })

  const open = Effect.fn("WebSocketPool.open")(function* (owner: State, handshake: Handshake, affinity: string) {
    return yield* Effect.uninterruptibleMask((restore) =>
      Effect.gen(function* () {
        const channel = yield* restore(
          connector.connect(owner.session, handshake).pipe(
            Effect.timeoutOrElse({
              duration: settings.connectTimeout ?? 15_000,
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
          return yield* ownerClosed("Session WebSocket owner closed while connecting", "connect")
        }
        const socket: Connection = { affinity, channel, openedAt: yield* Clock.currentTimeMillis, closing: false }
        owner.socket = socket
        socket.reader = yield* channel.receive.pipe(
          Stream.runForEach((message) => {
            const active = socket.active
            if (!active)
              return Effect.fail(
                transportError("WebSocket data arrived without an active exchange", {
                  url: handshake.url,
                  operation: "read",
                  code: "idle-data",
                  phase: "receive",
                }),
              )
            active.delivery = "provider-observed"
            return Effect.sync(() => Queue.offerUnsafe(active.queue, message))
          }),
          Effect.catch((error) => {
            if (socket.closing) return Effect.void
            const transport = error.reason._tag === "Transport" ? error.reason : undefined
            return poison(
              owner,
              socket,
              annotate(error, {
                phase: transport?.phase === "close" ? "close" : "receive",
                delivery:
                  socket.active && socket.active.delivery !== "send-attempted"
                    ? "accepted"
                    : transport?.code === "1009"
                      ? "rejected"
                      : "ambiguous",
              }),
            )
          }),
          // Readers outlive the call that opened their socket, so they must not hang under its span.
          Effect.updateContext((context: Context.Context<never>) => Context.omit(Tracer.ParentSpan)(context)),
          Effect.forkIn(scope, { startImmediately: true }),
        )
        yield* Effect.logDebug("session websocket connected", { sessionTransport: "websocket", phase: "connect" })
        yield* emit(owner, "connect")
        return socket
      }),
    )
  })

  const fallback = (exchange: WebSocketChannelExchange) => ({ frames: exchange.fallback(), complete: Effect.void })

  const start = Effect.fn("WebSocketPool.start")(function* (
    owner: State,
    input: WebSocketChannelExchange,
    options: Options,
  ) {
    if (owner.closed) return yield* ownerClosed("Session WebSocket owner is closed", "queue")
    if (owner.httpFallback) return fallback(input)
    const selected = settings.onHandshake
      ? yield* settings.onHandshake({
          session: owner.session,
          request: input.request,
          url: input.connect.url,
          headers: { ...input.connect.headers },
        })
      : undefined
    const exchange: WebSocketChannelExchange = selected
      ? { ...input, connect: { ...input.connect, url: selected.url, headers: Headers.fromInput(selected.headers) } }
      : input
    const handshake = { url: exchange.connect.url, headers: { ...exchange.connect.headers } }
    const affinity = `${handshake.url}:${JSON.stringify(Object.entries(handshake.headers).sort(([a], [b]) => a.localeCompare(b)))}`
    const current = owner.socket
    const rotateAfter = settings.rotateAfter ?? exchange.connect.rotateAfterMs ?? 55 * 60 * 1000
    const rotation = !current
      ? undefined
      : current.affinity !== affinity
        ? "affinity"
        : (yield* Clock.currentTimeMillis) - current.openedAt >= rotateAfter
          ? "age"
          : undefined
    if (current && rotation) {
      yield* Effect.logDebug("session websocket rotating", {
        sessionTransport: "websocket",
        phase: "connect",
        reason: rotation,
      })
      yield* emit(owner, "rotation", { reason: rotation })
      yield* emit(owner, "reconnect")
      yield* closeSocket(owner, current)
    }
    if (owner.socket) {
      yield* Effect.logDebug("session websocket reused", { sessionTransport: "websocket", phase: "connect" })
      yield* emit(owner, "reuse")
    }
    const socket =
      owner.socket ??
      (yield* open(owner, handshake, affinity).pipe(
        Effect.catch((error) => {
          if (error.reason._tag === "Transport" && error.reason.code === "owner-closed") return Effect.fail(error)
          if (fallbackMode === "never") return Effect.fail(annotate(error, { phase: "connect", delivery: "not-sent" }))
          // A sticky session stays on HTTP after any connect failure: a network that refuses the upgrade would
          // otherwise charge every step for a failed connect.
          if (fallbackMode === "sticky") owner.httpFallback = true
          return Effect.logWarning("session websocket connect failed; using http", {
            sessionTransport: "websocket",
            phase: "connect",
            delivery: "not-sent",
            code: error.reason._tag === "Transport" ? error.reason.code : error.reason._tag,
          }).pipe(
            Effect.andThen(emit(owner, "connect_failure")),
            Effect.andThen(emit(owner, "fallback")),
            Effect.as(undefined),
          )
        }),
      ))
    if (!socket) return fallback(exchange)

    if (socket.pending) socket.pending = socket.checkpoint = undefined
    const create = yield* exchange.driver.create(socket.checkpoint).pipe(
      Effect.tapError(() => closeSocket(owner, socket)),
      Effect.onInterrupt(() => closeSocket(owner, socket)),
    )
    if (create.mode === "full") socket.checkpoint = undefined
    const message = settings.onSend
      ? yield* settings
          .onSend({ session: owner.session, request: exchange.request, frame: create.message })
          .pipe(Effect.onInterrupt(() => closeSocket(owner, socket)))
      : create.message
    yield* Effect.logDebug("session websocket sending", {
      sessionTransport: "websocket",
      phase: "send",
      mode: create.mode,
    })
    const active: Active = { queue: yield* Queue.unbounded<string, AIError>(), delivery: "send-attempted" }
    socket.active = active
    const sent = yield* socket.channel.send(message).pipe(
      Effect.withSpan("WebSocketPool.send"),
      Effect.onInterrupt(() => closeSocket(owner, socket)),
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
      yield* closeSocket(owner, socket)
      if (notSent && fallbackMode === "never") return yield* failure
      if (notSent) {
        yield* emit(owner, "fallback")
        return fallback(exchange)
      }
      yield* emit(owner, "ambiguous_delivery")
      yield* streamFailure(owner)
      return yield* annotate(failure, { phase: "send", delivery: "ambiguous" })
    }
    yield* emit(owner, "send")

    let terminal: ChannelObservation | undefined
    const token = {}
    // The request's chunk timeout; reasoning models can stream nothing for several minutes while still working.
    const idleTimeout = options.idleTimeout ?? timeoutConfig(exchange.request?.http?.timeout).chunk ?? 30 * 60 * 1000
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
      Stream.mapEffect(
        (frame) =>
          settings.onReceive?.({ session: owner.session, request: exchange.request, frame }) ?? Effect.succeed(frame),
      ),
      Stream.mapEffect((frame) => exchange.driver.observe(create, frame)),
      Stream.tap((observation) =>
        Effect.sync(() => {
          if (observation.type === "frame") return
          terminal = observation
          active.delivery = "terminal"
          const staged = observation.type === "completed" ? observation.checkpoint : undefined
          if (staged) socket.pending = { token, checkpoint: staged }
          else socket.checkpoint = undefined
        }),
      ),
      Stream.takeUntil((observation) => observation.type !== "frame"),
      Stream.mapEffect((observation) =>
        "frame" in observation ? Effect.succeed(observation.frame) : Effect.fail(observation.error),
      ),
      Stream.ensuring(
        Effect.gen(function* () {
          if (socket.active === active) socket.active = undefined
          const pending = yield* Queue.size(active.queue)
          yield* Queue.shutdown(active.queue)
          if (terminal && pending === 0) {
            owner.streamFailures = 0
            yield* emit(owner, "terminal", { type: terminal.type })
            if (terminal.type === "rejected") yield* emit(owner, "rejection", { recovery: terminal.recovery })
            // The Codex backend stops serving a connection after any error frame: the next request is never answered
            // and the socket dies with 1006. Drop the socket after every error so retries never race that.
            if (terminal.type !== "completed" && terminal.type !== "incomplete") yield* closeSocket(owner, socket)
            return
          }
          yield* emit(owner, "cancellation")
          socket.checkpoint = socket.pending = undefined
          yield* poison(
            owner,
            socket,
            terminal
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
                }),
          )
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
            Effect.andThen(emit(owner, "fallback", { reason: "message_too_large" })),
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

  const bind = (options: Options): WebSocketChannelExecutor => ({
    execute: (exchange) => {
      const existing = states.get(options.session)
      const owner = existing ?? {
        session: options.session,
        lock: Semaphore.makeUnsafe(1),
        closed: false,
        httpFallback: false,
        streamFailures: 0,
      }
      if (!existing) states.set(options.session, owner)
      let execution: WebSocketChannelExecution | undefined
      return Effect.succeed({
        get http() {
          return execution?.http
        },
        frames: Stream.unwrap(
          Effect.acquireRelease(owner.lock.take(1), () => owner.lock.release(1), { interruptible: true }).pipe(
            Effect.andThen(start(owner, exchange, options)),
            Effect.tap((started) => Effect.sync(() => (execution = started))),
            Effect.map((started) => started.frames),
          ),
        ),
        complete: Effect.suspend(() => execution?.complete ?? Effect.void),
      })
    },
  })

  const closeOwners = (owners: ReadonlyArray<State>) =>
    Effect.forEach(
      owners,
      (owner) => {
        states.delete(owner.session)
        owner.closed = true
        return owner.socket ? closeSocket(owner, owner.socket) : Effect.void
      },
      { discard: true },
    )
  const closeAll = Effect.suspend(() => closeOwners(Array.from(states.values())))
  yield* Effect.addFinalizer(() => closeAll)
  const pool: Pool = {
    close: (session) =>
      Effect.suspend(() => closeOwners(Array.from(states.values()).filter((s) => s.session === session))),
    closeAll,
    [executorKey]: bind,
  }
  return pool
})

// Bun and Node take handshake headers as the second argument; browsers cannot send them.
const fromConstructor = (constructor: Option.Option<Socket.WebSocketConstructor["Service"]>): Connector => ({
  connect: (_session, handshake) =>
    WebSocketTransport.open({ url: handshake.url, headers: Headers.fromInput(handshake.headers) }).pipe(
      Effect.provideService(
        Socket.WebSocketConstructor,
        Option.getOrElse(
          constructor,
          // oxlint-disable-next-line typescript-eslint/no-unsafe-type-assertion -- Bun and Node extend the browser constructor with handshake options.
          () => (url, options) => new globalThis.WebSocket(url, options as never),
        ),
      ),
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

const transportError = (
  message: string,
  input: Pick<TransportError, "operation" | "url" | "code" | "phase" | "delivery">,
) => new AIError({ reason: new TransportError({ message, transport: "websocket", ...input }) })

const ownerClosed = (message: string, phase: "connect" | "queue") =>
  transportError(message, { operation: "request", code: "owner-closed", phase, delivery: "not-sent" })

const annotate = (error: AIError, input: Pick<TransportError, "phase" | "delivery">) =>
  error.reason._tag !== "Transport"
    ? error
    : new AIError({
        reason: new TransportError({ ...error.reason, message: error.message, cause: error.reason.cause, ...input }),
      })
