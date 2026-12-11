export * as WebSocketPool from "./websocket-pool.js"

import { Cause, Clock, Context, Duration, Effect, Fiber, Option, Queue, Scope, Semaphore, Stream, Tracer } from "effect"
import { Headers } from "effect/http"
import { Socket } from "effect/socket"
import { AIError, withContext, decodeTimeout, parseTimeouts, timeoutConfig } from "../../schema/index.js"
import { retryAfterMs } from "../executor.js"
import type { LLMRequest } from "../../schema/index.js"
import type {
  ChannelCheckpoint,
  ChannelObservation,
  WebSocketChannelExchange,
  WebSocketChannelExecution,
  WebSocketChannelExecutor,
} from "./websocket-channel.js"
import {
  annotateTransportError,
  transportError,
  WebSocketTransport,
  type Channel,
  type Connector,
  type Handshake,
} from "./websocket.js"

export type { Channel, Connector, Handshake } from "./websocket.js"

/**
 * `"sticky"` keeps a failed session on HTTP for a cooldown (for good when the server refuses the upgrade or a request
 * is too large for a socket), `"request"` falls back once, `"never"` fails.
 */
export type Fallback = "sticky" | "request" | "never"

export type EventType =
  | "connect"
  | "connect-failure"
  | "reuse"
  | "rotation"
  | "reconnect"
  | "send"
  | "terminal"
  | "rejection"
  | "cancellation"
  | "ambiguous-delivery"
  | "protocol-failure"
  | "fallback"
  | "close"

export interface Event {
  readonly type: EventType
  readonly session: string
  readonly attributes: Readonly<Record<string, string>>
}

/**
 * Pool settings. The Effect API takes any `Duration.Input` for a time, where a number is milliseconds; the Promise API
 * takes milliseconds.
 */
export interface Settings<Time = Duration.Input, Request = LLMRequest> {
  /** Defaults to the `WebSocketConstructor` in context, else the global `WebSocket`. */
  readonly connector?: Connector
  /** 15 seconds by default. */
  readonly connectTimeout?: Time
  /** How long a socket serves before it is replaced; defaults to the provider's (55 minutes). */
  readonly rotateAfter?: Time
  readonly fallback?: Fallback
  /** How long a session's socket may stay unused between calls before it closes; off by default. */
  readonly closeIdleAfter?: Time
  readonly onEvent?: (event: Event) => Effect.Effect<void>
  /** Its result selects the socket, so changed headers open a new one. */
  readonly onHandshake?: (input: Handshake & Served<Request>) => Effect.Effect<Handshake>
  readonly onSend?: (input: Served<Request> & { readonly frame: string }) => Effect.Effect<string>
  readonly onReceive?: (input: Served<Request> & { readonly frame: string }) => Effect.Effect<string>
}

/** A hook's session, and the request with its model's options merged (set by every built-in API). */
export type Served<Request = LLMRequest> = { readonly session: string; readonly request?: Request }

/** A call's socket session. Times are like `Settings`'. */
export interface Options<Time = Duration.Input> {
  readonly session: string
  /** `false` for none; defaults to the request's chunk timeout, else 30 minutes. */
  readonly idleTimeout?: Time | false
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

const CONNECT_TIMEOUT = Duration.seconds(15)
const ROTATE_AFTER = Duration.minutes(55)
const IDLE_TIMEOUT = Duration.minutes(30)

/** Consecutive exchanges lost to the socket before a sticky session moves to HTTP. */
const MAX_STREAM_FAILURES = 5
/** How long a sticky session stays on HTTP before trying a socket again, unless the server's `Retry-After` is longer. */
const FALLBACK_COOLDOWN = Duration.minutes(5)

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
  /** Calls waiting for `lock`. */
  users: number
  /** When a session on HTTP tries a socket again; `Infinity` keeps it on HTTP. */
  retryAt?: number
  streamFailures: number
  socket?: Connection
  idle?: Fiber.Fiber<void>
}

