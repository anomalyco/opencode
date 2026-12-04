export * as Api from "./promise-api.js"

import { Effect, Exit, Cause, Stream } from "effect"
import { Api } from "./api.js"
import { fromWebRequest, toWebResponse } from "./fetch-middleware.js"
import { AIError, UnknownProviderError, type LanguageModel, type LLMRequest, type StreamEvent } from "./schema/index.js"

// `Api` for the Promise API: a custom API is an async generator of events with a `fetch`, not an Effect `Stream`.

/** What a custom API's `stream` is given besides the request and its model. */
export interface StreamOptions {
  /**
   * Sends one request like `fetch`, through the request executor: the request's TLS and timeout, the caller's
   * middleware and executor-wide middleware applied. Send every HTTP request the API makes through it. A request to
   * `baseURL`'s origin also gets the request's `http.headers` (the provider's `headers` among them) under its own, and
   * the provider's auth over both; with no `baseURL`, no request gets them.
   */
  readonly fetch: (input: string | URL | Request, init?: RequestInit) => Promise<Response>
  /** Aborts when the call is interrupted or its events are no longer read. */
  readonly signal: AbortSignal
  /** The base URL the provider's settings or `with` set, read when the request is sent. */
  readonly baseURL?: string
}

/** Turns a request into events; the last one must be a `finish` event. Throw an `AIError` to fail the call with it. */
export type StreamFunction = (
  request: LLMRequest,
  model: LanguageModel,
  options: StreamOptions,
) => AsyncIterable<StreamEvent>

/** An API from one function that turns a request into events. */
export const make = <const Name extends string>(input: {
  readonly name: Name
  readonly kind: "language"
  readonly stream: StreamFunction
}) =>
  Api.make({
    name: input.name,
    kind: input.kind,
    stream: (request, model, options) =>
      Stream.unwrap(
        Effect.gen(function* () {
          const context = yield* Effect.context<never>()
          const controller = yield* Effect.acquireRelease(
            Effect.sync(() => new AbortController()),
            (controller) => Effect.sync(() => controller.abort()),
          )
          const fetch: StreamOptions["fetch"] = async (url, init) => {
            const web = new Request(url, init)
            const exit = await Effect.runPromiseExitWith(context)(
              Effect.promise(() => fromWebRequest(web, undefined)).pipe(
                Effect.flatMap(options.execute),
                Effect.map((response) => toWebResponse(response, context)),
              ),
              { signal: AbortSignal.any([controller.signal, web.signal]) },
            )
            if (Exit.isFailure(exit)) throw Cause.squash(exit.cause)
            return exit.value
          }
          const events = yield* Effect.try({
            try: () => input.stream(request, model, { fetch, signal: controller.signal, baseURL: options.baseURL }),
            catch: toAIError,
          })
          return Stream.fromAsyncIterable(events, toAIError)
        }),
      ),
  })

const toAIError = (cause: unknown) =>
  cause instanceof AIError
    ? cause
    : new AIError({
        reason: new UnknownProviderError({ message: cause instanceof Error ? cause.message : String(cause), cause }),
      })
