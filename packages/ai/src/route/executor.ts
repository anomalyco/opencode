import { Cause, Clock, Context, Duration, Effect, Fiber, Layer, type Pull, Scope, Stream } from "effect"
import type { NonEmptyReadonlyArray } from "effect/Array"
import {
  FetchHttpClient,
  Headers,
  HttpClient,
  HttpClientError,
  HttpClientRequest,
  HttpClientResponse,
} from "effect/http"
import { AIError, HttpContext, HttpRateLimitDetails } from "../schema/errors.js"
import { decodeTimeouts, type ClientTls, type RequestTimeout, type Timeouts } from "../schema/options.js"
import { classifyProviderFailure, providerErrorMessage } from "../provider-error.js"
import { rawResponseText, registerTimedStream } from "./fast-stream.js"
import {
  BodyTimeoutError,
  ClientMiddleware,
  composeMiddleware,
  CurrentMiddleware,
  CurrentTimeout,
  CurrentTls,
  headerDetails,
  httpError,
  rootCause,
  Service,
  type HttpMiddleware,
  type HttpOperation,
  type Interface,
} from "./executor-service.js"

export {
  ClientMiddleware,
  composeMiddleware,
  CurrentMiddleware,
  CurrentTimeout,
  CurrentTls,
  responseBytes,
  responseHttp,
  responseStream,
  responseText,
  Service,
  withMiddleware,
} from "./executor-service.js"
export type { HttpHandler, HttpMiddleware, Interface, RequestExecutorService } from "./executor-service.js"

const normalizedHeaders = (headers: Headers.Headers) =>
  Object.fromEntries(Object.entries(headers).map(([key, value]) => [key.toLowerCase(), value]))

const clampRetryAfterMs = (millis: number) => Math.min(Number.MAX_SAFE_INTEGER, Math.max(0, Math.ceil(millis)))

const retryAfterMs = (headers: Record<string, string>) => {
  const millis = Number(headers["retry-after-ms"])
  if (Number.isFinite(millis)) return clampRetryAfterMs(millis)

  const value = headers["retry-after"]
  if (!value) return undefined

  const seconds = Number(value)
  if (Number.isFinite(seconds)) return clampRetryAfterMs(seconds * 1000)

  const date = Date.parse(value)
  if (!Number.isNaN(date)) return clampRetryAfterMs(date - Date.now())
  return undefined
}

const addRateLimitValue = (target: Record<string, string>, key: string, value: string) => {
  if (key.length > 0) target[key] = value
}

const rateLimitDetails = (headers: Record<string, string>) => {
  const limit: Record<string, string> = {}
  const remaining: Record<string, string> = {}
  const reset: Record<string, string> = {}

  Object.entries(headers).forEach(([name, value]) => {
    const openaiLimit = /^x-ratelimit-limit-(.+)$/.exec(name)?.[1]
    if (openaiLimit) return addRateLimitValue(limit, openaiLimit, value)

    const openaiRemaining = /^x-ratelimit-remaining-(.+)$/.exec(name)?.[1]
    if (openaiRemaining) return addRateLimitValue(remaining, openaiRemaining, value)

    const openaiReset = /^x-ratelimit-reset-(.+)$/.exec(name)?.[1]
    if (openaiReset) return addRateLimitValue(reset, openaiReset, value)

    const anthropic = /^anthropic-ratelimit-(.+)-(limit|remaining|reset)$/.exec(name)
    if (!anthropic) return
    if (anthropic[2] === "limit") return addRateLimitValue(limit, anthropic[1], value)
    if (anthropic[2] === "remaining") return addRateLimitValue(remaining, anthropic[1], value)
    return addRateLimitValue(reset, anthropic[1], value)
  })

  if (Object.keys(limit).length === 0 && Object.keys(remaining).length === 0 && Object.keys(reset).length === 0)
    return undefined

  return new HttpRateLimitDetails({
    limit: Object.keys(limit).length === 0 ? undefined : limit,
    remaining: Object.keys(remaining).length === 0 ? undefined : remaining,
    reset: Object.keys(reset).length === 0 ? undefined : reset,
  })
}

const MAX_BODY_CHARS = 2000