export const executor = (source: Source, options: Options): WebSocketChannelExecutor =>
  executorKey in source
    ? source[executorKey](options)
    : WebSocketTransport.makeDirect((handshake) => source.connect(options.session, handshake), {
        idleTimeout: options.idleTimeout,
      })

/** A pool of one socket per session, closed when the scope closes. */
export const make = Effect.fn("WebSocketPool.make")(function* (settings: Settings = {}) {
  const scope = yield* Scope.Scope
  const connector = settings.connector ?? fromConstructor(yield* Effect.serviceOption(Socket.WebSocketConstructor))
  const fallbackMode = settings.fallback ?? "sticky"
  const connectTimeout = decodeTimeout(settings.connectTimeout, CONNECT_TIMEOUT)
  const rotateAfter = settings.rotateAfter === undefined ? undefined : decodeTimeout(settings.rotateAfter, ROTATE_AFTER)
  const states = new Map<string, State>()
  const emit = (owner: State, type: EventType, attributes: Record<string, string> = {}) =>
    settings.onEvent ? settings.onEvent({ type, session: owner.session, attributes }) : Effect.void

  // Takes the socket out of service: fails its exchange with `error` (a poisoned socket) or a close error, stops its
  // reader unless called from it, and closes it.
  const retire = Effect.fn("WebSocketPool.retire")(function* (owner: State, socket: Connection, error?: AIError) {
    if (owner.socket === socket) owner.socket = undefined
    if (socket.closing) return
    socket.closing = true
    const active = socket.active
    if (error)
      yield* Effect.logDebug("session websocket poisoned", {
        sessionTransport: "websocket",
        code: error.reason._tag === "Network" ? error.reason.code : error.reason._tag,
        active: active !== undefined,
      })
    if (active)
      Queue.failCauseUnsafe(
        active.queue,
        Cause.fail(
          error ??
            transportError("Session WebSocket closed", {
              operation: "read",
              code: "close",
              phase: "close",
              delivery: active.delivery === "send-attempted" ? "ambiguous" : "accepted",
            }),
        ),
      )
    if (error && active) yield* streamFailure(owner)
    yield* emit(owner, error ? "protocol-failure" : "close")
    if (socket.reader && socket.reader.id !== (yield* Effect.fiberId)) yield* Fiber.interrupt(socket.reader)
    yield* socket.channel.close
  })

  const useHttp = Effect.fnUntraced(function* (owner: State, retryAfterMs = 0) {
    owner.retryAt = (yield* Clock.currentTimeMillis) + Math.max(Duration.toMillis(FALLBACK_COOLDOWN), retryAfterMs)
    owner.streamFailures = 0
  })

  // A socket that keeps dying mid-exchange costs a retry every step; after enough consecutive losses a sticky
  // session moves to HTTP.
  const streamFailure = Effect.fn("WebSocketPool.streamFailure")(function* (owner: State) {
    owner.streamFailures++
    if (owner.streamFailures < MAX_STREAM_FAILURES || fallbackMode !== "sticky") return
    yield* Effect.logWarning("session websocket failed repeatedly; using http", {
      sessionTransport: "websocket",
      failures: owner.streamFailures,
    })
    yield* useHttp(owner)
    yield* emit(owner, "fallback", { reason: "stream-failures" })
  })

  const open = Effect.fn("WebSocketPool.open")(function* (owner: State, handshake: Handshake, affinity: string) {
    return yield* Effect.uninterruptibleMask((restore) =>
      Effect.gen(function* () {
        const channel = yield* restore(
          connector.connect(owner.session, handshake).pipe(
            Effect.timeoutOrElse({
              duration: connectTimeout,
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
                readError("WebSocket data arrived without an active exchange", "idle-data", handshake.url),
              )
            active.delivery = "provider-observed"
            if (typeof message !== "string")
              return Effect.fail(readError("Unsupported binary WebSocket frame", "message", handshake.url))
            return Effect.sync(() => Queue.offerUnsafe(active.queue, message))
          }),
          Effect.catch((error) => {
            if (socket.closing) return Effect.void
            const transport = error.reason._tag === "Network" ? error.reason : undefined
            return retire(
              owner,
              socket,
              annotateTransportError(error, {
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

  // Runs with the session's lock held, as the call that last used the socket ends, so the next call cancels it first.
  // The session is then forgotten unless a call is waiting for it. A session with a live socket has no HTTP fallback or
  // stream failures to keep: both retire its socket.
  const closeWhenIdle = (owner: State) =>
    Effect.suspend(() => {
      const socket = owner.socket
      if (settings.closeIdleAfter === undefined || !socket) return Effect.void
      return Effect.sleep(settings.closeIdleAfter).pipe(
        Effect.andThen(
          owner.lock.withPermits(1)(
            Effect.suspend(() =>
              owner.socket === socket && !socket.active
                ? retire(owner, socket).pipe(
                    Effect.andThen(
                      Effect.sync(() => {
                        if (owner.users === 0 && states.get(owner.session) === owner) states.delete(owner.session)
                      }),
                    ),
                  )
                : Effect.void,
            ).pipe(Effect.uninterruptible),
          ),
        ),
        Effect.updateContext((context: Context.Context<never>) => Context.omit(Tracer.ParentSpan)(context)),
        // Started at once so the wait counts from the end of the call, not from when the fiber first runs.
        Effect.forkIn(scope, { startImmediately: true }),
        Effect.map((fiber) => void (owner.idle = fiber)),
      )
    })
  const cancelIdle = (owner: State) =>
    Effect.suspend(() => {
      const idle = owner.idle
      owner.idle = undefined
      return idle ? Fiber.interrupt(idle) : Effect.void
    })

  const fallback = (exchange: WebSocketChannelExchange) => ({ frames: exchange.fallback(), complete: Effect.void })

  const start = Effect.fn("WebSocketPool.start")(function* (
    owner: State,
    input: WebSocketChannelExchange,
    idleLimit: Duration.Duration | undefined,
  ) {
    if (owner.closed) return yield* ownerClosed("Session WebSocket owner is closed", "queue")
    if (owner.retryAt !== undefined) {
      if ((yield* Clock.currentTimeMillis) < owner.retryAt) return fallback(input)
      owner.retryAt = undefined
      yield* Effect.logDebug("session websocket retrying after http fallback", { sessionTransport: "websocket" })
    }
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
    const requestTimeout = exchange.request?.http?.timeout
    const parsedTimeouts = yield* Option.match(parseTimeouts(requestTimeout), {
      onNone: () =>
        Effect.fail(
          new AIError({
            reason: new AIError.InvalidRequest({ message: "http.timeout is not a valid timeout" }),
          }),
        ),
      onSome: Effect.succeed,
    })
    const handshake = { url: exchange.connect.url, headers: { ...exchange.connect.headers } }
    const affinity = `${handshake.url}:${JSON.stringify(Object.entries(handshake.headers).sort(([a], [b]) => a.localeCompare(b)))}`
    const current = owner.socket
    const rotateAge = rotateAfter ?? decodeTimeout(exchange.connect.rotateAfterMs, ROTATE_AFTER)
    const rotation = !current
      ? undefined
      : current.affinity !== affinity
        ? "affinity"
        : (yield* Clock.currentTimeMillis) - current.openedAt >= Duration.toMillis(rotateAge)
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
      yield* retire(owner, current)
    }
    if (owner.socket) {
      yield* Effect.logDebug("session websocket reused", { sessionTransport: "websocket", phase: "connect" })
      yield* emit(owner, "reuse")
    }
    const socket =
      owner.socket ??
      (yield* open(owner, handshake, affinity).pipe(
        Effect.catch((error) => {
          if (error.reason._tag === "Network" && error.reason.code === "owner-closed") return Effect.fail(error)
          if (fallbackMode === "never")
            return Effect.fail(annotateTransportError(error, { phase: "connect", delivery: "not-sent" }))
          // A sticky session waits out a cooldown on HTTP so a failing network doesn't charge every step for a
          // failed connect. A refused upgrade will be refused again, so it stays on HTTP.
          const sticky =
            fallbackMode !== "sticky"
              ? Effect.void
              : error.reason.http?.status === 426
                ? Effect.sync(() => void (owner.retryAt = Infinity))
                : useHttp(owner, error.reason.http ? retryAfterMs(error.reason.http.headers) : undefined)
          return sticky.pipe(
            Effect.andThen(
              Effect.logWarning("session websocket connect failed; using http", {
                sessionTransport: "websocket",
                phase: "connect",
                delivery: "not-sent",
                code: error.reason._tag === "Network" ? error.reason.code : error.reason._tag,
              }),
            ),
            Effect.andThen(emit(owner, "connect-failure")),
            Effect.andThen(emit(owner, "fallback")),
            Effect.as(undefined),
          )
        }),
      ))
    if (!socket) return fallback(exchange)

    if (socket.pending) socket.pending = socket.checkpoint = undefined
    const create = yield* exchange.driver.create(socket.checkpoint).pipe(
      Effect.tapError(() => retire(owner, socket)),
      Effect.onInterrupt(() => retire(owner, socket)),
    )
    if (create.mode === "full") socket.checkpoint = undefined
    const message = settings.onSend
      ? yield* settings
          .onSend({ session: owner.session, request: exchange.request, frame: create.message })
          .pipe(Effect.onInterrupt(() => retire(owner, socket)))
      : create.message
    yield* Effect.logDebug("session websocket sending", {
      sessionTransport: "websocket",
      phase: "send",
      mode: create.mode,
    })
    const active: Active = { queue: yield* Queue.unbounded<string, AIError>(), delivery: "send-attempted" }
    socket.active = active
    let terminal: ChannelObservation | undefined
    let settled = false
    const token = {}
    // Runs when the frames end, or when the call stops before reading them, so the socket is never left half-used.
    const settle = Effect.suspend(() => {
      if (settled) return Effect.void
      settled = true
      return Effect.gen(function* () {
        if (socket.active === active) socket.active = undefined
        const pending = yield* Queue.size(active.queue)
        yield* Queue.shutdown(active.queue)
        if (terminal && pending === 0) {
          owner.streamFailures = 0
          yield* emit(owner, "terminal", { type: terminal.type })
          if (terminal.type === "rejected") yield* emit(owner, "rejection", { recovery: terminal.recovery })
          // The Codex backend stops serving a connection after any error frame: the next request is never answered
          // and the socket dies with 1006. Drop the socket after every error so retries never race that.
          if (terminal.type !== "completed" && terminal.type !== "incomplete") yield* retire(owner, socket)
          return
        }
        yield* emit(owner, "cancellation")
        socket.checkpoint = socket.pending = undefined
        yield* retire(
          owner,
          socket,
          terminal
            ? readError(
                "WebSocket data arrived after the terminal event",
                "idle-data",
                exchange.connect.url,
                "accepted",
              )
            : readError(
                "Session WebSocket exchange did not reach a terminal event",
                "incomplete",
                exchange.connect.url,
                active.delivery === "provider-observed" ? "accepted" : "ambiguous",
              ),
        )
      })
    })
    const sent = yield* socket.channel.send(message).pipe(
      Effect.withSpan("WebSocketPool.send"),
      Effect.onInterrupt(() => retire(owner, socket)),
      Effect.result,
    )
    if (sent._tag === "Failure") {
      const failure = new AIError({
        reason: withContext(sent.failure.reason, { http: sent.failure.reason.http ?? socket.channel.http }),
      })
      const notSent = failure.reason._tag === "Network" && failure.reason.delivery === "not-sent"
      yield* retire(owner, socket)
      if (notSent && fallbackMode === "never") return yield* failure
      if (notSent) {
        yield* emit(owner, "fallback")
        return fallback(exchange)
      }
      yield* emit(owner, "ambiguous-delivery")
      yield* streamFailure(owner)
      return yield* annotateTransportError(failure, { phase: "send", delivery: "ambiguous" })
    }
    yield* Effect.addFinalizer(() => settle)
    yield* emit(owner, "send")

    // The request's chunk timeout; reasoning models can stream nothing for several minutes while still working.
    const idleTimeout =
      idleLimit ?? (timeoutConfig(requestTimeout).chunk === undefined ? IDLE_TIMEOUT : parsedTimeouts.chunk)
    const frames = Stream.fromQueue(active.queue).pipe(
      Stream.timeoutOrElse({
        duration: idleTimeout,
        orElse: () =>
          Stream.fail(
            readError(
              "Timed out waiting for WebSocket data",
              "idle-timeout",
              exchange.connect.url,
              active.delivery === "provider-observed" ? "accepted" : "ambiguous",
            ),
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
      Stream.ensuring(settle),
      Stream.catch((error) => {
        if (
          fallbackMode === "never" ||
          error.reason._tag !== "Network" ||
          error.reason.code !== "1009" ||
          error.reason.delivery !== "rejected"
        )
          return Stream.fail(error)
        // Retrying the socket would send the same oversized request again.
        if (fallbackMode === "sticky") owner.retryAt = Infinity
        return Stream.unwrap(
          Effect.logWarning("session websocket request too large; using http", {
            sessionTransport: "websocket",
            phase: "close",
            delivery: "rejected",
            code: error.reason.code,
          }).pipe(
            Effect.andThen(emit(owner, "fallback", { reason: "message-too-large" })),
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
    const idleLimit = options.idleTimeout === undefined ? undefined : decodeTimeout(options.idleTimeout, IDLE_TIMEOUT)
    return {
      execute: (exchange) => {
        let execution: WebSocketChannelExecution | undefined
        return Effect.succeed({
          get http() {
            return execution?.http
          },
          frames: Stream.unwrap(
            Effect.suspend(() => {
              const existing = states.get(options.session)
              const owner = existing ?? {
                session: options.session,
                lock: Semaphore.makeUnsafe(1),
                closed: false,
                users: 0,
                streamFailures: 0,
              }
              if (!existing) states.set(options.session, owner)
              owner.users++
              return Effect.acquireRelease(
                owner.lock.take(1),
                () => closeWhenIdle(owner).pipe(Effect.andThen(owner.lock.release(1))),
                { interruptible: true },
              ).pipe(
                Effect.ensuring(Effect.sync(() => owner.users--)),
                Effect.andThen(cancelIdle(owner)),
                Effect.andThen(start(owner, exchange, idleLimit)),
                Effect.tap((started) => Effect.sync(() => (execution = started))),
                Effect.map((started) => started.frames),
              )
            }),
          ),
          complete: Effect.suspend(() => execution?.complete ?? Effect.void),
        })
      },
    }
  }

  const closeOwners = (owners: ReadonlyArray<State>) =>
    Effect.forEach(
      owners,
      (owner) => {
        states.delete(owner.session)
        owner.closed = true
        return cancelIdle(owner).pipe(Effect.andThen(owner.socket ? retire(owner, owner.socket) : Effect.void))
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
    WebSocketTransport.open(handshake).pipe(
      Effect.provideService(
        Socket.WebSocketConstructor,
        Option.getOrElse(
          constructor,
          // oxlint-disable-next-line typescript-eslint/no-unsafe-type-assertion -- Bun and Node extend the browser constructor with handshake options.
          () => (url, options) => new globalThis.WebSocket(url, options as never),
        ),
      ),
    ),
})

const readError = (message: string, code: string, url: string, delivery?: AIError.Network["delivery"]) =>
  transportError(message, { url, operation: "read", code, phase: "receive", delivery })

const ownerClosed = (message: string, phase: "connect" | "queue") =>
  transportError(message, { operation: "request", code: "owner-closed", phase, delivery: "not-sent" })
