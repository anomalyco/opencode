import { Effect, Schema, Stream } from "effect"
import { Headers } from "effect/http"
import { Framing } from "../route/framing.js"
import type { AIError, HttpContext } from "../schema/index.js"
import { Send } from "../route/send.js"
import { HttpTransport } from "../route/transport/http.js"
import type {
  ChannelCreate,
  ChannelObservation,
  Transport,
  WebSocketChannelDriver,
  WebSocketChannelExchange,
} from "../route/transport/index.js"
import { makeTimeoutBudget, type TimeoutBudget } from "../route/semantic-timeout.js"
import { WebSocketTransport } from "../route/transport/websocket.js"
import * as ProviderShared from "./shared.js"
import { OpenResponses } from "./open-responses.js"
import { OpenResponsesContinuation } from "./open-responses-continuation.js"

const WebSocketResponseCreate = Schema.StructWithRest(Schema.Struct({ type: Schema.tag("response.create") }), [
  Schema.Record(Schema.String, Schema.Unknown),
])
const decodeMessage = ProviderShared.validateWith(Schema.decodeUnknownEffect(WebSocketResponseCreate))

export interface Options {
  readonly id: string
  readonly name: string
  readonly rotateAfterMs?: number
  readonly enabled?: (url: string) => boolean
  readonly url?: (url: string) => string
  readonly headers?: (headers: Headers.Headers) => Headers.Headers
  readonly continuation?: OpenResponsesContinuation.Shape
}

export interface Prepared {
  readonly http: HttpTransport.HttpPrepared<string>
  readonly channel?: {
    readonly url: string
    readonly headers: Headers.Headers
    readonly rotateAfterMs?: number
    readonly driver: WebSocketChannelDriver
  }
}

const message = (body: unknown) =>
  Effect.gen(function* () {
    if (!ProviderShared.isRecord(body))
      return yield* ProviderShared.invalidRequest("Open Responses WebSocket body must be a JSON object")
    const { stream: _stream, stream_options: _streamOptions, background: _background, ...request } = body
    return yield* decodeMessage({ ...request, type: "response.create" })
  })

const observer = (options: Options) => {
  let responseID: string | undefined
  let terminal = false
  return Effect.fnUntraced(function* (
    _create: ChannelCreate,
    frame: string,
    event: OpenResponses.Event,
  ): Effect.fn.Return<ChannelObservation, AIError> {
    if (terminal)
      return yield* ProviderShared.eventError(
        options.id,
        `${options.name} emitted ${event.type} after a terminal event`,
        frame,
      )
    if (event.type === "error") {
      terminal = true
      return {
        type: "provider-failure",
        error: OpenResponses.providerFailure(event, `${options.name} stream error`, frame),
      }
    }
    if (event.type === "response.failed") {
      terminal = true
      if (responseID && event.response?.id && event.response.id !== responseID)
        return yield* ProviderShared.eventError(
          options.id,
          `${options.name} response ID changed during execution`,
          frame,
        )
      return {
        type: "provider-failure",
        error: OpenResponses.providerFailure(event, `${options.name} response failed`, frame),
      }
    }
    if (event.type === "response.created") {
      const created = event.response?.id
      if (responseID)
        return yield* ProviderShared.eventError(options.id, `${options.name} emitted duplicate response.created`, frame)
      if (!created)
        return yield* ProviderShared.eventError(
          options.id,
          `${options.name} response.created is missing response.id`,
          frame,
        )
      responseID = created
      return { type: "frame", frame }
    }
    // Keepalives and provider notifications carry no response state and may precede response.created.
    if (!event.type.startsWith("response.")) return { type: "frame", frame }
    if (!responseID)
      return yield* ProviderShared.eventError(
        options.id,
        `${options.name} emitted ${event.type} before response.created`,
        frame,
      )
    if (event.response?.id && event.response.id !== responseID)
      return yield* ProviderShared.eventError(options.id, `${options.name} response ID changed during execution`, frame)
    if (event.type === "response.completed") {
      terminal = true
      return { type: "completed", frame }
    }
    if (event.type === "response.incomplete") {
      terminal = true
      return { type: "incomplete", frame }
    }
    return { type: "frame", frame }
  })
}

export const transport = <Body>(options: Options): Transport<Body, Prepared, string> => {
  const http = HttpTransport.sseJson.with<Body>()
  return {
    id: http.id,
    prepare: (input) =>
      Effect.gen(function* () {
        const parts = yield* Send.jsonParts(input)
        const headers = Headers.remove(options.headers?.(parts.headers) ?? parts.headers, "content-length")
        const channel =
          input.webSocket && (options.enabled?.(parts.url) ?? true)
            ? yield* Effect.gen(function* () {
                const request = yield* message(parts.jsonBody)
                return {
                  url: yield* WebSocketTransport.toWebSocketUrl(options.url?.(parts.url) ?? parts.url),
                  headers,
                  rotateAfterMs: options.rotateAfterMs,
                  driver: OpenResponsesContinuation.driver({
                    id: options.id,
                    name: options.name,
                    request,
                    base: observer(options),
                    continuation: options.continuation,
                  }),
                }
              })
            : undefined
        if (input.webSocket && !channel)
          yield* Effect.logWarning(`${options.name} does not offer WebSocket for this endpoint; using HTTP`, {
            url: parts.url,
          })
        const request = yield* ProviderShared.jsonPostEffect({
          url: parts.url,
          body: parts.bodyText,
          headers: parts.headers,
          encoding: input.request.http?.encoding,
        })
        return {
          http: {
            request,
            framing: Framing.sse,
            middleware: input.middleware,
          },
          channel,
        }
      }),
    execute: (prepared, request, runtime, executeOptions) =>
      Effect.gen(function* () {
        if (!executeOptions?.webSocket || !prepared.channel) return yield* http.execute(prepared.http, request, runtime)
        let fallbackHttp: HttpContext | undefined
        let timeoutBudget: TimeoutBudget | undefined
        const exchange: WebSocketChannelExchange = {
          connect: {
            url: prepared.channel.url,
            headers: prepared.channel.headers,
            rotateAfterMs: prepared.channel.rotateAfterMs,
          },
          fallback: () =>
            Stream.unwrap(
              Effect.gen(function* () {
                const budget = timeoutBudget
                if (budget) yield* budget.suspend
                return yield* http.execute(prepared.http, request, runtime).pipe(
                  Effect.tap((execution) =>
                    Effect.sync(() => {
                      fallbackHttp = execution.http
                    }),
                  ),
                  Effect.tap(() => (budget ? budget.release(true) : Effect.void)),
                  Effect.map((execution) => execution.frames),
                )
              }),
            ),
          driver: prepared.channel.driver,
          request,
        }
        const execution = yield* executeOptions.webSocket.execute(exchange)
        timeoutBudget = execution.timeoutBudget ?? makeTimeoutBudget()
        return {
          frames: execution.frames,
          complete: execution.complete,
          get idleTimeout() {
            return fallbackHttp ? undefined : execution.idleTimeout
          },
          get http() {
            return fallbackHttp ?? execution.http
          },
          get timeoutBudget() {
            return timeoutBudget
          },
        }
      }),
  }
}

export const OpenResponsesChannel = { transport } as const
