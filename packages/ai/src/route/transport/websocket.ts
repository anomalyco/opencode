import { Cause, Duration, Effect, Queue, Stream } from "effect"
import { Socket } from "effect/socket"
import {
  AIError,
  decodeTimeout,
  HttpContext,
  timeoutConfig,
  type TransportOperation,
  withContext,
} from "../../schema/index.js"
import type { ChannelObservation, WebSocketChannelExecutor } from "./websocket-channel.js"

/** Where a socket connects: the URL and handshake headers. */
export interface Handshake {
  readonly url: string
  readonly headers: Readonly<Record<string, string>>
}

/** One open socket. `receive` fails when the socket errors or closes. */
export interface Channel {
  readonly send: (frame: string) => Effect.Effect<void, AIError>
  readonly receive: Stream.Stream<string | Uint8Array, AIError>
  readonly close: Effect.Effect<void>
  readonly http?: HttpContext
}

/** Opens channels. A pool calls it when a session needs a new socket. */
export interface Connector {
  readonly connect: (session: string, handshake: Handshake) => Effect.Effect<Channel, AIError>
}

const MAX_FRAME_BYTES = 16 * 1024 * 1024
const OVERSIZED_BODY_PREFIX = 2000
const IDLE_TIMEOUT = Duration.minutes(30)
export const transportError = (
  message: string,
  input: {
    readonly operation: TransportOperation
    readonly url?: string
    readonly code?: string
    readonly phase?: AIError.Network["phase"]
    readonly delivery?: AIError.Network["delivery"]
    readonly body?: string
    readonly http?: HttpContext
    readonly cause?: unknown
  },
) =>
  new AIError({
    reason: new AIError.Network({
      message,
      body: input.body,
      http: input.http,
      cause: input.cause,
      transport: "websocket",
      operation: input.operation,
      url: input.url,
      code: input.code,
      phase: input.phase,
      delivery: input.delivery,
    }),
  })

export const annotateTransportError = (
  error: AIError,
  input: { readonly phase: AIError.Network["phase"]; readonly delivery: AIError.Network["delivery"] },
) =>
  error.reason._tag === "Network"
    ? new AIError({
        reason: new AIError.Network({
          ...error.reason,
          message: error.reason.message,
          cause: error.reason.cause,
          phase: input.phase,
          delivery: input.delivery,
        }),
      })
    : error

const eventMessage = (event: Socket.WebSocketEvent) => {
  if ("message" in event && typeof event.message === "string") return event.message
  return event.type ?? "error"
}

const systemCode = (cause: unknown) =>
  typeof cause === "object" && cause !== null && "code" in cause && typeof cause.code === "string"
    ? cause.code
    : undefined

const binaryMessage = (data: unknown) => {
  if (data instanceof Uint8Array) return data
  if (data instanceof ArrayBuffer) return new Uint8Array(data)
  if (ArrayBuffer.isView(data)) return new Uint8Array(data.buffer, data.byteOffset, data.byteLength)
  return undefined
}

const waitOpen = (ws: Socket.WebSocketLike, input: Handshake) => {
  if (ws.readyState === globalThis.WebSocket.OPEN) return Effect.void
  if (ws.readyState === globalThis.WebSocket.CLOSING || ws.readyState === globalThis.WebSocket.CLOSED) {
    return Effect.fail(
      transportError(`WebSocket closed before opening (state ${ws.readyState})`, {
        url: input.url,
        operation: "request",
        code: "closed",
        phase: "connect",
        delivery: "not-sent",
      }),
    )
  }
  return Effect.callback<void, AIError>((resume, signal) => {
    const cleanup = () => {
      ws.removeEventListener("open", onOpen)
      ws.removeEventListener("error", onError)
      ws.removeEventListener("close", onClose)
      signal.removeEventListener("abort", onAbort)
    }
    const onAbort = () => {
      cleanup()
      if (ws.readyState === globalThis.WebSocket.CLOSED || ws.readyState === globalThis.WebSocket.CLOSING) return
      // Node's ws reports an aborted handshake as an error event on the next tick; with no listener left
      // after cleanup, EventEmitter would throw it as an uncaught exception.
      ws.addEventListener("error", () => {}, { once: true })
      ws.close(1000)
    }
    const onOpen = () => {
      cleanup()
      resume(Effect.void)
    }
    const onError = (event: Socket.WebSocketEvent) => {
      cleanup()
      const cause = "error" in event ? (event.error ?? event) : event
      // Bun reports a refused upgrade only in the message: "Expected 101 status code: 426".
      const status = /Expected 101 status code: ([1-5]\d\d)/.exec(eventMessage(event))?.[1]
      resume(
        Effect.fail(
          transportError(`Failed to open WebSocket: ${eventMessage(event)}`, {
            cause,
            url: input.url,
            operation: "request",
            // Bun puts the system code (ENOTFOUND, ECONNREFUSED) on the event's error; lift it like HTTP failures do.
            code: systemCode(cause),
            http: status ? new HttpContext({ url: input.url, status: Number(status), headers: {} }) : undefined,
            phase: "connect",
            delivery: "not-sent",
          }),
        ),
      )
    }
    const onClose = (event: Socket.WebSocketEvent) => {
      cleanup()
      resume(
        Effect.fail(
          transportError(`WebSocket closed before opening with code ${event.code}`, {
            body: event.reason,
            cause: event,
            url: input.url,
            operation: "request",
            code: String(event.code),
            phase: "connect",
            delivery: "not-sent",
          }),
        ),
      )
    }
    ws.addEventListener("open", onOpen, { once: true })
    ws.addEventListener("error", onError, { once: true })
    ws.addEventListener("close", onClose, { once: true })
    signal.addEventListener("abort", onAbort, { once: true })
  })
}

