import { Effect, Fiber, Option, Queue, Result } from "effect"
import { Base64 } from "effect/encoding"
import { HttpRouter, HttpServerRequest, HttpServerResponse } from "effect/http"
import { Socket } from "effect/socket"
import { ServerAuth } from "./auth"
import { CorsConfig, isAllowedRequestOrigin } from "./cors"
import { authorizedRequest, unauthorizedResponse } from "./middleware/authorization"

export const WS_TRANSPORT_PATH = "/api/ws"

const MAX_IN_FLIGHT = 256
const MAX_FRAME_BYTES = 16 * 1024 * 1024

const HOP_BY_HOP_HEADERS = new Set([
  "connection",
  "keep-alive",
  "proxy-authenticate",
  "proxy-authorization",
  "te",
  "trailer",
  "transfer-encoding",
  "upgrade",
  "host",
  "content-length",
])

type Outbound = string | Socket.CloseEvent

interface RequestFrame {
  readonly type: "req"
  readonly id: string
  readonly method: string
  readonly path: string
  readonly headers?: Record<string, string>
  readonly body?: string
  readonly bodyEncoding?: "utf8" | "base64"
}

interface CancelFrame {
  readonly type: "cancel"
  readonly id: string
}

interface PingFrame {
  readonly type: "ping"
}

type ClientFrame = RequestFrame | CancelFrame | PingFrame

interface InFlight {
  readonly controller: AbortController
  fiber?: Fiber.Fiber<void, never>
}

const decoder = new TextDecoder()

function parseClientFrame(raw: string | Uint8Array): ClientFrame | undefined {
  const byteLength = typeof raw === "string" ? Buffer.byteLength(raw) : raw.byteLength
  if (byteLength > MAX_FRAME_BYTES) return undefined
  const text = typeof raw === "string" ? raw : decoder.decode(raw)
  let parsed: unknown
  try {
    parsed = JSON.parse(text)
  } catch {
    return undefined
  }
  if (typeof parsed !== "object" || parsed === null || !("type" in parsed)) return undefined
  const frame = parsed as Record<string, unknown>
  if (frame.type === "ping") return { type: "ping" }
  if (frame.type === "cancel") {
    if (typeof frame.id !== "string" || frame.id.length === 0) return undefined
    return { type: "cancel", id: frame.id }
  }
  if (frame.type === "req") {
    if (typeof frame.id !== "string" || frame.id.length === 0) return undefined
    if (typeof frame.method !== "string" || frame.method.length === 0) return undefined
    if (typeof frame.path !== "string" || frame.path.length === 0) return undefined
    if (frame.headers !== undefined && (typeof frame.headers !== "object" || frame.headers === null || Array.isArray(frame.headers)))
      return undefined
    if (frame.body !== undefined && typeof frame.body !== "string") return undefined
    if (frame.bodyEncoding !== undefined && frame.bodyEncoding !== "utf8" && frame.bodyEncoding !== "base64")
      return undefined
    return {
      type: "req",
      id: frame.id,
      method: frame.method.toUpperCase(),
      path: frame.path,
      headers: frame.headers as Record<string, string> | undefined,
      body: frame.body,
      bodyEncoding: frame.bodyEncoding,
    }
  }
  return undefined
}

function isValidPath(path: string): boolean {
  if (!path.startsWith("/") || path.startsWith("//")) return false
  const pathname = new URL(path, "http://localhost").pathname
  if (pathname === WS_TRANSPORT_PATH || pathname.startsWith(`${WS_TRANSPORT_PATH}/`)) return false
  return true
}

function isTextContentType(contentType: string | null): boolean {
  if (!contentType) return true
  const mime = contentType.split(";", 1)[0]?.trim().toLowerCase() ?? ""
  return (
    mime.startsWith("text/") ||
    mime === "application/json" ||
    mime.endsWith("+json") ||
    mime === "application/xml" ||
    mime.endsWith("+xml") ||
    mime === "application/javascript"
  )
}

function isStreamingContentType(contentType: string | null): boolean {
  if (!contentType) return false
  const mime = contentType.split(";", 1)[0]?.trim().toLowerCase() ?? ""
  return mime === "text/event-stream" || mime === "application/x-ndjson"
}

function isNullBodyStatus(status: number): boolean {
  return status === 101 || status === 204 || status === 205 || status === 304
}

function headersToRecord(headers: Headers): Record<string, string> {
  const result: Record<string, string> = {}
  headers.forEach((value, key) => {
    if (!HOP_BY_HOP_HEADERS.has(key.toLowerCase())) result[key] = value
  })
  return result
}

