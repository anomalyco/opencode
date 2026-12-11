export * as WebSocketSource from "./promise-websocket-source.js"

import { Effect, Scope, Stream } from "effect"
import { WebSocketPool } from "./route/transport/websocket-pool.js"
import { AIError, type HttpOptionTypes, type LLMRequest } from "./schema/index.js"

type PromiseLLMRequest = Omit<LLMRequest, "http"> & { readonly http?: HttpOptionTypes<number>["request"] }

/** One open socket. `receive` ends or throws when the socket closes. */
export interface Channel {
  readonly send: (frame: string) => void | Promise<void>
  readonly receive: AsyncIterable<string | Uint8Array>
  readonly close: () => void | Promise<void>
}

export interface Connector {
  readonly connect: (session: string, handshake: WebSocketPool.Handshake) => Channel | Promise<Channel>
}

type Hook = "onEvent" | "onHandshake" | "onSend" | "onReceive"
type Promised<F> = F extends (input: infer I) => Effect.Effect<infer A> ? (input: I) => A | Promise<A> : never

/** `WebSocketPool.Settings` with times in milliseconds and hooks that return values or Promises. */
export type Settings = Omit<WebSocketPool.Settings<number, PromiseLLMRequest>, Hook | "connector"> & {
  readonly connector?: Connector
} & { readonly [K in Hook]?: Promised<NonNullable<WebSocketPool.Settings<number, PromiseLLMRequest>[K]>> }

/** `WebSocketPool.Options` with `idleTimeout` in milliseconds. */
export type Options = WebSocketPool.Options<number>

export interface Pool {
  readonly close: (session: string) => Promise<void>
  readonly closeAll: () => Promise<void>
  /** The pool behind it, opaque so the Promise API names no Effect types. */
  readonly [poolKey]: unknown
}

export const poolKey = Symbol.for("@opencode/ai/WebSocket.pool")

export const makePool = (settings: Settings = {}): Pool => {
  const pool = Effect.runSync(
    WebSocketPool.make({
      ...settings,
      connector: settings.connector && connector(settings.connector),
      onEvent: lift(settings.onEvent),
      onHandshake: lift(settings.onHandshake) as WebSocketPool.Settings<number>["onHandshake"],
      onSend: lift(settings.onSend) as WebSocketPool.Settings<number>["onSend"],
      onReceive: lift(settings.onReceive) as WebSocketPool.Settings<number>["onReceive"],
    }).pipe(Scope.provide(Scope.makeUnsafe())),
  )
  return {
    close: (session) => Effect.runPromise(pool.close(session)),
    closeAll: () => Effect.runPromise(pool.closeAll),
    [poolKey]: pool,
  }
}

export const source = (value: Pool | Connector): WebSocketPool.Source =>
  // Only `makePool` sets `poolKey`, to its `WebSocketPool.Pool`.
  poolKey in value ? (value[poolKey] as WebSocketPool.Pool) : connector(value)

const lift = <I, A>(hook: ((input: I) => A | Promise<A>) | undefined) =>
  hook && ((input: I) => Effect.promise(async () => hook(input)))

const connector = (value: Connector): WebSocketPool.Connector => ({
  connect: (session, handshake) => {
    // A thrown `AIError` keeps its classification, such as a close code; anything else becomes a transport error.
    const failure =
      (operation: "request" | "write" | "read", phase: "connect" | "send" | "receive" | "close") => (cause: unknown) =>
        cause instanceof AIError
          ? cause
          : new AIError({
              reason: new AIError.Network({
                message: cause instanceof Error ? cause.message : `WebSocket ${phase} failed`,
                cause,
                transport: "websocket",
                url: handshake.url,
                operation,
                code: phase === "close" ? "close" : undefined,
                phase,
                delivery: operation === "read" ? undefined : "not-sent",
              }),
            })
    return Effect.tryPromise({
      try: async () => value.connect(session, handshake),
      catch: failure("request", "connect"),
    }).pipe(
      Effect.map((channel) => ({
        send: (frame: string) =>
          Effect.tryPromise({ try: async () => channel.send(frame), catch: failure("write", "send") }),
        receive: Stream.fromAsyncIterable(channel.receive, failure("read", "receive")).pipe(
          Stream.concat(Stream.fail(failure("read", "close")("WebSocket closed"))),
        ),
        close: Effect.tryPromise(async () => channel.close()).pipe(Effect.ignore),
      })),
    )
  },
})
