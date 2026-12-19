import { Cause, Context, Effect, Option, Schema, Stream } from "effect"
import { HttpClientError, type Headers, type HttpClientRequest, type HttpClientResponse } from "effect/http"
import { AIError, HttpContext } from "../schema/errors.js"
import { DEFAULT_TIMEOUTS, type ClientTls, type Timeouts } from "../schema/options.js"

// The service tag lives in its own leaf module so `Media.Asset` (imported by the schema layer) can require the
// executor without pulling the full executor implementation, and therefore the schema barrel, into a cycle.
export interface Interface {
  readonly execute: (
    request: HttpClientRequest.HttpClientRequest,
    middleware?: HttpMiddleware,
  ) => Effect.Effect<HttpClientResponse.HttpClientResponse, AIError>
}

export type HttpHandler = (
  request: HttpClientRequest.HttpClientRequest,
) => Effect.Effect<HttpClientResponse.HttpClientResponse, Error>
export type HttpMiddleware = (
  request: HttpClientRequest.HttpClientRequest,
  handler: HttpHandler,
) => Effect.Effect<HttpClientResponse.HttpClientResponse, Error>

export class RequestExecutorService extends Context.Service<RequestExecutorService, Interface>()(
  "@opencode/ai/RequestExecutor",
) {}
export const Service = RequestExecutorService

/**
 * The client certificate for the HTTP request being executed. Transports set it from `http.tls`; the executor's HTTP
 * client presents it, since only the runtime's fetch can.
 */
export const CurrentTls = Context.Reference<ClientTls | undefined>("@opencode/ai/RequestExecutor/CurrentTls", {
  defaultValue: () => undefined,
})

/**
 * The HTTP(S) proxy URL for the HTTP request being executed. Transports set it from `http.proxy`; the executor's HTTP
 * client sends through it, since only the runtime's fetch can.
 */
export const CurrentProxy = Context.Reference<string | undefined>("@opencode/ai/RequestExecutor/CurrentProxy", {
  defaultValue: () => undefined,
})

/**
 * Per-phase HTTP timeouts for requests executed while it is set. Transports set it from `request.http.timeout`
 * through `withTimeout`; by default it holds the defaults (`DEFAULT_HTTP_TIMEOUT_MS` for headers,
 * `DEFAULT_CHUNK_TIMEOUT_MS` between response chunks, no whole-request limit).
 */
export const CurrentTimeout = Context.Reference<Timeouts>("@opencode/ai/RequestExecutor/CurrentTimeout", {
  defaultValue: () => DEFAULT_TIMEOUTS,
})
export type Service = RequestExecutorService

/**
 * Middleware for every provider request made while it is set: model calls, media submits, polls, results and cancels,
 * whatever the modality. Set it with {@link withMiddleware}. Downloads of a `url` asset don't use it; they use the
 * asset's own `middleware`, which a route sets only for URLs on the provider's origin.
 */
export const CurrentMiddleware = Context.Reference<HttpMiddleware | undefined>(
  "@opencode/ai/RequestExecutor/CurrentMiddleware",
  { defaultValue: () => undefined },
)

/**
 * Middleware for every request made while it is set, provider requests and `url` asset downloads alike. `AI.layerMiddleware`
 * sets it; it wraps scoped middleware and an asset's own.
 */
export const ClientMiddleware = Context.Reference<HttpMiddleware | undefined>(
  "@opencode/ai/RequestExecutor/ClientMiddleware",
  { defaultValue: () => undefined },
)

/** `outer` wraps `inner`: it sees the request first and the response last. */
export const composeMiddleware = (
  outer: HttpMiddleware | undefined,
  inner: HttpMiddleware | undefined,
): HttpMiddleware | undefined => {
  if (outer === undefined) return inner
  if (inner === undefined) return outer
  return (request, handler) => outer(request, (forwarded) => inner(forwarded, handler))
}

/**
 * Runs `fn` on every provider request `self` makes, an Effect or a Stream. Inside an outer `withMiddleware`, the outer
 * one wraps this one. Client middleware (`AI.layerMiddleware`) wraps both.
 */
