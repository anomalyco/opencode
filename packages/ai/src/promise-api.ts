export * as Api from "./promise-api.js"

import { Cause, Effect, Exit, Schema, Stream } from "effect"
import { HttpBody, HttpClientRequest, HttpClientResponse } from "effect/http"
import { Api } from "./api.js"
import { fromWebRequest } from "./fetch-middleware.js"
import { providerErrorMessage } from "./provider-error.js"
import { RequestExecutor } from "./route/executor.js"
import { networkError, responseStream } from "./route/executor-service.js"
import { AIError, type HttpOptionTypes, type LLMRequest, type StreamEvent } from "./schema/index.js"

type PromiseLLMRequest = Omit<LLMRequest, "http"> & { readonly http?: HttpOptionTypes<number>["request"] }
import { encodeJson } from "./utils/json.js"
import { isRecord } from "./utils/record.js"

// `Api` for the Promise API: `stream` is an async generator of events given a `fetch`, not an Effect `Stream`.

/** `fetch`'s own signature. */
export type Fetch = (input: string | URL | Request, init?: RequestInit) => Promise<Response>

/** What `stream` is given besides the request. */
export interface Context extends Api.Context {
  /**
   * Sends one request like `fetch`, and like `fetch` returns every response, failed statuses included. The request's
   * TLS, timeouts and `fetch` apply, and so do the caller's and the client's middleware. Hand it to the SDK the API
   * wraps.
   */
  readonly fetch: Fetch
  /** Aborts when the call is interrupted or its events are no longer read. */
  readonly signal: AbortSignal
}

/**
 * Turns a normalized request into events; the last one must be a `finish` event. It may throw anything: what its
 * `fetch` threw (also as an error's `cause`) keeps its failure, an `AIError` fails the call as is, a failed `Response`
 * is classified like a built-in API's, a runtime network error (one with a code such as `ECONNRESET`) becomes a
 * `Network` failure, and anything else fails by its message.
 */
export type StreamFunction = (request: PromiseLLMRequest, context: Context) => AsyncIterable<StreamEvent>

/** What `with` sets on a language API: the Effect entry's settings, with `baseURL` a string. */
export interface Settings extends Omit<Api.LanguageSettings, "baseURL"> {
  readonly baseURL?: string
}

/** A language API from `Api.make`, which `Provider.make` serves its models on. */
export interface Language<Name extends string = string> {
  readonly name: Name
  readonly kind: "language"
  /** A copy with `settings` applied. */
  with(settings: Settings): Language<Name>
}

/** `Api.make` with `stream` as an async generator. */
export const make = <const Name extends string>(input: {
  readonly name: Name
  readonly kind: "language"
  readonly stream: StreamFunction
}): Language<Name> =>
  Api.make({
    name: input.name,
    kind: input.kind,
    stream: (request, context) =>
      Stream.unwrap(
        Effect.gen(function* () {
          const services = yield* Effect.context<RequestExecutor.Http>()
          const controller = yield* Effect.acquireRelease(
            Effect.sync(() => new AbortController()),
            (controller) => Effect.sync(() => controller.abort()),
          )
          // What `fetch` threw, and what reading a body it returned failed with, each with its whole cause, so a
          // function that lets one through fails with that cause: its AIError, defect or interruption.
          const failures = new Map<unknown, Cause.Cause<AIError>>()
          const fetch: Fetch = async (url, init) => {
            const web = url instanceof Request ? new Request(url, init) : new Request(String(url), init)
            const exit = await Effect.runPromiseExitWith(services)(
              Effect.tryPromise({
                // A string body is sent as the string, as `fetch` would hand it to a provider's own `fetch`.
                try: () =>
                  fromWebRequest(
                    web,
                    typeof init?.body === "string"
                      ? HttpBody.raw(init.body, { contentType: web.headers.get("content-type") ?? undefined })
                      : undefined,
                  ),
                catch: (cause) =>
                  new AIError({
                    reason: new AIError.InvalidRequest({
                      message: `Failed to read the request body: ${cause instanceof Error ? cause.message : String(cause)}`,
                      cause,
                    }),
                  }),
              }).pipe(
                Effect.flatMap((sent) =>
                  RequestExecutor.fetchResponse(sent).pipe(Effect.mapError(Api.fromClientError)),
                ),
                Effect.map(
                  (response) =>
                    new Response(
                      NULL_BODY.has(response.status)
                        ? null
                        : Stream.toReadableStreamWith(
                            responseStream(response).pipe(
                              Stream.tapError((error) => Effect.sync(() => failures.set(error, Cause.fail(error)))),
                            ),
                            services,
                          ),
                      { status: response.status, headers: response.headers },
                    ),
                ),
              ),
              { signal: AbortSignal.any([controller.signal, web.signal]) },
            )
            if (Exit.isSuccess(exit)) return exit.value
            // A request the function aborts itself rejects with its signal's reason, as `fetch` does.
            if (web.signal.aborted && Cause.hasInterruptsOnly(exit.cause)) throw web.signal.reason
            const thrown = Cause.squash(exit.cause)
            failures.set(thrown, exit.cause)
            throw thrown
          }
          // Whether the function has emitted an event, which makes a network failure one reading the response.
          const reading = { started: false }
          return Stream.unwrap(
            Effect.try({
              try: () =>
                Stream.fromAsyncIterable(
                  input.stream(request as PromiseLLMRequest, { ...context, fetch, signal: controller.signal }),
                  (error) => error,
                ),
              catch: (error) => error,
            }),
          ).pipe(
            Stream.tap(() => Effect.sync(() => (reading.started = true))),
            Stream.catch((error) => {
              const failure = causeChain(error)
                .map((item) => failures.get(item))
                .find((item) => item !== undefined)
              if (failure) return Stream.failCause(failure)
              if (error instanceof AIError) return Stream.fail(error)
              if (error instanceof Response && error.status >= 400)
                return Stream.fromEffect(
                  RequestExecutor.failedResponse(HttpClientResponse.fromWeb(HttpClientRequest.post(error.url), error)),
                ).pipe(Stream.flatMap(Stream.fail))
              return Stream.fail(networkError(error, reading.started ? "read" : "request") ?? thrownError(error))
            }),
          )
        }),
      ),
  })

// A null-body status can't be given a body, even an empty one.
const NULL_BODY = new Set([204, 205, 304])

// An error and the causes it wraps, outermost first.
const causeChain = (error: unknown, depth = 0): ReadonlyArray<unknown> =>
  depth < 5 && error instanceof Error && error.cause !== undefined
    ? [error, ...causeChain(error.cause, depth + 1)]
    : [error]

// A failure no response or network failure explains, classified by its message. An object's `value`, such as the
// payload a validation error rejected, can carry the provider's error and its codes.
const thrownError = (error: unknown) => {
  const value = isRecord(error) ? error.value : undefined
  return RequestExecutor.httpFailure({
    message: thrownMessage(error, value),
    data: value ?? error,
    responseBody:
      typeof error === "string"
        ? error
        : error instanceof Error || !Schema.is(Schema.Json)(error)
          ? undefined
          : encodeJson(error),
    cause: error,
  })
}

const thrownMessage = (error: unknown, value: unknown) => {
  const message =
    error instanceof Error
      ? error.message
      : typeof error === "string"
        ? error
        : [error, value]
            .map((item) =>
              typeof item === "string"
                ? providerErrorMessage(item)
                : isRecord(item) && Schema.is(Schema.Json)(item)
                  ? providerErrorMessage(encodeJson(item))
                  : undefined,
            )
            .find((item) => item !== undefined)
  return message === undefined || message.trim() === "" ? "Provider request failed" : message
}
