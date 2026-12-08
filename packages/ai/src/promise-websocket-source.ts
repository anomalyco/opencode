export * as WebSocketSource from "./promise-websocket-source.js"

import { Effect, Scope, Stream } from "effect"
import { WebSocketPool } from "./route/transport/websocket-pool.js"
import { AIError, TransportError, type TransportOperation } from "./schema/index.js"

/** One open socket: send text frames, receive text frames, close it. */
export interface Channel {
  readonly send: (frame: string) => void | Promise<void>
  /** Every frame the socket receives, in order. Ends or throws when the socket closes. */
  readonly receive: AsyncIterable<string>
  readonly close: () => void | Promise<void>
}

/** Opens channels. A pool calls it when a session needs a new socket. */
export interface Connector {
  readonly connect: (session: string, handshake: WebSocketPool.Handshake) => Channel | Promise<Channel>
}

export interface Hooks {
  /** Runs before a connection is chosen; the result selects the socket, so changed headers open a new one. */
  readonly onHandshake?: (
    input: WebSocketPool.Handshake & { readonly session: string },
  ) => WebSocketPool.Handshake | Promise<WebSocketPool.Handshake>
  /** Sees each outbound `response.create` frame and returns the frame to send. */
  readonly onSend?: (input: { readonly session: string; readonly frame: string }) => string | Promise<string>
  /** Sees each inbound frame before it is decoded and returns the frame to decode. */
  readonly onReceive?: (input: { readonly session: string; readonly frame: string }) => string | Promise<string>
}

export interface Settings extends Hooks {
  /** Opens sockets; defaults to the global `WebSocket`. */
  readonly connector?: Connector
  /** Milliseconds to open a socket before falling back; 15 seconds by default. */
  readonly connectTimeout?: number
  /** Milliseconds without a frame before a request fails; 30 minutes by default, `false` for no limit. */
  readonly idleTimeout?: number | false
  /** Milliseconds after which a socket is replaced before the next send; defaults to the provider's (55 minutes). */
  readonly rotateAfter?: number
  /** `"sticky"` by default. */
  readonly fallback?: WebSocketPool.Fallback
  readonly onEvent?: (event: WebSocketPool.Event) => void
}

/** Per-call WebSocket options: the session whose socket carries the call. Hooks run inside the pool's. */
export interface Options extends Hooks {
  readonly session: string
  /** Overrides the pool's `idleTimeout` for this call. */
  readonly idleTimeout?: number | false
}

export interface Pool {
  /** Closes the session's socket and forgets its state, HTTP fallback included. */
  readonly close: (session: string) => Promise<void>
  /** Closes every session. The pool stays usable. */
  readonly closeAll: () => Promise<void>
  readonly [poolKey]: WebSocketPool.Pool
}

export const poolKey = Symbol.for("@opencode/ai/WebSocket.pool")

export const makePool = (settings: Settings = {}): Pool => {
  const pool = Effect.runSync(
    WebSocketPool.make({
      ...hooks(settings),
      connector: settings.connector === undefined ? undefined : connector(settings.connector),
      connectTimeout: settings.connectTimeout,
      idleTimeout: settings.idleTimeout,
      rotateAfter: settings.rotateAfter,
      fallback: settings.fallback,
      onEvent: settings.onEvent === undefined ? undefined : (event) => Effect.sync(() => settings.onEvent?.(event)),
    }).pipe(Scope.provide(Scope.makeUnsafe())),
  )
  return {
    close: (session) => Effect.runPromise(pool.close(session)),
    closeAll: () => Effect.runPromise(pool.closeAll),
    [poolKey]: pool,
  }
}

export const source = (value: Pool | Connector): WebSocketPool.Source =>
  poolKey in value ? value[poolKey] : connector(value)

export const options = (value: Options | undefined): WebSocketPool.Options | undefined =>
  value === undefined ? undefined : { ...hooks(value), session: value.session, idleTimeout: value.idleTimeout }

const hooks = (value: Hooks): WebSocketPool.Hooks => {
  const onHandshake = value.onHandshake
  const onSend = value.onSend
  const onReceive = value.onReceive
  return {
    onHandshake: onHandshake && ((input) => Effect.promise(async () => onHandshake(input))),
    onSend: onSend && ((input) => Effect.promise(async () => onSend(input))),
    onReceive: onReceive && ((input) => Effect.promise(async () => onReceive(input))),
  }
}

const connector = (value: Connector): WebSocketPool.Connector => ({
  connect: (session, handshake) =>
    Effect.tryPromise({
      try: async () => value.connect(session, handshake),
      catch: (cause) =>
        failure(cause, "Failed to open WebSocket", {
          url: handshake.url,
          operation: "request",
          phase: "connect",
          delivery: "not-sent",
        }),
    }).pipe(
      Effect.map((channel) => ({
        send: (frame: string) =>
          Effect.tryPromise({
            try: async () => channel.send(frame),
            catch: (cause) =>
              failure(cause, "Failed to send WebSocket message", {
                url: handshake.url,
                operation: "write",
                phase: "send",
                delivery: "not-sent",
              }),
          }),
        receive: Stream.fromAsyncIterable(channel.receive, (cause) =>
          failure(cause, "WebSocket error", { url: handshake.url, operation: "read", phase: "receive" }),
        ).pipe(
          Stream.concat(
            Stream.fail(
              new AIError({
                reason: new TransportError({
                  message: "WebSocket closed",
                  transport: "websocket",
                  url: handshake.url,
                  operation: "read",
                  code: "close",
                  phase: "close",
                }),
              }),
            ),
          ),
        ),
        close: Effect.promise(async () => channel.close()).pipe(Effect.ignore),
      })),
    ),
})

// A thrown `AIError` keeps its own classification, such as a close code; anything else becomes a transport error.
const failure = (
  cause: unknown,
  message: string,
  input: {
    readonly url: string
    readonly operation: TransportOperation
    readonly phase: TransportError["phase"]
    readonly delivery?: TransportError["delivery"]
  },
) =>
  cause instanceof AIError
    ? cause
    : new AIError({
        reason: new TransportError({
          message: cause instanceof Error ? `${message}: ${cause.message}` : message,
          cause,
          transport: "websocket",
          ...input,
        }),
      })