export const withMiddleware =
  (fn: HttpMiddleware) =>
  <Self extends Effect.Effect<unknown, unknown, unknown> | Stream.Stream<unknown, unknown, unknown>>(
    self: Self,
  ): Self => {
    const merged = Effect.gen(function* () {
      return composeMiddleware(yield* CurrentMiddleware, fn)
    })
    // One signature for both, so it infers inside `pipe`; each branch returns the same kind it was given.
    return (
      Stream.isStream(self)
        ? Stream.provideServiceEffect(self, CurrentMiddleware, merged)
        : Effect.provideServiceEffect(self, CurrentMiddleware, merged)
    ) as Self
  }

export const headerDetails = (headers: Headers.Headers) =>
  Object.fromEntries(Object.entries(headers).map(([name, value]) => [name, value]))

export const responseHttp = (response: HttpClientResponse.HttpClientResponse) =>
  new HttpContext({
    url: response.request.url,
    status: response.status,
    headers: headerDetails(response.headers),
  })

export type HttpOperation = "request" | "read"

const NativeTransportFailure = Schema.Struct({
  message: Schema.String,
  code: Schema.optionalKey(Schema.String),
  cause: Schema.optionalKey(Schema.Unknown),
})
const decodeNativeTransportFailure = Schema.decodeUnknownOption(NativeTransportFailure)

/** An error and the causes it wraps, outermost first (bounded at 5 hops). */
export const causeChain = (error: unknown, depth = 0): ReadonlyArray<unknown> =>
  depth < 5 && typeof error === "object" && error !== null && "cause" in error && error.cause !== undefined
    ? [error, ...causeChain(error.cause, depth + 1)]
    : [error]

// An error and the errors it wraps, outermost first: wrappers such as undici's "fetch failed" carry the code on their
// cause.
const failureChain = (error: unknown): ReadonlyArray<typeof NativeTransportFailure.Type> => {
  const out: Array<typeof NativeTransportFailure.Type> = []
  for (const item of causeChain(error)) {
    const failure = Option.getOrUndefined(decodeNativeTransportFailure(item))
    if (failure === undefined) break
    out.push(failure)
  }
  return out
}

// The error's code, else its direct cause's, else the error itself.
const nativeTransportFailure = (error: unknown) => {
  const chain = failureChain(error)
  return chain.slice(0, 2).find((failure) => failure.code !== undefined) ?? chain[0]
}

const transportDetail = (failure: { readonly message: string; readonly code?: string | undefined }) =>
  failure.code && !failure.message.includes(failure.code) ? `${failure.code}: ${failure.message}` : failure.message

// What runtimes give a network failure: the system error codes of Node, undici and Bun, and undici's messages for a
// request that couldn't be sent or a connection that ended. A thrown error tells nothing else about where it came from.
const NETWORK_CODES = new Set([
  "ECONNRESET",
  "ECONNREFUSED",
  "ETIMEDOUT",
  "EPIPE",
  "ENOTFOUND",
  "EAI_AGAIN",
  "ENETUNREACH",
  "EHOSTUNREACH",
  "ENETDOWN",
  "ConnectionRefused",
  "ConnectionClosed",
  "FailedToOpenSocket",
])
const NETWORK_MESSAGES = new Set(["fetch failed", "failed to fetch", "terminated", "other side closed"])

/** A thrown runtime network failure, such as `ECONNRESET`, as the executor reports one: a `Network` failure. */
export const networkError = (error: unknown, operation: HttpOperation) => {
  // The deepest one in the chain names the failure most precisely.
  const native = failureChain(error).findLast(
    (failure) =>
      (failure.code !== undefined && (NETWORK_CODES.has(failure.code) || failure.code.startsWith("UND_ERR"))) ||
      NETWORK_MESSAGES.has(failure.message.trim().toLowerCase()),
  )
  if (native === undefined) return undefined
  return new AIError({
    reason: new AIError.Network({
      message: operation === "read" ? `${CONNECTION_LOST}: ${transportDetail(native)}` : transportDetail(native),
      cause: error,
      transport: "http",
      operation,
      code: native.code,
    }),
  })
}

