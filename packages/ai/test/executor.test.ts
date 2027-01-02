import { describe, expect } from "bun:test"
import { Deferred, Effect, Fiber, Layer, Ref, Stream } from "effect"
import { Headers, HttpClientError, HttpClientRequest, HttpClientResponse } from "effect/http"
import { Socket } from "effect/socket"
import { AI, ai, AIError, HttpContext } from "../src/effect.js"
import { RequestExecutor, type HttpMiddleware } from "../src/route/executor.js"
import { WebSocketTransport, type WebSocketChannelExecutor } from "../src/route/transport/index.js"
import { OpenAIChat } from "../src/protocols/openai-chat.js"
import { openai } from "../src/providers/openai.js"
import { dynamicResponse, fixedResponse, handlerLayer, systemError, truncatedStream } from "./lib/http.js"
import { deltaChunk, finishChunk } from "./lib/openai-chunks.js"
import { sseEvents, sseRaw } from "./lib/sse.js"
import { it } from "./lib/effect.js"
import { generateResponse } from "./lib/response.js"
import { session, through } from "./lib/websocket.js"
import { languageModel } from "./lib/model.js"

const request = HttpClientRequest.post("https://provider.test/v1/chat?api_key=secret&key=secret&debug=1").pipe(
  HttpClientRequest.setHeaders(Headers.fromInput({ authorization: "Bearer secret", "x-safe": "visible" })),
)

const secretRequest = HttpClientRequest.post("https://provider.test/v1/chat?api_key=query-secret-123&debug=1").pipe(
  HttpClientRequest.setHeaders(Headers.fromInput({ authorization: "Bearer header-secret-456" })),
)

const sseRequest = HttpClientRequest.post("https://provider.test/v1/messages")

const responseBody = (
  executor: RequestExecutor.Interface,
  request: HttpClientRequest.HttpClientRequest,
  middleware?: HttpMiddleware,
) => Stream.unwrap(Effect.map(executor.execute(request, middleware), RequestExecutor.responseStream))

const expectAIError = (error: unknown) => {
  expect(error).toBeInstanceOf(AIError)
  if (!(error instanceof AIError)) throw new Error("expected AIError")
  expect(error.reason).toBeInstanceOf(Error)
  expect(error.cause).toBe(error.reason)
  return error
}

const largeProviderMessage = `Upstream request failed: ${"validation failed; ".repeat(1_000)}`