export const toWebSocketUrl = (value: string) =>
  Effect.try({
    try: () => {
      const url = new URL(value)
      if (url.protocol === "https:") {
        url.protocol = "wss:"
        return url.toString()
      }
      if (url.protocol === "http:") {
        url.protocol = "ws:"
        return url.toString()
      }
      throw new Error(`Unsupported WebSocket URL protocol ${url.protocol}`)
    },
    catch: (error) =>
      transportError(error instanceof Error ? error.message : "Invalid WebSocket URL", {
        cause: error,
        url: value,
        operation: "request",
        code: "invalid-url",
        phase: "prepare",
        delivery: "not-sent",
      }),
  })

export const open = (input: Handshake) =>
  Effect.gen(function* () {
    const constructor = yield* Socket.WebSocketConstructor
    const ws = yield* Effect.try({
      try: () => constructor(input.url, { headers: input.headers }),
      catch: (error) =>
        transportError(error instanceof Error ? error.message : "Failed to construct WebSocket", {
          cause: error,
          url: input.url,
          operation: "request",
          phase: "connect",
          delivery: "not-sent",
        }),
    })
    return yield* fromWebSocket(ws, input)
  })

export const fromWebSocket = (ws: Socket.WebSocketLike, input: Handshake): Effect.Effect<Channel, AIError> =>
  Effect.gen(function* () {
    yield* waitOpen(ws, input)
    // The socket pushes frames synchronously and cannot be paused, so the hand-off to the consumer
    // fiber must absorb whole read buffers. Bun delivers over a thousand small frames in one tick.
    const messages = yield* Queue.unbounded<string | Uint8Array, AIError | Cause.Done<void>>()

    // UTF-8 takes at most 3 bytes per UTF-16 code unit, so only long frames need measuring.
    const oversized = (message: string | Uint8Array) =>
      typeof message === "string"
        ? message.length * 3 > MAX_FRAME_BYTES && new Blob([message]).size > MAX_FRAME_BYTES
        : message.byteLength > MAX_FRAME_BYTES
    const rejectOversized = (message: string | Uint8Array) => {
      if (!oversized(message)) return false
      Queue.failCauseUnsafe(
        messages,
        Cause.fail(
          transportError("WebSocket message exceeds the 16 MiB limit", {
            // A prefix copied through bytes: a sliced string keeps the whole frame alive.
            body: new TextDecoder().decode(
              typeof message === "string"
                ? new TextEncoder().encode(message.slice(0, OVERSIZED_BODY_PREFIX))
                : message.subarray(0, OVERSIZED_BODY_PREFIX),
            ),
            url: input.url,
            operation: "read",
            code: "message-too-large",
            phase: "receive",
          }),
        ),
      )
      if (ws.readyState === globalThis.WebSocket.OPEN) ws.close(1009, "Message too large")
      return true
    }
    const offer = (message: string | Uint8Array) => {
      if (rejectOversized(message)) return
      Queue.offerUnsafe(messages, message)
    }

    const onMessage = (event: Socket.WebSocketEvent) => {
      if (typeof event.data === "string") return offer(event.data)
      const binary = binaryMessage(event.data)
      if (binary) return offer(binary)
      Queue.failCauseUnsafe(
        messages,
        Cause.fail(
          transportError("Unsupported WebSocket message payload", {
            cause: event,
            url: input.url,
            operation: "read",
            code: "message",
            phase: "receive",
          }),
        ),
      )
    }
    const onError = (event: Socket.WebSocketEvent) => {
      Queue.failCauseUnsafe(
        messages,
        Cause.fail(
          transportError(`WebSocket error: ${eventMessage(event)}`, {
            cause: "error" in event ? (event.error ?? event) : event,
            url: input.url,
            operation: "read",
            code: "message",
            phase: "receive",
          }),
        ),
      )
    }
    const onClose = (event: Socket.WebSocketEvent) => {
      Queue.failCauseUnsafe(
        messages,
        Cause.fail(
          transportError(`WebSocket closed with code ${event.code}`, {
            body: event.reason,
            cause: event,
            url: input.url,
            operation: "read",
            code: String(event.code),
            phase: "close",
          }),
        ),
      )
    }
    const cleanup = Effect.sync(() => {
      ws.removeEventListener("message", onMessage)
      ws.removeEventListener("error", onError)
      ws.removeEventListener("close", onClose)
    }).pipe(Effect.andThen(Queue.shutdown(messages)))

    ws.addEventListener("message", onMessage)
    ws.addEventListener("error", onError)
    ws.addEventListener("close", onClose)

    return {
      send: (message) =>
        Effect.suspend(() => {
          if (ws.readyState !== globalThis.WebSocket.OPEN)
            return Effect.fail(
              transportError(`WebSocket is not open (state ${ws.readyState})`, {
                url: input.url,
                operation: "write",
                phase: "send",
                delivery: "not-sent",
              }),
            )
          return Effect.try({
            try: () => ws.send(message),
            catch: (error) =>
              transportError(error instanceof Error ? error.message : "Failed to send WebSocket message", {
                cause: error,
                url: input.url,
                operation: "write",
                phase: "send",
                delivery: "not-sent",
              }),
          })
        }),
      receive: Stream.fromQueue(messages),
      close: cleanup.pipe(
        Effect.andThen(
          Effect.sync(() => {
            if (ws.readyState === globalThis.WebSocket.CLOSED || ws.readyState === globalThis.WebSocket.CLOSING) return
            ws.close(1000)
          }),
        ),
      ),
    }
  })