// HTTP hooks re-wrap response bodies, so a read failure can arrive as an HttpClientError caused by
// another HttpClientError. The innermost cause carries the native failure.
export const rootCause = (error: unknown): unknown =>
  HttpClientError.isHttpClientError(error) && "cause" in error.reason && error.reason.cause !== undefined
    ? rootCause(error.reason.cause)
    : error

const CONNECTION_LOST = "Connection lost while reading the response"

/** One of the executor's body limits elapsed while reading the response; `scope` names which. */
export class BodyTimeoutError extends Cause.TimeoutError {
  constructor(
    readonly scope: "chunk" | "total",
    readonly timeoutMs?: number,
  ) {
    super(scope === "chunk" ? "Timed out waiting for response data" : "Timed out waiting for the response to complete")
  }
}

export const httpError = (input: {
  readonly error: unknown
  readonly request: HttpClientRequest.HttpClientRequest
  readonly operation: HttpOperation
  readonly http?: HttpContext
}) => {
  const request = HttpClientError.isHttpClientError(input.error) ? input.error.request : input.request
  const transportError = (failure: { readonly message: string; readonly code?: string | undefined }) =>
    new AIError({
      reason: new AIError.Network({
        message: failure.message,
        cause: source,
        http: input.http,
        transport: "http",
        operation: input.operation,
        code: failure.code,
        url: request.url,
      }),
    })

  const source = rootCause(input.error)
  const native = nativeTransportFailure(source)
  const code = native?.code
  const detail = native && transportDetail(native)
  const message = detail ?? (input.error instanceof Error ? input.error.message : undefined)

  // A runtime that names its own code for the timeout reports a connection failure.
  if ((Cause.isTimeoutError(input.error) || Cause.isTimeoutError(source)) && code !== undefined)
    return transportError({ message: message ?? "HTTP transport timed out", code })
  if (Cause.isTimeoutError(input.error) || Cause.isTimeoutError(source))
    return new AIError({
      reason: new AIError.Timeout({
        message: message ?? "HTTP transport timed out",
        cause: source,
        http: input.http,
        operation: input.operation,
        scope: source instanceof BodyTimeoutError ? source.scope : undefined,
        timeoutMs: source instanceof BodyTimeoutError ? source.timeoutMs : undefined,
        url: request.url,
      }),
    })
  if (!HttpClientError.isHttpClientError(input.error))
    return transportError({ message: message ?? "HTTP transport failed", code })
  // Effect reports every response body read failure as a DecodeError, but the raw byte stream decodes
  // nothing: provider output parsing happens later and fails as InvalidOutput.
  if (input.operation === "read" && input.error.reason._tag === "DecodeError")
    return transportError({ message: detail ? `${CONNECTION_LOST}: ${detail}` : CONNECTION_LOST, code })
  if (input.error.reason._tag === "TransportError") {
    return transportError({
      message: message ?? input.error.reason.description ?? "HTTP transport failed",
      code: code ?? input.error.reason._tag,
    })
  }
  return transportError({
    message: message ?? `HTTP transport failed: ${input.error.reason._tag}`,
    code: code ?? input.error.reason._tag,
  })
}

export const responseStream = (response: HttpClientResponse.HttpClientResponse): Stream.Stream<Uint8Array, AIError> =>
  response.stream.pipe(
    Stream.mapError((error) =>
      httpError({ error, request: response.request, operation: "read", http: responseHttp(response) }),
    ),
  )

export const responseBytes = (response: HttpClientResponse.HttpClientResponse): Effect.Effect<Uint8Array, AIError> =>
  response.arrayBuffer.pipe(
    Effect.map((buffer) => new Uint8Array(buffer)),
    Effect.mapError((error) =>
      httpError({ error, request: response.request, operation: "read", http: responseHttp(response) }),
    ),
  )

export const responseText = (response: HttpClientResponse.HttpClientResponse): Effect.Effect<string, AIError> =>
  response.text.pipe(
    Effect.mapError((error) =>
      httpError({ error, request: response.request, operation: "read", http: responseHttp(response) }),
    ),
  )

export const incompleteStreamError = (message = "The provider response ended unexpectedly.") =>
  new AIError({ reason: new AIError.Provider({ message, problem: "incomplete-stream" }) })