describe("RequestExecutor", () => {
  it.effect("preserves externally captured HTTP errors without inventing response context", () =>
    Effect.sync(() => {
      const cause = new Error("upstream request failed")
      const body = '{"error":{"message":"Rate limited","trace":"original"}}'
      const error = RequestExecutor.httpFailure({
        message: "Rate limited",
        url: request.url,
        status: 429,
        responseHeaders: { "Retry-After": "2", "X-Request-ID": "req_external" },
        responseBody: body,
        cause,
      })

      expect(error.message).toBe("Rate limited")
      expect(error.reason).toMatchObject({ _tag: "RateLimit", retryAfterMs: 2000 })
      expect(error.reason.body).toBe(body)
      expect(error.reason.cause).toBe(cause)
      expect(error.reason.http).toEqual(
        new HttpContext({
          url: request.url,
          status: 429,
          headers: { "retry-after": "2", "x-request-id": "req_external" },
        }),
      )
      expect(RequestExecutor.httpFailure({ message: "No response", url: request.url }).reason.http).toBeUndefined()
      expect(RequestExecutor.httpFailure({ message: "No URL", status: 500 }).reason.http).toBeUndefined()
      expect(
        RequestExecutor.httpFailure({
          message: "Huge retry-after",
          url: request.url,
          status: 429,
          responseHeaders: { "Retry-After": "1e20" },
        }).reason,
      ).toMatchObject({ _tag: "RateLimit", retryAfterMs: Number.MAX_SAFE_INTEGER })
      expect(
        RequestExecutor.httpFailure({
          message: "Empty retry-after-ms",
          url: request.url,
          status: 429,
          responseHeaders: { "retry-after-ms": "", "retry-after": "5" },
        }).reason,
      ).toMatchObject({ _tag: "RateLimit", retryAfterMs: 5000 })
      expect(
        RequestExecutor.httpFailure({
          message: "Whitespace retry-after-ms",
          url: request.url,
          status: 429,
          responseHeaders: { "retry-after-ms": "   ", "retry-after": " 3 " },
        }).reason,
      ).toMatchObject({ _tag: "RateLimit", retryAfterMs: 3000 })
      expect(
        RequestExecutor.httpFailure({
          message: "Whitespace retry-after",
          url: request.url,
          status: 429,
          responseHeaders: { "retry-after": "   " },
        }).reason,
      ).toMatchObject({ _tag: "RateLimit", retryAfterMs: undefined })
      expect(
        RequestExecutor.httpFailure({
          message: "Negative retry-after-ms falls back to retry-after",
          url: request.url,
          status: 429,
          responseHeaders: { "retry-after-ms": "-1", "retry-after": "60" },
        }).reason,
      ).toMatchObject({ _tag: "RateLimit", retryAfterMs: 60_000 })
      expect(
        RequestExecutor.httpFailure({
          message: "Negative retry-after-ms alone",
          url: request.url,
          status: 429,
          responseHeaders: { "retry-after-ms": "-1" },
        }).reason,
      ).toMatchObject({ _tag: "RateLimit", retryAfterMs: undefined })
      expect(
        RequestExecutor.httpFailure({
          message: "Non-finite retry-after-ms falls back to retry-after",
          url: request.url,
          status: 429,
          responseHeaders: { "retry-after-ms": "NaN", "retry-after": "60" },
        }).reason,
      ).toMatchObject({ _tag: "RateLimit", retryAfterMs: 60_000 })
      expect(
        RequestExecutor.httpFailure({
          message: "Negative retry-after seconds",
          url: request.url,
          status: 429,
          responseHeaders: { "retry-after": "-5" },
        }).reason,
      ).toMatchObject({ _tag: "RateLimit", retryAfterMs: undefined })
    }),
  )

  it.effect("classifies AWS modeled errors from every restJson1 identity location", () =>
    Effect.sync(() => {
      const cases = [
        { body: { code: "ThrottlingException" } },
        { body: { __type: "ThrottlingException" } },
        { body: { code: "com.amazonaws.bedrock#ThrottlingException:http://internal.amazon.com/coral/" } },
        { body: {}, headers: { "X-Amzn-Errortype": "ThrottlingException:http://internal.amazon.com/coral/" } },
      ]
      for (const item of cases) {
        const body = JSON.stringify({ ...item.body, message: "Slow down" })
        const error = RequestExecutor.httpFailure({
          message: "Slow down",
          url: request.url,
          status: 400,
          responseHeaders: item.headers,
          responseBody: body,
        })
        expect(error.reason._tag).toBe("RateLimit")
        expect(error.reason.body).toBe(body)
      }
    }),
  )

  it.effect("retains the original body-read failure on an HTTP status error", () =>
    Effect.gen(function* () {
      const cause = new Error("response body disconnected")
      const error = yield* Effect.gen(function* () {
        const executor = yield* RequestExecutor.Service
        return yield* executor.execute(request).pipe(Effect.flip)
      }).pipe(
        Effect.provide(
          fixedResponse(
            new ReadableStream({
              start(controller) {
                controller.error(cause)
              },
            }),
            {
              status: 503,
              headers: { "x-request-id": "req_failed_body" },
            },
          ),
        ),
      )

      expect(error.reason._tag).toBe("Provider")
      expect(error.reason.cause).toBe(cause)
      expect(error.reason.body).toBeUndefined()
      expect(error.reason.http).toMatchObject({ status: 503, headers: { "x-request-id": "req_failed_body" } })
    }),
  )

  it.effect("parses response body failures at the executor seam", () =>
    Effect.gen(function* () {
      const executor = yield* RequestExecutor.Service
      const error = yield* responseBody(executor, secretRequest).pipe(Stream.runDrain, Effect.flip)

      expectAIError(error)
      expect(error.message).toBe(
        "Connection lost while reading the response: ECONNRESET: disconnected query-secret-123 header-secret-456",
      )
      expect(error.reason.http).toMatchObject({ status: 200, url: secretRequest.url })
      expect(error.reason.cause).toMatchObject({ code: "ECONNRESET" })
      expect(error.reason).toMatchObject({
        _tag: "Network",
        transport: "http",
        operation: "read",
        code: "ECONNRESET",
        url: "https://provider.test/v1/chat?api_key=query-secret-123&debug=1",
      })
    }).pipe(
      Effect.provide(
        fixedResponse(
          new ReadableStream({
            start(controller) {
              controller.error(systemError("ECONNRESET", "disconnected query-secret-123 header-secret-456"))
            },
          }),
          {},
        ),
      ),
    ),
  )

  it.effect("unwraps native transport failure causes", () =>
    Effect.gen(function* () {
      const executor = yield* RequestExecutor.Service
      const error = yield* responseBody(executor, secretRequest).pipe(Stream.runDrain, Effect.flip)

      expectAIError(error)
      expect(error.message).toBe("Connection lost while reading the response: ECONNRESET: socket closed")
      expect(error.reason.cause).toBeInstanceOf(TypeError)
      expect(error.reason).toMatchObject({
        _tag: "Network",
        operation: "read",
        code: "ECONNRESET",
      })
    }).pipe(
      Effect.provide(
        fixedResponse(
          new ReadableStream({
            pull(controller) {
              controller.error(new TypeError("fetch failed", { cause: systemError("ECONNRESET", "socket closed") }))
            },
          }),
          {},
        ),
      ),
    ),
  )

  it.effect("reports a connection lost mid-stream through middleware that re-wraps the body", () =>
    Effect.gen(function* () {
      const executor = yield* RequestExecutor.Service
      const chunks: Array<Uint8Array> = []
      // Session HTTP hooks hand plugins a web Response, so the body is re-wrapped around the original stream.
      const rewrap: HttpMiddleware = (input, handler) =>
        Effect.gen(function* () {
          const response = yield* handler(input)
          const body = yield* Stream.toReadableStreamEffect(response.stream)
          return HttpClientResponse.fromWeb(
            input,
            new Response(body, { status: response.status, headers: response.headers }),
          )
        })
      const error = yield* responseBody(executor, sseRequest, rewrap).pipe(
        Stream.runForEach((chunk) => Effect.sync(() => chunks.push(chunk))),
        Effect.flip,
      )

      expectAIError(error)
      expect(new TextDecoder().decode(chunks[0])).toBe('data: {"type":"ping"}\n\n')
      expect(error.message).toBe("Connection lost while reading the response: ECONNRESET: other side closed")
      expect(error.reason.cause).toBeInstanceOf(TypeError)
      expect(error.reason.http).toMatchObject({ status: 200 })
      expect(error.reason).toMatchObject({ _tag: "Network", operation: "read", code: "ECONNRESET" })
      expect(error.isRetryable).toBeTrue()
    }).pipe(
      Effect.provide(
        truncatedStream(
          ['data: {"type":"ping"}\n\n'],
          new TypeError("terminated", { cause: systemError("ECONNRESET", "other side closed") }),
        ),
      ),
    ),
  )

  it.effect("does not report a body read failure without a native cause as a decode error", () =>
    Effect.gen(function* () {
      const executor = yield* RequestExecutor.Service
      const error = yield* responseBody(executor, sseRequest).pipe(Stream.runDrain, Effect.flip)

      expectAIError(error)
      expect(error.message).toBe("Connection lost while reading the response")
      expect(error.reason).toMatchObject({ _tag: "Network", operation: "read", code: undefined })
      expect(error.isRetryable).toBeTrue()
    }).pipe(Effect.provide(truncatedStream(['data: {"type":"ping"}\n\n'], new DOMException("aborted", "AbortError")))),
  )

  it.effect("preserves middleware error messages", () =>
    Effect.gen(function* () {
      const executor = yield* RequestExecutor.Service
      const error = yield* executor
        .execute(request, () => Effect.fail(new Error("plugin rejected request")))
        .pipe(Effect.flip)

      expectAIError(error)
      expect(error.message).toBe("plugin rejected request")
      expect(error.reason.cause).toBeInstanceOf(Error)
      expect(error.reason.http).toBeUndefined()
    }).pipe(Effect.provide(dynamicResponse(() => Effect.die(new Error("unexpected HTTP request"))))),
  )

  it.effect("reports the request sent by middleware", () =>
    Effect.gen(function* () {
      const executor = yield* RequestExecutor.Service
      const error = yield* executor
        .execute(request, (original, handler) =>
          handler(
            original.pipe(
              HttpClientRequest.setUrl("https://proxy.test/v1/chat?api_key=proxy-secret"),
              HttpClientRequest.setHeader("authorization", "Bearer proxy-secret"),
            ),
          ),
        )
        .pipe(Effect.flip)

      expectAIError(error)
      expect(error.message).toBe("ECONNRESET: proxy disconnected proxy-secret")
      expect(error.reason.http).toBeUndefined()
      expect(error.reason).toMatchObject({
        _tag: "Network",
        url: "https://proxy.test/v1/chat?api_key=proxy-secret",
      })
    }).pipe(
      Effect.provide(
        dynamicResponse((input) =>
          Effect.fail(
            new HttpClientError.HttpClientError({
              reason: new HttpClientError.TransportError({
                request: input.request,
                cause: systemError("ECONNRESET", "proxy disconnected proxy-secret"),
              }),
            }),
          ),
        ),
      ),
    ),
  )

  it.effect("runs shared middleware outside per-call middleware", () => {
    const calls: Array<string> = []
    const record = (name: string) => Effect.sync(() => calls.push(name))
    const base = AI.layerWith(handlerLayer((input) => record("handler").pipe(Effect.as(input.respond("ok")))))
    return Effect.gen(function* () {
      const executor = yield* RequestExecutor.current
      yield* executor.execute(request, (input, next) => record("per-call").pipe(Effect.andThen(next(input))))
      expect(calls).toEqual(["outer", "per-call", "handler"])
      calls.length = 0
      yield* executor.execute(request)
      expect(calls).toEqual(["outer", "handler"])
    }).pipe(
      Effect.provide(AI.layerMiddleware((input, next) => record("outer").pipe(Effect.andThen(next(input))), base)),
    )
  })

  it.effect("runs scoped middleware between shared and per-call middleware, outer scopes first", () => {
    const calls: Array<string> = []
    const record =
      (name: string): HttpMiddleware =>
      (input, next) =>
        Effect.sync(() => calls.push(name)).pipe(Effect.andThen(next(input)))
    const base = AI.layerWith(
      handlerLayer((input) => Effect.sync(() => calls.push("handler")).pipe(Effect.as(input.respond("ok")))),
    )
    return Effect.gen(function* () {
      const executor = yield* RequestExecutor.current
      yield* executor
        .execute(request, record("per-call"))
        .pipe(AI.withMiddleware(record("inner")), AI.withMiddleware(record("outer")))
      expect(calls).toEqual(["shared", "outer", "inner", "per-call", "handler"])
      calls.length = 0
      // Outside the scope, nothing scoped runs.
      yield* executor.execute(request)
      expect(calls).toEqual(["shared", "handler"])
    }).pipe(Effect.provide(AI.layerMiddleware(record("shared"), base)))
  })

  it.effect("keeps a traceparent the request already carries and propagates the span otherwise", () => {
    const traceparent = "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01"
    const seen: Array<{ traceparent: string | undefined; b3: string | undefined }> = []
    const http = handlerLayer((input) =>
      Effect.sync(() => {
        seen.push({ traceparent: input.request.headers.traceparent, b3: input.request.headers.b3 })
        return input.respond("ok")
      }),
    )
    return Effect.gen(function* () {
      const executor = yield* RequestExecutor.current
      yield* executor.execute(HttpClientRequest.setHeader(request, "traceparent", traceparent))
      yield* executor.execute(request, (input, next) =>
        next(HttpClientRequest.setHeader(input, "traceparent", traceparent)),
      )
      yield* executor.execute(request)
      expect(seen.slice(0, 2)).toEqual([
        { traceparent, b3: undefined },
        { traceparent, b3: undefined },
      ])
      expect(seen[2]?.traceparent).toMatch(/^00-[0-9a-f]{32}-[0-9a-f]{16}-0[01]$/)
      expect(seen[2]?.traceparent).not.toBe(traceparent)
    }).pipe(Effect.withSpan("caller"), Effect.provide(AI.layerWith(http)))
  })

  it.effect("keeps a traceparent the request already carries when it is sent through a per-request fetch", () => {
    const traceparent = "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01"
    const seen: Array<{ traceparent: string | null; b3: string | null }> = []
    const fetch: typeof globalThis.fetch = Object.assign(
      async (input: RequestInfo | URL, init?: RequestInit) => {
        const headers = new globalThis.Headers(input instanceof globalThis.Request ? input.headers : init?.headers)
        seen.push({ traceparent: headers.get("traceparent"), b3: headers.get("b3") })
        return new Response("from fetch")
      },
      { preconnect: globalThis.fetch.preconnect },
    )
    return Effect.gen(function* () {
      const executor = yield* RequestExecutor.Service
      yield* executor.execute(
        HttpClientRequest.setHeader(request, "traceparent", traceparent),
        RequestExecutor.withFetch(fetch),
      )
      yield* executor.execute(request, RequestExecutor.withFetch(fetch))
      expect(seen[0]).toEqual({ traceparent, b3: null })
      expect(seen[1]?.traceparent).toMatch(/^00-[0-9a-f]{32}-[0-9a-f]{16}-0[01]$/)
      expect(seen[1]?.traceparent).not.toBe(traceparent)
    }).pipe(
      Effect.withSpan("caller"),
      Effect.provide(
        RequestExecutor.layer.pipe(Layer.provide(handlerLayer((input) => Effect.succeed(input.respond("ok"))))),
      ),
    )
  })

  it.effect("shows the HttpClient a request's client certificate through AI.CurrentTls", () => {
    const tls = { cert: "cert", key: "key" }
    const seen: Array<unknown> = []
    const model = openai({ baseURL: "https://provider.test/v1", apiKey: "test" }).model("gpt-4o-mini", {
      api: "chat-completions",
    })
    const http = handlerLayer((input) =>
      Effect.gen(function* () {
        seen.push(yield* AI.CurrentTls)
        return input.respond(sseEvents(deltaChunk({ content: "ok" }), finishChunk("stop")), {
          headers: { "content-type": "text/event-stream" },
        })
      }),
    )
    return Effect.gen(function* () {
      yield* ai.generate({ model, prompt: "Hello", http: { tls } })
      yield* ai.generate({ model, prompt: "Hello" })
      expect(seen).toEqual([tls, undefined])
    }).pipe(Effect.provide(AI.layer.pipe(Layer.provide(http))))
  })

  it.effect("applies scoped middleware to a stream and to requests sent through a per-request fetch", () => {
    const seen: Array<string> = []
    const scoped: HttpMiddleware = (input, next) =>
      Effect.sync(() => seen.push(input.url)).pipe(Effect.andThen(next(input)))
    const fetch: typeof globalThis.fetch = Object.assign(async () => new Response("from fetch"), {
      preconnect: globalThis.fetch.preconnect,
    })
    return Effect.gen(function* () {
      const executor = yield* RequestExecutor.Service
      const body = yield* responseBody(executor, request).pipe(
        Stream.decodeText(),
        Stream.mkString,
        RequestExecutor.withMiddleware(scoped),
      )
      expect(body).toBe("ok")
      const fetched = yield* executor
        .execute(sseRequest, RequestExecutor.withFetch(fetch))
        .pipe(RequestExecutor.withMiddleware(scoped))
      expect(yield* fetched.text).toBe("from fetch")
      expect(seen).toEqual([request.url, sseRequest.url])
    }).pipe(
      Effect.provide(
        RequestExecutor.layer.pipe(Layer.provide(handlerLayer((input) => Effect.succeed(input.respond("ok"))))),
      ),
    )
  })

  it.effect("doesn't wrap a request that scoped middleware sends itself", () => {
    let wrapped = 0
    return Effect.gen(function* () {
      const executor = yield* RequestExecutor.Service
      const scoped: HttpMiddleware = (input, next) =>
        Effect.gen(function* () {
          wrapped++
          // Such as a token refresh made from inside an auth hook.
          yield* executor.execute(sseRequest).pipe(Effect.orDie)
          return yield* next(input)
        })
      yield* executor.execute(request).pipe(RequestExecutor.withMiddleware(scoped))
      expect(wrapped).toBe(1)
    }).pipe(
      Effect.provide(
        RequestExecutor.layer.pipe(Layer.provide(handlerLayer((input) => Effect.succeed(input.respond("ok"))))),
      ),
    )
  })

  it.effect("classifies context overflow responses", () =>
    Effect.gen(function* () {
      const executor = yield* RequestExecutor.Service
      const error = yield* executor.execute(request).pipe(Effect.flip)

      expectAIError(error)
      expect(error.reason).toMatchObject({ _tag: "ContextOverflow" })
    }).pipe(
      Effect.provide(
        fixedResponse('{"error":{"code":"context_length_exceeded","message":"prompt too long"}}', {
          status: 400,
        }),
      ),
    ),
  )

  it.effect("classifies generic HTTP 413 payload errors", () =>
    Effect.gen(function* () {
      const executor = yield* RequestExecutor.Service
      const error = yield* executor.execute(request).pipe(Effect.flip)

      expectAIError(error)
      expect(error.reason).toMatchObject({
        _tag: "PayloadTooLarge",
      })
      expect(error.reason.http?.status).toBe(413)
    }).pipe(Effect.provide(fixedResponse("request too large", { status: 413 }))),
  )

  it.effect("classifies Anthropic request_too_large as payload too large", () =>
    Effect.gen(function* () {
      const executor = yield* RequestExecutor.Service
      const error = yield* executor.execute(request).pipe(Effect.flip)

      expectAIError(error)
      expect(error.reason).toMatchObject({
        _tag: "PayloadTooLarge",
      })
      expect(error.reason.http?.status).toBe(413)
    }).pipe(
      Effect.provide(
        fixedResponse('{"error":{"type":"request_too_large","message":"Request exceeds the maximum size"}}', {
          status: 413,
        }),
      ),
    ),
  )

  it.effect("does not classify ordinary invalid requests as context overflow", () =>
    Effect.gen(function* () {
      const executor = yield* RequestExecutor.Service
      const error = yield* executor.execute(request).pipe(Effect.flip)

      expectAIError(error)
      expect(error.reason).toMatchObject({ _tag: "InvalidRequest" })
      expect(error.message).toBe("Provider request failed with HTTP 400: invalid parameter")
    }).pipe(Effect.provide(fixedResponse("invalid parameter", { status: 400 }))),
  )

  it.effect("shows unrecognized provider error bodies", () =>
    Effect.gen(function* () {
      const executor = yield* RequestExecutor.Service
      const error = yield* executor.execute(request).pipe(Effect.flip)

      expect(error.message).toBe(
        'Provider request failed with HTTP 422: {"object":"error","message":{"detail":[{"msg":"Input should be less than or equal to 1.5"}]}}',
      )
    }).pipe(
      Effect.provide(
        fixedResponse('{"object":"error","message":{"detail":[{"msg":"Input should be less than or equal to 1.5"}]}}', {
          status: 422,
        }),
      ),
    ),
  )

  it.effect("shows messages from common provider error layouts", () =>
    Effect.gen(function* () {
      const executor = yield* RequestExecutor.Service
      const error = yield* executor.execute(request).pipe(Effect.flip)

      expect(error.message).toBe("Invalid API Key")
    }).pipe(Effect.provide(fixedResponse('{"detail":"Invalid API Key"}', { status: 401 }))),
  )

  it.effect("truncates long unrecognized provider error bodies", () =>
    Effect.gen(function* () {
      const executor = yield* RequestExecutor.Service
      const error = yield* executor.execute(request).pipe(Effect.flip)

      expect(error.message).toBe(`Provider request failed with HTTP 400: ${"x".repeat(2000)}…`)
      expect(error.reason.body).toHaveLength(5000)
    }).pipe(Effect.provide(fixedResponse("x".repeat(5000), { status: 400 }))),
  )

  it.effect("shows the request method and URL without its query for empty error bodies", () =>
    Effect.gen(function* () {
      const executor = yield* RequestExecutor.Service
      const error = yield* executor
        .execute(HttpClientRequest.post("https://host.test/path?key=secret#fragment"))
        .pipe(Effect.flip)

      expect(error.message).toBe("Provider request failed with HTTP 404 (POST https://host.test/path)")
      expect(error.message).not.toContain("secret")
    }).pipe(Effect.provide(fixedResponse("", { status: 404 }))),
  )

  it.effect("keeps provider error bodies without the request URL", () =>
    Effect.gen(function* () {
      const executor = yield* RequestExecutor.Service
      const error = yield* executor.execute(request).pipe(Effect.flip)

      expect(error.message).toBe('Provider request failed with HTTP 404: {"code":"not_found"}')
    }).pipe(Effect.provide(fixedResponse('{"code":"not_found"}', { status: 404 }))),
  )

  it.effect("does not show HTML error pages", () =>
    Effect.gen(function* () {
      const executor = yield* RequestExecutor.Service
      const error = yield* executor.execute(request).pipe(Effect.flip)

      expect(error.message).toBe("Provider request failed with HTTP 502 (POST https://provider.test/v1/chat)")
      expect(error.reason.body).toContain("Bad Gateway")
    }).pipe(Effect.provide(fixedResponse("<!DOCTYPE html><html><body>Bad Gateway</body></html>", { status: 502 }))),
  )

  it.effect("preserves structured provider messages from large error bodies", () =>
    Effect.gen(function* () {
      const executor = yield* RequestExecutor.Service
      const error = yield* executor.execute(request).pipe(Effect.flip)

      expectAIError(error)
      expect(error.reason).toMatchObject({ _tag: "InvalidRequest" })
      expect(error.message).toBe(largeProviderMessage)
      expect(error.reason.body).toContain(largeProviderMessage)
    }).pipe(
      Effect.provide(
        fixedResponse(
          JSON.stringify({
            model: "test-model",
            error: { type: "invalid_request", message: largeProviderMessage },
          }),
          { status: 400 },
        ),
      ),
    ),
  )

  it.effect("shows the body when structured provider messages are empty", () =>
    Effect.gen(function* () {
      const executor = yield* RequestExecutor.Service
      const error = yield* executor.execute(request).pipe(Effect.flip)

      expectAIError(error)
      expect(error.reason).toMatchObject({
        _tag: "InvalidRequest",
      })
      expect(error.message).toBe('Provider request failed with HTTP 400: {"error":{"message":"  "}}')
    }).pipe(Effect.provide(fixedResponse('{"error":{"message":"  "}}', { status: 400 }))),
  )

  it.effect("classifies provider rate limits hidden behind HTTP 400", () =>
    Effect.gen(function* () {
      const classify = (body: string) =>
        Effect.gen(function* () {
          const executor = yield* RequestExecutor.Service
          const error = yield* executor.execute(request).pipe(Effect.flip)

          expectAIError(error)
          expect(error.reason).toMatchObject({ _tag: "RateLimit" })
        }).pipe(Effect.provide(fixedResponse(body, { status: 400 })))

      yield* classify("Request rate increased too quickly")
      yield* classify('{"type":"error","error":{"type":"too_many_requests"}}')
      yield* classify('{"type":"error","error":{"code":"rate_limit_exceeded"}}')
    }),
  )

  it.effect("does not let server codes override a 4xx rejection", () =>
    Effect.gen(function* () {
      const classify = (body: string) =>
        Effect.gen(function* () {
          const executor = yield* RequestExecutor.Service
          const error = yield* executor.execute(request).pipe(Effect.flip)

          expectAIError(error)
          expect(error.reason).toMatchObject({ _tag: "InvalidRequest" })
        }).pipe(Effect.provide(fixedResponse(body, { status: 400 })))

      yield* classify('{"code":"resource_exhausted"}')
      yield* classify('{"error":{"type":"server_error","message":"Upstream request failed: Model is unavailable."}}')
    }),
  )

  it.effect("returns complete diagnostics for rate limits", () =>
    Effect.gen(function* () {
      const executor = yield* RequestExecutor.Service
      const error = yield* executor.execute(request).pipe(Effect.flip)

      expectAIError(error)
      expect(error.reason).toMatchObject({
        _tag: "RateLimit",
        retryAfterMs: 0,
        http: {
          url: "https://provider.test/v1/chat?api_key=secret&key=secret&debug=1",
          status: 429,
          headers: {
            "retry-after-ms": "0",
            "x-request-id": "req_123",
            "x-api-key": "secret",
          },
        },
      })
      expect(error.reason.body).toBe("rate limited")
    }).pipe(
      Effect.provide(
        fixedResponse("rate limited", {
          status: 429,
          headers: { "retry-after-ms": "0", "x-request-id": "req_123", "x-api-key": "secret" },
        }),
      ),
    ),
  )

  it.effect("preserves configured header names in diagnostics", () =>
    Effect.gen(function* () {
      const executor = yield* RequestExecutor.Service
      const error = yield* executor.execute(request).pipe(Effect.flip)

      expectAIError(error)
      expect(error.reason.http?.headers["x-safe"]).toBe("response-secret")
    }).pipe(
      Effect.provide(fixedResponse("bad", { status: 400, headers: { "x-safe": "response-secret" } })),
      Effect.provideService(Headers.CurrentRedactedNames, ["x-safe"]),
    ),
  )

  it.effect("extracts OpenAI-style rate-limit diagnostics", () =>
    Effect.gen(function* () {
      const executor = yield* RequestExecutor.Service
      const error = yield* executor.execute(request).pipe(Effect.flip)

      expectAIError(error)
      expect(error.reason).toMatchObject({ _tag: "RateLimit" })
      expect(error.reason._tag === "RateLimit" ? error.reason.rateLimit : undefined).toEqual({
        limit: { requests: "500", tokens: "30000" },
        remaining: { requests: "499", tokens: "29900" },
        reset: { requests: "1s", tokens: "10s" },
      })
    }).pipe(
      Effect.provide(
        fixedResponse("rate limited", {
          status: 429,
          headers: {
            "retry-after-ms": "0",
            "x-ratelimit-limit-requests": "500",
            "x-ratelimit-limit-tokens": "30000",
            "x-ratelimit-remaining-requests": "499",
            "x-ratelimit-remaining-tokens": "29900",
            "x-ratelimit-reset-requests": "1s",
            "x-ratelimit-reset-tokens": "10s",
          },
        }),
      ),
    ),
  )

  it.effect("extracts Anthropic-style rate-limit diagnostics", () =>
    Effect.gen(function* () {
      const executor = yield* RequestExecutor.Service
      const error = yield* executor.execute(request).pipe(Effect.flip)

      expectAIError(error)
      expect(error.reason).toMatchObject({ _tag: "RateLimit" })
      expect(error.reason._tag === "RateLimit" ? error.reason.rateLimit : undefined).toEqual({
        limit: { requests: "100", "input-tokens": "10000" },
        remaining: { requests: "12", "input-tokens": "9000" },
        reset: { requests: "2026-05-06T12:00:00Z", "input-tokens": "2026-05-06T12:00:10Z" },
      })
    }).pipe(
      Effect.provide(
        fixedResponse("rate limited", {
          status: 429,
          headers: {
            "retry-after-ms": "0",
            "anthropic-ratelimit-requests-limit": "100",
            "anthropic-ratelimit-requests-remaining": "12",
            "anthropic-ratelimit-requests-reset": "2026-05-06T12:00:00Z",
            "anthropic-ratelimit-input-tokens-limit": "10000",
            "anthropic-ratelimit-input-tokens-remaining": "9000",
            "anthropic-ratelimit-input-tokens-reset": "2026-05-06T12:00:10Z",
          },
        }),
      ),
    ),
  )

  it.effect("returns provider status failures without retrying", () =>
    Effect.gen(function* () {
      const attempts = yield* Ref.make(0)
      const error = yield* Effect.gen(function* () {
        const executor = yield* RequestExecutor.Service
        return yield* executor.execute(request).pipe(Effect.flip)
      }).pipe(
        Effect.provide(
          dynamicResponse((input) =>
            Effect.gen(function* () {
              const attempt = yield* Ref.getAndUpdate(attempts, (value) => value + 1)
              return attempt === 0
                ? input.respond("busy", { status: 503, headers: { "retry-after-ms": "0" } })
                : input.respond("ok", { status: 200 })
            }),
          ),
        ),
      )

      expectAIError(error)
      expect(error.reason).toMatchObject({ _tag: "Provider" })
      expect(error.reason.http?.status).toBe(503)
      expect(yield* Ref.get(attempts)).toBe(1)
    }),
  )

  it.effect("marks 504 and 529 status responses as provider-internal", () =>
    Effect.gen(function* () {
      const failWith = (status: number) =>
        Effect.gen(function* () {
          const executor = yield* RequestExecutor.Service
          const error = yield* executor.execute(request).pipe(Effect.flip)

          expectAIError(error)
          expect(error.reason).toMatchObject({ _tag: "Provider" })
          expect(error.reason.http?.status).toBe(status)
        }).pipe(
          Effect.provide(
            fixedResponse("provider failure", {
              status,
              headers: { "retry-after-ms": "0" },
            }),
          ),
        )

      yield* failWith(504)
      yield* failWith(529)
    }),
  )

  it.effect("preserves large authentication error bodies", () =>
    Effect.gen(function* () {
      const attempts = yield* Ref.make(0)
      const error = yield* Effect.gen(function* () {
        const executor = yield* RequestExecutor.Service
        return yield* executor.execute(request).pipe(Effect.flip)
      }).pipe(
        Effect.provide(
          dynamicResponse((input) =>
            Effect.gen(function* () {
              const attempt = yield* Ref.getAndUpdate(attempts, (value) => value + 1)
              return attempt === 0
                ? input.respond("x".repeat(20_000), { status: 401 })
                : input.respond("should not retry", { status: 200 })
            }),
          ),
        ),
      )

      expectAIError(error)
      expect(error.reason).toMatchObject({ _tag: "Authentication" })
      expect(error.reason.body).toHaveLength(20_000)
      expect(yield* Ref.get(attempts)).toBe(1)
    }),
  )

  it.effect("preserves response body fields", () =>
    Effect.gen(function* () {
      const executor = yield* RequestExecutor.Service
      const error = yield* executor.execute(request).pipe(Effect.flip)

      expectAIError(error)
      expect(error.reason.body).toBe('{"error":{"message":"bad","key":"body-secret","detail":"api_key=query-secret"}}')
    }).pipe(
      Effect.provide(
        fixedResponse('{"error":{"message":"bad","key":"body-secret","detail":"api_key=query-secret"}}', {
          status: 400,
        }),
      ),
    ),
  )

  it.effect("preserves echoed request values in response bodies", () =>
    Effect.gen(function* () {
      const executor = yield* RequestExecutor.Service
      const error = yield* executor.execute(secretRequest).pipe(Effect.flip)

      expectAIError(error)
      expect(error.reason.body).toBe("provider echoed query-secret-123 and authorization header-secret-456")
    }).pipe(
      Effect.provide(
        fixedResponse("provider echoed query-secret-123 and authorization header-secret-456", { status: 400 }),
      ),
    ),
  )

  it.effect("redacts api-key and x-goog-api-key alongside default headers inside middleware", () =>
    Effect.gen(function* () {
      const executor = yield* RequestExecutor.Service
      const req = HttpClientRequest.post("https://provider.test/v1/chat").pipe(
        HttpClientRequest.setHeaders({
          authorization: "Bearer auth-secret",
          "x-api-key": "x-api-secret",
          "api-key": "azure-secret",
          "x-goog-api-key": "goog-secret",
          "x-custom-secret": "custom-secret",
          "x-safe": "visible",
        }),
      )
      const seen = yield* Ref.make<{
        readonly json: string
        readonly redacted: Record<string, string>
      } | null>(null)

      yield* executor
        .execute(req, (incoming, handler) => {
          const json = JSON.stringify(incoming.toJSON())
          return Effect.gen(function* () {
            const names = yield* Headers.CurrentRedactedNames
            const redacted = Object.fromEntries(
              Object.entries(Headers.redact(incoming.headers, names)).map(([k, v]) => [k, String(v)]),
            )
            yield* Ref.set(seen, { json, redacted })
            return yield* handler(incoming)
          })
        })
        .pipe(
          Effect.provideService(Headers.CurrentRedactedNames, [
            ...Headers.CurrentRedactedNames.defaultValue(),
            "x-custom-secret",
          ]),
        )

      const captured = yield* Ref.get(seen)
      expect(captured).not.toBeNull()
      const expected = {
        authorization: "<redacted>",
        "x-api-key": "<redacted>",
        "api-key": "<redacted>",
        "x-goog-api-key": "<redacted>",
        "x-custom-secret": "<redacted>",
        "x-safe": "visible",
      }
      expect(captured!.redacted).toEqual(expected)
      expect(JSON.parse(captured!.json).headers).toEqual(expected)
    }).pipe(Effect.provide(fixedResponse("ok"))),
  )

  it.effect("does not re-execute after a successful response reaches stream parsing", () =>
    Effect.gen(function* () {
      const attempts = yield* Ref.make(0)
      const model = languageModel({
        id: "gpt-4o-mini",
        provider: "openai",
        api: OpenAIChat.api.with({ baseURL: "https://api.openai.test/v1", metadataKey: "openai" }),
      })
      const error = yield* ai
        .generate(ai.request({ model, prompt: "Say hello." }))
        .pipe(
          Effect.provide(
            dynamicResponse((input) =>
              Ref.update(attempts, (value) => value + 1).pipe(
                Effect.as(
                  input.respond(
                    sseRaw(
                      `data: ${JSON.stringify(deltaChunk({ role: "assistant", content: "Hello" }))}`,
                      "data: not-json",
                    ),
                    { headers: { "content-type": "text/event-stream" } },
                  ),
                ),
              ),
            ),
          ),
          Effect.flip,
        )

      expectAIError(error)
      expect(error.reason).toMatchObject({ _tag: "InvalidOutput" })
      expect(error.reason.body).toBe("not-json")
      expect(error.reason.cause).toBeDefined()
      expect(error.reason.http).toMatchObject({ status: 200, headers: { "content-type": "text/event-stream" } })
      expect(yield* Ref.get(attempts)).toBe(1)
    }),
  )
})