const requestTarget = (url: string) => {
  const parsed = URL.parse(url)
  return parsed ? `${parsed.origin}${parsed.pathname}` : url.split(/[?#]/)[0]
}

// Without a recognized message, show the raw body so the provider's explanation is never dropped.
const providerMessage = (request: HttpClientRequest.HttpClientRequest, status: number, body: string | void) => {
  const fallback = `Provider request failed with HTTP ${status}`
  const text = body?.trim() ?? ""
  const message = providerErrorMessage(text)
  if (message) return message
  // Gateway and proxy HTML error pages are markup, not an explanation.
  if (!text || /^<(?:!doctype|html)/i.test(text))
    return request.url ? `${fallback} (${request.method} ${requestTarget(request.url)})` : fallback
  return `${fallback}: ${text.length > MAX_BODY_CHARS ? `${text.slice(0, MAX_BODY_CHARS)}…` : text}`
}

const statusError = (response: HttpClientResponse.HttpClientResponse) =>
  response.status < 400 ? Effect.succeed(response) : Effect.flatMap(failedResponse(response), Effect.fail)

/** The failure a failed response reports, classified from its status, headers and body. */
export const failedResponse = (response: HttpClientResponse.HttpClientResponse) =>
  Effect.gen(function* () {
    const result = yield* rawResponseText(response).pipe(Effect.result)
    return httpFailure({
      message: providerMessage(
        response.request,
        response.status,
        result._tag === "Success" ? result.success : undefined,
      ),
      url: response.request.url,
      status: response.status,
      responseHeaders: headerDetails(response.headers),
      responseBody: result._tag === "Success" ? result.success : undefined,
      cause: result._tag === "Failure" ? rootCause(result.failure) : undefined,
    })
  })

/** Preserve HTTP diagnostics for executor and externally captured failures alike. */
export const httpFailure = (input: {
  readonly message: string
  readonly url?: string | undefined
  readonly status?: number | undefined
  readonly data?: unknown
  readonly responseHeaders?: Record<string, string> | undefined
  readonly responseBody?: string | undefined
  readonly cause?: unknown
}) => {
  const headers = normalizedHeaders(Headers.fromInput(input.responseHeaders))
  return new AIError({
    reason: classifyProviderFailure({
      message: input.message,
      status: input.status,
      data: input.data,
      rawBody: input.responseBody,
      retryAfterMs: retryAfterMs(headers),
      rateLimit: rateLimitDetails(headers),
      cause: input.cause,
      http:
        input.status === undefined || input.url === undefined
          ? undefined
          : new HttpContext({ url: input.url, status: input.status, headers }),
    }),
  })
}

const timeoutError = (
  url: string,
  operation: HttpOperation,
  message: string,
  scope: AIError.Timeout["scope"],
  http?: HttpContext,
) => new AIError({ reason: new AIError.Timeout({ message, operation, scope, url, http }) })

const bodyTimeoutError = (response: HttpClientResponse.HttpClientResponse, scope: BodyTimeoutError["scope"]) =>
  new HttpClientError.HttpClientError({
    reason: new HttpClientError.DecodeError({
      request: response.request,
      response,
      cause: new BodyTimeoutError(scope),
    }),
  })

// A response with one of these statuses has no body to re-wrap.
const NO_BODY = new Set([101, 204, 205, 304])

/**
 * Re-wraps the body behind the chunk and whole-request limits, so every way of reading it (`stream`, `text`, `json`,
 * `formData`, ...) fails cleanly once it stalls.
 */
const timedWebBodyStream = (
  raw: HttpClientResponse.HttpClientResponse,
  webBody: ReadableStream<Uint8Array>,
  limits: { readonly chunk: Duration.Duration; readonly deadline: number | undefined },
): Stream.Stream<Uint8Array, HttpClientError.HttpClientError> =>
  Stream.unwrap(
    Effect.gen(function* () {
      const scope = yield* Scope.Scope
      const clock = yield* Clock.Clock
      const hasChunk = Duration.isFinite(limits.chunk)
      const chunkMs = hasChunk ? Duration.toMillis(limits.chunk) : Infinity
      const totalDeadline = limits.deadline

      if (hasChunk && chunkMs <= 0) return Stream.fail(bodyTimeoutError(raw, "chunk"))
      if (totalDeadline !== undefined && clock.currentTimeMillisUnsafe() >= totalDeadline)
        return Stream.fail(bodyTimeoutError(raw, "total"))

      const reader = webBody.getReader()
      let closed = false
      let timedOut: BodyTimeoutError["scope"] | undefined
      let chunkDeadline: number | undefined = hasChunk ? clock.currentTimeMillisUnsafe() + chunkMs : undefined
      type BodyPull = Pull.Pull<NonEmptyReadonlyArray<Uint8Array>, HttpClientError.HttpClientError, void>
      let activeResume: ((effect: BodyPull) => void) | undefined

      const cancelReader = () => {
        if (closed) return
        closed = true
        reader.cancel().catch(() => {})
      }

      yield* Scope.addFinalizer(scope, Effect.sync(cancelReader))

      const fireTimeout = (timeoutScope: BodyTimeoutError["scope"]) => {
        if (timedOut !== undefined) return
        timedOut = timeoutScope
        cancelReader()
        const resume = activeResume
        activeResume = undefined
        if (resume !== undefined) resume(Effect.fail(bodyTimeoutError(raw, timeoutScope)))
      }

      const watcher = Effect.gen(function* () {
        while (!closed && timedOut === undefined) {
          const now = clock.currentTimeMillisUnsafe()
          if (totalDeadline !== undefined && now >= totalDeadline) {
            fireTimeout("total")
            return
          }
          if (chunkDeadline !== undefined && now >= chunkDeadline) {
            fireTimeout("chunk")
            return
          }
          const target = Math.min(
            totalDeadline ?? Infinity,
            chunkDeadline ?? (hasChunk ? now + chunkMs : Infinity),
          )
          if (!Number.isFinite(target)) return
          yield* Effect.sleep(Duration.millis(Math.max(1, target - now)))
        }
      })

      const watcherFiber = yield* Effect.forkIn(watcher, scope, { startImmediately: true })
      const stopWatcher = () => {
        closed = true
        chunkDeadline = undefined
        void Effect.runFork(Fiber.interrupt(watcherFiber))
      }

      const onReadFulfilled = (result: { readonly done: boolean; readonly value?: Uint8Array }) => {
        const resume = activeResume
        if (resume === undefined) return
        activeResume = undefined
        chunkDeadline = undefined
        if (timedOut !== undefined) {
          resume(Effect.fail(bodyTimeoutError(raw, timedOut)))
          return
        }
        if (result.done || result.value === undefined) {
          stopWatcher()
          resume(Cause.done())
          return
        }
        resume(Effect.succeed([result.value] as NonEmptyReadonlyArray<Uint8Array>))
      }

      const onReadRejected = (cause: unknown) => {
        const resume = activeResume
        if (resume === undefined) return
        activeResume = undefined
        stopWatcher()
        if (timedOut !== undefined) {
          resume(Effect.fail(bodyTimeoutError(raw, timedOut)))
          return
        }
        resume(
          Effect.fail(
            new HttpClientError.HttpClientError({
              reason: new HttpClientError.DecodeError({
                request: raw.request,
                response: raw,
                cause,
              }),
            }),
          ),
        )
      }

      const onInterrupt = Effect.sync(() => {
        activeResume = undefined
        stopWatcher()
      })

      const pull: BodyPull =
        Effect.callback((resume) => {
          if (timedOut !== undefined) {
            resume(Effect.fail(bodyTimeoutError(raw, timedOut)))
            return
          }
          const now = clock.currentTimeMillisUnsafe()
          if (totalDeadline !== undefined && now >= totalDeadline) {
            fireTimeout("total")
            resume(Effect.fail(bodyTimeoutError(raw, "total")))
            return
          }
          if (hasChunk) chunkDeadline = now + chunkMs
          activeResume = resume
          reader.read().then(onReadFulfilled, onReadRejected)
          return onInterrupt
        })

      return Stream.fromPull(Effect.succeed(pull))
    }),
  )

const withBodyTimeouts = (
  raw: HttpClientResponse.HttpClientResponse,
  limits: { readonly chunk: Duration.Duration; readonly deadline: number | undefined },
): Effect.Effect<HttpClientResponse.HttpClientResponse> => {
  if (NO_BODY.has(raw.status) || (!Duration.isFinite(limits.chunk) && limits.deadline === undefined))
    return Effect.succeed(raw)
  const webSource = (raw as { readonly source?: unknown }).source
  if (webSource instanceof Response) {
    const body = webSource.body ? timedWebBodyStream(raw, webSource.body, limits) : Stream.empty
    // Lazy ReadableStream fallback only runs if a caller consumes the Web Response directly
    // instead of going through `responseStream` / `responseBytes` / `responseText`.
    let innerReader:
      | {
          readonly read: () => Promise<{ readonly done: boolean; readonly value?: Uint8Array }>
          readonly cancel: (reason?: unknown) => Promise<void>
        }
      | undefined
    const lazyReadable = new ReadableStream<Uint8Array>({
      async pull(controller) {
        const reader = (innerReader ??= Stream.toReadableStream(body).getReader())
        const next = await reader.read()
        if (next.done || next.value === undefined) {
          controller.close()
          return
        }
        controller.enqueue(next.value)
      },
      async cancel(reason) {
        if (innerReader !== undefined) await innerReader.cancel(reason)
      },
    }, { highWaterMark: 0 })
    const wrapped = HttpClientResponse.fromWeb(
      raw.request,
      new Response(lazyReadable, { status: raw.status, headers: raw.headers }),
    )
    registerTimedStream(wrapped, body)
    return Effect.succeed(wrapped)
  }
  const chunked = raw.stream.pipe(
    Stream.catchIf(
      (error) => error.reason._tag === "EmptyBodyError",
      () => Stream.empty,
    ),
    Stream.timeoutOrElse({
      duration: limits.chunk,
      orElse: () => Stream.fail(bodyTimeoutError(raw, "chunk")),
    }),
  )
  const deadline = limits.deadline
  const body =
    deadline === undefined
      ? chunked
      : Stream.unwrap(
          Effect.map(Clock.currentTimeMillis, (now) =>
            chunked.pipe(
              Stream.interruptWhen(
                Effect.sleep(Duration.millis(Math.max(0, deadline - now))).pipe(
                  Effect.andThen(Effect.fail(bodyTimeoutError(raw, "total"))),
                ),
              ),
            ),
          ),
        )
  return Stream.toReadableStreamEffect(body).pipe(
    Effect.map((readable) =>
      HttpClientResponse.fromWeb(raw.request, new Response(readable, { status: raw.status, headers: raw.headers })),
    ),
  )
}

/** The executor over `http`. */
export const make = (http: HttpClient.HttpClient): Interface => {
  const executeOnce = (
    request: HttpClientRequest.HttpClientRequest,
    middleware: HttpMiddleware | undefined,
    timeouts: Timeouts,
  ) =>
    Effect.gen(function* () {
      const started = yield* Clock.currentTimeMillis
      const total = timeouts.total
      const headersLimit = Duration.min(timeouts.headers, total)
      // A whole-request budget shorter than the header limit is the one that elapses first.
      const headersScope = Duration.isLessThan(total, timeouts.headers) ? "total" : "headers"
      const send = !middleware
        ? http.execute(request).pipe(Effect.mapError((error) => httpError({ error, request, operation: "request" })))
        : middleware(request, (input) =>
            http
              .execute(input)
              .pipe(Effect.mapError((cause) => (cause instanceof Error ? cause : new Error(String(cause))))),
          ).pipe(
            // A middleware may fail the call with its own AIError, e.g. a refusal it decided on.
            Effect.mapError((error) =>
              error instanceof AIError ? error : httpError({ error, request, operation: "request" }),
            ),
          )
      const raw = yield* send.pipe(
        Effect.timeoutOrElse({
          duration: headersLimit,
          orElse: () =>
            Effect.fail(timeoutError(request.url, "request", "Timed out waiting for response headers", headersScope)),
        }),
      )
      const deadline = Duration.isFinite(total) ? started + Duration.toMillis(total) : undefined
      const response = yield* withBodyTimeouts(raw, {
        chunk: timeouts.chunk,
        deadline,
      })
      return yield* statusError(response)
    })
  return Service.of({
    // Scoped middleware and timeouts are cleared while the request runs, so a request a middleware makes itself
    // isn't wrapped again and starts with default timeouts. Client middleware wraps scoped middleware.
    execute: (request, next) =>
      Effect.gen(function* () {
        const middleware = composeMiddleware(yield* ClientMiddleware, composeMiddleware(yield* CurrentMiddleware, next))
        const timeouts = yield* CurrentTimeout
        return yield* executeOnce(request, middleware, timeouts).pipe(
          Effect.provideService(CurrentMiddleware, undefined),
          Effect.provideService(CurrentTimeout, CurrentTimeout.defaultValue()),
        )
      }),
  })
}

/** The executor over the `HttpClient` in context. */
export const current = HttpClient.HttpClient.useSync(make)

export const layer: Layer.Layer<Service, never, HttpClient.HttpClient> = Layer.effect(Service, current)

export type Http = HttpClient.HttpClient

/**
 * The context a custom API's stream runs in: an `HttpClient` that sends through `execute` with `middleware`. A failed
 * status fails as a `StatusCodeError` whose cause is the classified `AIError`, its response rebuilt from the body the
 * executor read.
 */
export const clientContext = (execute: Interface["execute"], middleware: HttpMiddleware | undefined) =>
  Context.make(
    HttpClient.HttpClient,
    // `makeWith` rather than `make`: the executor's own client traces requests, so this one adds no span or header.
    HttpClient.makeWith(
      (effect: Effect.Effect<HttpClientRequest.HttpClientRequest, HttpClientError.HttpClientError>) =>
        Effect.flatMap(effect, (request) =>
          execute(request, middleware).pipe(Effect.mapError((error) => clientError(request, error))),
        ),
      Effect.succeed,
    ),
  )

const clientError = (request: HttpClientRequest.HttpClientRequest, error: AIError) => {
  const http = error.reason._tag === "Network" || error.reason._tag === "Timeout" ? undefined : error.reason.http
  return new HttpClientError.HttpClientError({
    reason:
      http === undefined
        ? new HttpClientError.TransportError({ request, cause: error, description: error.message })
        : new HttpClientError.StatusCodeError({
            request,
            response: HttpClientResponse.fromWeb(
              request,
              new Response(error.reason.body ?? null, { status: http.status, headers: http.headers }),
            ),
            cause: error,
          }),
  })
}

/** Sends `request` with the `HttpClient` in context as `fetch` would: a failed status is a response, and no trace headers. */
export const fetchResponse = (request: HttpClientRequest.HttpClientRequest) =>
  HttpClient.execute(request).pipe(
    Effect.provideService(HttpClient.TracerPropagationEnabled, false),
    Effect.catch((error) =>
      error.reason._tag === "StatusCodeError" ? Effect.succeed(error.reason.response) : Effect.fail(error),
    ),
  )

/** The `HttpClient` in context, for a client to provide to the downloads it makes. */
export const httpContext = HttpClient.HttpClient.useSync((http) => Context.make(HttpClient.HttpClient, http))

export const fetchHttp: Layer.Layer<HttpClient.HttpClient> = FetchHttpClient.layer

/** `fetchHttp` sending through `fetch` instead of `globalThis.fetch`. */
export const fetchHttpWith = (fetch: typeof globalThis.fetch): Layer.Layer<HttpClient.HttpClient> =>
  Layer.effect(
    HttpClient.HttpClient,
    HttpClient.HttpClient.useSync((client) =>
      HttpClient.transformResponse(client, Effect.provideService(FetchHttpClient.Fetch, fetch)),
    ),
  ).pipe(Layer.provide(FetchHttpClient.layer))

/**
 * Sends through `execute`, presenting `tls` on each request. Apply it only where a provider request is sent, so
 * downloads made through the plain executor never carry the certificate. The executor's HTTP client reads `CurrentTls`.
 */
export const withTls = (execute: Interface["execute"], tls: ClientTls | undefined): Interface["execute"] =>
  tls ? (request, middleware) => execute(request, middleware).pipe(Effect.provideService(CurrentTls, tls)) : execute

/** Sends through `execute` with `timeout` applied to the request and its response body. */
export const withTimeout = (
  execute: Interface["execute"],
  timeout: RequestTimeout | undefined,
): Interface["execute"] => {
  if (timeout === undefined) return execute
  const timeouts = decodeTimeouts(timeout)
  return (request, middleware) => execute(request, middleware).pipe(Effect.provideService(CurrentTimeout, timeouts))
}

/**
 * Per-call middleware that sends through `fetch` instead of the executor's HTTP client. Executor middleware and
 * `middleware` still wrap the call, and status classification still applies.
 */
export const withFetch = (
  fetch: typeof globalThis.fetch | undefined,
  middleware?: HttpMiddleware,
): HttpMiddleware | undefined => {
  if (fetch === undefined) return middleware
  const send = (request: HttpClientRequest.HttpClientRequest) =>
    HttpClient.execute(request).pipe(
      Effect.provide(FetchHttpClient.layer),
      Effect.provideService(FetchHttpClient.Fetch, fetch),
    )
  return middleware === undefined ? send : (request) => middleware(request, send)
}

export * as RequestExecutor from "./executor.js"