export const messageText = (message: string | Uint8Array, decoder: TextDecoder) =>
  typeof message === "string" ? message : decoder.decode(message)

const observationFrame = (observation: ChannelObservation) => {
  if (observation.type === "frame" || observation.type === "completed" || observation.type === "incomplete")
    return Effect.succeed(observation.frame)
  return Effect.fail(observation.error)
}

const observationTerminal = (observation: ChannelObservation) => observation.type !== "frame"

export const makeDirect = (
  connect: (handshake: Handshake) => Effect.Effect<Channel, AIError>,
  options?: { readonly idleTimeout?: Duration.Input | false },
): WebSocketChannelExecutor => {
  const idleLimit = options?.idleTimeout === undefined ? undefined : decodeTimeout(options.idleTimeout, IDLE_TIMEOUT)
  return {
    execute: (exchange) =>
      Effect.gen(function* () {
        const connection = yield* Effect.acquireRelease(
          connect({ url: exchange.connect.url, headers: { ...exchange.connect.headers } }).pipe(
            Effect.mapError((error) => annotateTransportError(error, { phase: "connect", delivery: "not-sent" })),
          ),
          (connection) => connection.close,
        )
        const create = yield* exchange.driver.create(undefined)
        yield* connection.send(create.message).pipe(
          Effect.mapError(
            (error) =>
              new AIError({
                reason: withContext(error.reason, { http: error.reason.http ?? connection.http }),
              }),
          ),
        )
        const idleTimeout =
          idleLimit ?? decodeTimeout(timeoutConfig(exchange.request?.http?.timeout).chunk, IDLE_TIMEOUT)
        let observed = false
        return {
          http: connection.http,
          frames: connection.receive.pipe(
            Stream.timeoutOrElse({
              duration: idleTimeout,
              orElse: () =>
                Stream.fail(
                  transportError("Timed out waiting for WebSocket data", {
                    url: exchange.connect.url,
                    operation: "read",
                    code: "idle-timeout",
                    phase: "receive",
                    delivery: observed ? "accepted" : "ambiguous",
                  }),
                ),
            }),
            Stream.mapEffect((message) => {
              observed = true
              if (typeof message !== "string")
                return Effect.fail(
                  transportError("Unsupported binary WebSocket frame", {
                    url: exchange.connect.url,
                    operation: "read",
                    code: "message",
                    phase: "receive",
                    delivery: "accepted",
                  }),
                )
              return Effect.succeed(message)
            }),
            Stream.mapError((error) =>
              annotateTransportError(error, {
                phase: error.reason._tag === "Network" && error.reason.phase === "close" ? "close" : "receive",
                delivery: observed ? "accepted" : "ambiguous",
              }),
            ),
            Stream.mapEffect((frame) =>
              exchange.driver.observe(create, frame).pipe(
                Effect.mapError(
                  (error) =>
                    new AIError({
                      reason: withContext(error.reason, { body: frame }),
                    }),
                ),
                Effect.map((observation) =>
                  "error" in observation
                    ? {
                        ...observation,
                        error: new AIError({
                          reason: withContext(observation.error.reason, { body: frame }),
                        }),
                      }
                    : observation,
                ),
              ),
            ),
            Stream.takeUntil(observationTerminal),
            Stream.mapEffect(observationFrame),
            Stream.mapError(
              (error) =>
                new AIError({
                  reason: withContext(error.reason, { http: error.reason.http ?? connection.http }),
                }),
            ),
          ),
          complete: Effect.void,
        }
      }),
  }
}

export const WebSocketTransport = {
  makeDirect,
  open,
  fromWebSocket,
  messageText,
  toWebSocketUrl,
} as const