describe("WebSocket channel execution", () => {
  const model = openai({ baseURL: "https://api.openai.test/v1/", apiKey: "test" }).model("gpt-4.1-mini")
  const request = ai.request({ model, prompt: "Say hello." })
  const frames = [
    JSON.stringify({ type: "response.output_item.added", item: { type: "message", id: "msg_1" } }),
    JSON.stringify({ type: "response.output_text.delta", item_id: "msg_1", delta: "Hi" }),
    JSON.stringify({ type: "response.completed", response: { id: "resp_1" } }),
  ]

  it.effect("preserves close reasons and native event causes without fabricated HTTP metadata", () =>
    Effect.gen(function* () {
      class TestSocket extends EventTarget {
        readyState = globalThis.WebSocket.OPEN
        send() {}
        close() {}
      }
      const socket = new TestSocket()
      const headers = Headers.fromInput({ authorization: "Bearer secret", "openai-beta": "responses-websocket" })
      let observed: { url: string; options: Socket.WebSocketConstructorOptions | undefined } | undefined
      const connection = yield* WebSocketTransport.open({
        url: "wss://provider.test/responses",
        headers,
      }).pipe(
        Effect.provideService(Socket.WebSocketConstructor, (url, options) => {
          observed = { url, options }
          return socket
        }),
      )
      expect(observed).toEqual({ url: "wss://provider.test/responses", options: { headers } })
      const event = new CloseEvent("close", { code: 1011, reason: "upstream trace: req_close" })
      socket.dispatchEvent(event)
      const error = yield* connection.receive.pipe(Stream.runDrain, Effect.flip)

      expect(error.reason).toMatchObject({ _tag: "Network", code: "1011", phase: "close" })
      expect(error.message).toBe("WebSocket closed with code 1011")
      expect(error.reason.body).toBe(event.reason)
      expect(error.reason.cause).toBe(event)
      expect(error.reason.http).toBeUndefined()
      yield* connection.close
    }),
  )

  it.effect("preserves opening event errors and native send exceptions", () =>
    Effect.gen(function* () {
      const cause = new Error("native send failed")
      class TestSocket extends EventTarget {
        readyState = globalThis.WebSocket.CONNECTING
        send() {
          throw cause
        }
        close() {}
      }
      const socket = new TestSocket()
      const open = WebSocketTransport.fromWebSocket(socket, {
        url: "wss://provider.test/responses",
        headers: Headers.empty,
      })
      const fiber = yield* open.pipe(Effect.flip, Effect.forkChild({ startImmediately: true }))
      const event = new ErrorEvent("error", { message: "handshake rejected", error: cause })
      socket.dispatchEvent(event)
      const error = yield* Fiber.join(fiber)
      expect(error.reason.cause).toBe(cause)
      expect(error.message).toContain("handshake rejected")
      expect(error.reason.http).toBeUndefined()

      socket.readyState = globalThis.WebSocket.OPEN
      const connection = yield* open
      const sent = yield* connection.send("create").pipe(Effect.flip)
      expect(sent.reason.cause).toBe(cause)
      expect(sent.message).toBe(cause.message)
      yield* connection.close
    }),
  )

  it.effect("preserves raw driver failures and known upgrade metadata", () =>
    Effect.gen(function* () {
      const cause = new Error("driver validation failed")
      const frame = '{ "error": "failed", "trace": "original" }'
      const http = new HttpContext({
        url: "https://provider.test/responses",
        status: 101,
        headers: { upgrade: "websocket" },
      })
      const executor = WebSocketTransport.makeDirect(() =>
        Effect.succeed({
          http,
          send: () => Effect.void,
          receive: Stream.make(frame),
          close: Effect.void,
        }),
      )
      const execution = yield* executor.execute({
        connect: { url: "wss://provider.test/responses", headers: Headers.empty },
        fallback: () => Stream.empty,
        driver: {
          create: () => Effect.succeed({ message: "create", mode: "full" }),
          observe: () =>
            Effect.succeed({
              type: "provider-failure",
              error: new AIError({
                reason: new AIError.InvalidOutput({
                  message: "Driver failed",
                  cause,
                  body: "narrowed",
                }),
              }),
            }),
        },
      })
      const error = yield* execution.frames.pipe(Stream.runDrain, Effect.flip)

      expect(error.message).toBe("Driver failed")
      expect(error.reason.body).toBe(frame)
      expect(error.reason.cause).toBe(cause)
      expect(error.reason.http).toBe(http)
      expect(execution.http).toBe(http)
    }),
  )

  it.effect("retains diagnostic fields when annotating transport delivery", () =>
    Effect.gen(function* () {
      const cause = new Error("connection closed")
      const executor = WebSocketTransport.makeDirect(() =>
        Effect.succeed({
          send: () => Effect.void,
          receive: Stream.fail(
            new AIError({
              reason: new AIError.Network({
                message: "Socket closed",
                transport: "websocket",
                operation: "read",
                phase: "close",
                recovery: "retry-full",
                body: "server close detail",
                cause,
              }),
            }),
          ),
          close: Effect.void,
        }),
      )
      const execution = yield* executor.execute({
        connect: { url: "wss://provider.test/responses", headers: Headers.empty },
        fallback: () => Stream.empty,
        driver: {
          create: () => Effect.succeed({ message: "create", mode: "full" }),
          observe: (_create, frame) => Effect.succeed({ type: "frame", frame }),
        },
      })
      const error = yield* execution.frames.pipe(Stream.runDrain, Effect.flip)

      expect(error.message).toBe("Socket closed")
      expect(error.reason.body).toBe("server close detail")
      expect(error.reason.cause).toBe(cause)
      expect(error.reason).toMatchObject({ phase: "close", delivery: "ambiguous", recovery: "retry-full" })
      expect(error.reason.http).toBeUndefined()
    }),
  )

  it.effect("runs a channel driver through the direct executor", () =>
    Effect.gen(function* () {
      const sent = yield* Ref.make("")
      const closed = yield* Ref.make(false)
      const observed = yield* Ref.make(0)
      const webSocket = WebSocketTransport.makeDirect(() =>
        Effect.succeed({
          send: (message) => Ref.set(sent, message),
          receive: Stream.make("one", "done", "late"),
          close: Ref.set(closed, true),
        }),
      )
      const received = yield* Effect.scoped(
        Effect.gen(function* () {
          const execution = yield* webSocket.execute({
            connect: { url: "wss://api.openai.test/v1/responses", headers: Headers.empty },
            fallback: () => Stream.empty,
            driver: {
              create: () => Effect.succeed({ message: "create", mode: "full" }),
              observe: (_create, frame) =>
                Ref.update(observed, (value) => value + 1).pipe(
                  Effect.as(
                    frame === "done" ? { type: "completed" as const, frame } : { type: "frame" as const, frame },
                  ),
                ),
            },
          })
          return yield* Stream.runCollect(execution.frames)
        }),
      )

      expect(Array.from(received)).toEqual(["one", "done"])
      expect(yield* Ref.get(sent)).toBe("create")
      expect(yield* Ref.get(observed)).toBe(2)
      expect(yield* Ref.get(closed)).toBe(true)
    }),
  )

  it.effect("rejects a closed socket before attempting to send", () =>
    Effect.gen(function* () {
      class ClosedBeforeSend extends EventTarget {
        readyState = globalThis.WebSocket.OPEN
        sends = 0
        send() {
          this.sends++
        }
        close() {}
      }
      const socket = new ClosedBeforeSend()
      const connection = yield* WebSocketTransport.fromWebSocket(socket, {
        url: "wss://api.openai.test/v1/responses",
        headers: Headers.empty,
      })
      socket.readyState = globalThis.WebSocket.CLOSED

      const error = yield* connection.send("create").pipe(Effect.flip)

      expect(error.reason).toMatchObject({ _tag: "Network", phase: "send", delivery: "not-sent" })
      expect(socket.sends).toBe(0)
      yield* connection.close
    }),
  )

  it.effect("keeps only a prefix of an oversized frame on its error", () =>
    Effect.gen(function* () {
      class TestSocket extends EventTarget {
        readyState = globalThis.WebSocket.OPEN
        closes: number[] = []
        send() {}
        close(code: number) {
          this.closes.push(code)
        }
      }
      const socket = new TestSocket()
      const connection = yield* WebSocketTransport.fromWebSocket(socket, {
        url: "wss://provider.test/responses",
        headers: Headers.empty,
      })
      socket.dispatchEvent(new MessageEvent("message", { data: "x".repeat(16 * 1024 * 1024 + 1) }))
      const error = yield* connection.receive.pipe(Stream.runDrain, Effect.flip)

      expect(error.reason).toMatchObject({ _tag: "Network", code: "message-too-large", phase: "receive" })
      expect(error.reason.body).toBe("x".repeat(2000))
      expect(socket.closes).toEqual([1009])
      yield* connection.close
    }),
  )
  it.effect("uses HTTP when no per-call WebSocket executor is provided", () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(request).pipe(Effect.provide(fixedResponse(sseEvents(...frames))))

      expect(response.text).toBe("Hi")
    }),
  )

  it.effect("commits channel execution only after complete consumption", () =>
    Effect.gen(function* () {
      const commits = yield* Ref.make(0)
      const executor = (input: Stream.Stream<string, AIError>): WebSocketChannelExecutor => ({
        execute: () =>
          Effect.succeed({
            frames: input,
            complete: Ref.update(commits, (value) => value + 1),
          }),
      })

      const response = yield* generateResponse(request, { webSocket: session }).pipe(
        Effect.provideContext(through(executor(Stream.fromArray(frames)))),
        Effect.provide(fixedResponse("")),
      )
      expect(response.text).toBe("Hi")
      expect(yield* Ref.get(commits)).toBe(1)

      yield* ai
        .generate(request, { webSocket: session })
        .pipe(
          Effect.provideContext(through(executor(Stream.make("not-json")))),
          Effect.provide(fixedResponse("")),
          Effect.flip,
        )
      expect(yield* Ref.get(commits)).toBe(1)

      yield* ai
        .stream(request, { webSocket: session })
        .pipe(
          Stream.take(1),
          Stream.runDrain,
          Effect.provideContext(through(executor(Stream.fromArray(frames)))),
          Effect.provide(fixedResponse("")),
        )
      expect(yield* Ref.get(commits)).toBe(1)
    }),
  )

  it.effect("does not commit interrupted channel execution", () =>
    Effect.gen(function* () {
      const commits = yield* Ref.make(0)
      const started = yield* Deferred.make<void>()
      const executor: WebSocketChannelExecutor = {
        execute: () =>
          Effect.succeed({
            frames: Stream.fromEffect(
              Deferred.succeed(started, undefined).pipe(
                Effect.as(JSON.stringify({ type: "response.created", response: { id: "resp_1" } })),
              ),
            ).pipe(Stream.concat(Stream.never)),
            complete: Ref.update(commits, (value) => value + 1),
          }),
      }
      const fiber = yield* ai
        .stream(request, { webSocket: session })
        .pipe(
          Stream.runDrain,
          Effect.provideContext(through(executor)),
          Effect.provide(fixedResponse("")),
          Effect.forkChild({ startImmediately: true }),
        )

      yield* Deferred.await(started)
      yield* Fiber.interrupt(fiber)

      expect(yield* Ref.get(commits)).toBe(0)
    }),
  )
})