function decodeBody(body: string | undefined, encoding: "utf8" | "base64" | undefined): string | Uint8Array<ArrayBuffer> | undefined {
  if (body === undefined) return undefined
  if (encoding === "base64") {
    const decoded = Base64.decode(body)
    if (Result.isFailure(decoded)) return undefined
    const copy = new Uint8Array(decoded.success.byteLength)
    copy.set(decoded.success)
    return copy
  }
  return body
}

function sendJson(outbox: Queue.Enqueue<Outbound>, payload: Record<string, unknown>) {
  Queue.offerUnsafe(outbox, JSON.stringify(payload))
}

/**
 * Registers `GET /api/ws`, a multiplexed HTTP-over-WebSocket transport that dispatches tunneled
 * requests straight through the server's existing `HttpRouter` web handler.
 */
export function wsTransportRoute(getHandler: () => ((request: Request) => Promise<Response>) | undefined) {
  return HttpRouter.use((router) =>
    Effect.gen(function* () {
      const cors = yield* CorsConfig
      const auth = yield* ServerAuth.Config
      const credential = Option.map(auth.password, (value) => `Basic ${Base64.encode(`${auth.username}:${value}`)}`)

      yield* router.add(
        "GET",
        WS_TRANSPORT_PATH,
        Effect.gen(function* () {
          const request = yield* HttpServerRequest.HttpServerRequest

          if (!isAllowedRequestOrigin(request.headers.origin, request.headers.host, cors)) {
            return HttpServerResponse.jsonUnsafe(
              { _tag: "ForbiddenError", message: "Cross-site requests to the API are not allowed" },
              { status: 403 },
            )
          }

          if (ServerAuth.required(auth) && !(yield* authorizedRequest(request, auth))) {
            return unauthorizedResponse(request)
          }

          const handle = getHandler()
          if (!handle) {
            return HttpServerResponse.jsonUnsafe(
              { code: "service_starting", message: "The OpenCode API is not ready yet." },
              { status: 503 },
            )
          }

          const socket = yield* Effect.orDie(request.upgrade)
          const outbox = yield* Queue.unbounded<Outbound>()
          const inFlight = new Map<string, InFlight>()
          const origin = `http://${request.headers.host ?? "localhost"}`

      const cancelEntry = (id: string) =>
        Effect.gen(function* () {
          const entry = inFlight.get(id)
          if (!entry) return
          inFlight.delete(id)
          entry.controller.abort()
          if (entry.fiber) yield* Effect.forkChild(Fiber.interrupt(entry.fiber))
        })

      const cleanupAll = () =>
        Effect.gen(function* () {
          const entries = Array.from(inFlight.values())
          inFlight.clear()
          for (const entry of entries) {
            entry.controller.abort()
            if (entry.fiber) yield* Fiber.interrupt(entry.fiber)
          }
        })

      const handleRequestFrame = (frame: RequestFrame) =>
        Effect.gen(function* () {
          if (!isValidPath(frame.path)) {
            sendJson(outbox, {
              type: "res",
              id: frame.id,
              status: 400,
              headers: { "content-type": "application/json" },
              body: JSON.stringify({ _tag: "InvalidRequestError", message: "Invalid request path" }),
              bodyEncoding: "utf8",
            })
            return
          }

          if (inFlight.has(frame.id)) {
            sendJson(outbox, { type: "res.error", id: frame.id, message: `Duplicate request id: ${frame.id}` })
            return
          }

          if (inFlight.size >= MAX_IN_FLIGHT) {
            sendJson(outbox, {
              type: "res",
              id: frame.id,
              status: 429,
              headers: { "content-type": "application/json" },
              body: JSON.stringify({ _tag: "TooManyRequestsError", message: "Too many concurrent requests" }),
              bodyEncoding: "utf8",
            })
            return
          }

          const body = decodeBody(frame.body, frame.bodyEncoding)
          if (frame.body !== undefined && body === undefined) {
            sendJson(outbox, {
              type: "res",
              id: frame.id,
              status: 400,
              headers: { "content-type": "application/json" },
              body: JSON.stringify({ _tag: "InvalidRequestError", message: "Invalid base64 request body" }),
              bodyEncoding: "utf8",
            })
            return
          }

          const headers = new Headers()
          if (frame.headers) {
            for (const [key, value] of Object.entries(frame.headers)) {
              const lower = key.toLowerCase()
              if (HOP_BY_HOP_HEADERS.has(lower) || lower.startsWith("sec-websocket-") || lower.startsWith("sec-fetch-"))
                continue
              if (typeof value === "string") headers.set(key, value)
            }
          }
          // The WebSocket upgrade was already authenticated, so attach the server's credential
          // for the internal HttpRouter dispatch (same pattern as CodeModeApi).
          if (Option.isSome(credential)) headers.set("authorization", credential.value)

          const controller = new AbortController()
          const entry: InFlight = { controller }
          inFlight.set(frame.id, entry)

          const execute = Effect.promise(async () => {
            try {
              const methodHasBody = frame.method !== "GET" && frame.method !== "HEAD"
              const synthetic = new Request(new URL(frame.path, origin), {
                method: frame.method,
                headers,
                body: methodHasBody ? body : undefined,
                signal: controller.signal,
              })
              const response = await handle(synthetic)
              if (controller.signal.aborted) {
                try {
                  await response.body?.cancel()
                } catch {}
                return
              }

              const responseHeaders = headersToRecord(response.headers)
              const contentType = response.headers.get("content-type")

              if (isNullBodyStatus(response.status) || response.body === null) {
                sendJson(outbox, {
                  type: "res",
                  id: frame.id,
                  status: response.status,
                  headers: responseHeaders,
                })
                return
              }

              if (isStreamingContentType(contentType)) {
                sendJson(outbox, {
                  type: "res.head",
                  id: frame.id,
                  status: response.status,
                  headers: responseHeaders,
                })
                const reader = response.body.getReader()
                const streamDecoder = isTextContentType(contentType) ? new TextDecoder() : undefined
                const onAbort = () => {
                  void reader.cancel().catch(() => {})
                }
                controller.signal.addEventListener("abort", onAbort, { once: true })
                try {
                  while (true) {
                    const { done, value } = await reader.read()
                    if (done) break
                    if (controller.signal.aborted) return
                    if (value.byteLength === 0) continue
                    if (streamDecoder) {
                      sendJson(outbox, {
                        type: "res.chunk",
                        id: frame.id,
                        data: streamDecoder.decode(value, { stream: true }),
                        encoding: "utf8",
                      })
                    } else {
                      sendJson(outbox, {
                        type: "res.chunk",
                        id: frame.id,
                        data: Base64.encode(value),
                        encoding: "base64",
                      })
                    }
                  }
                  if (streamDecoder && !controller.signal.aborted) {
                    const trailing = streamDecoder.decode()
                    if (trailing.length > 0) {
                      sendJson(outbox, {
                        type: "res.chunk",
                        id: frame.id,
                        data: trailing,
                        encoding: "utf8",
                      })
                    }
                  }
                  if (!controller.signal.aborted) {
                    sendJson(outbox, { type: "res.end", id: frame.id })
                  }
                } catch (error) {
                  if (!controller.signal.aborted) {
                    sendJson(outbox, {
                      type: "res.end",
                      id: frame.id,
                      error: error instanceof Error ? error.message : String(error),
                    })
                  }
                } finally {
                  controller.signal.removeEventListener("abort", onAbort)
                  try {
                    reader.releaseLock()
                  } catch {}
                }
                return
              }

              if (isTextContentType(contentType)) {
                const text = await response.text()
                if (controller.signal.aborted) return
                sendJson(outbox, {
                  type: "res",
                  id: frame.id,
                  status: response.status,
                  headers: responseHeaders,
                  body: text,
                  bodyEncoding: "utf8",
                })
              } else {
                const bytes = new Uint8Array(await response.arrayBuffer())
                if (controller.signal.aborted) return
                sendJson(outbox, {
                  type: "res",
                  id: frame.id,
                  status: response.status,
                  headers: responseHeaders,
                  body: Base64.encode(bytes),
                  bodyEncoding: "base64",
                })
              }
            } catch (error) {
              if (!controller.signal.aborted) {
                sendJson(outbox, {
                  type: "res.error",
                  id: frame.id,
                  message: error instanceof Error ? error.message : String(error),
                })
              }
            } finally {
              inFlight.delete(frame.id)
            }
          })

          entry.fiber = yield* Effect.forkChild(execute)
        })

      const drain = Effect.gen(function* () {
        const writer = yield* socket.writer
        while (true) {
          const item = yield* Queue.take(outbox)
          yield* writer.write(item)
          if (item instanceof Socket.CloseEvent) return
        }
      })

      const read = Effect.gen(function* () {
        const reader = yield* socket.reader
        while (true) {
          yield* Effect.forEach(
            yield* reader.pull,
            (message) =>
              Effect.gen(function* () {
                const frame = parseClientFrame(message)
                if (!frame) return
                if (frame.type === "ping") {
                  sendJson(outbox, { type: "pong" })
                  return
                }
                if (frame.type === "cancel") {
                  yield* cancelEntry(frame.id)
                  return
                }
                yield* handleRequestFrame(frame)
              }),
            { discard: true },
          )
        }
      })

      yield* Effect.raceFirst(drain, read).pipe(
        Effect.ensuring(cleanupAll()),
        Effect.catchReason("SocketError", "SocketCloseError", () => Effect.void),
        Effect.orDie,
      )
      return HttpServerResponse.empty()
        }),
      )
    }),
  )
}
