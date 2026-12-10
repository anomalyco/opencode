export * as Api from "./promise-api.js"

import { Effect, Exit, Cause, Stream } from "effect"
import { Api } from "./api.js"
import { fromWebRequest, toWebResponse } from "./fetch-middleware.js"
import {
  AIError,
  InvalidRequestError,
  UnknownProviderError,
  type LanguageModel,
  type LLMRequest,
  type StreamEvent,
} from "./schema/index.js"

// `Api` for the Promise API: a custom API is an async generator of events with a `fetch`, not an Effect `Stream`.

/** What a custom API's `stream` is given besides the request and its model. */
export interface StreamOptions {
  /**
   * Sends one request like `fetch`, through the request executor: the request's TLS and timeout, the caller's
   * middleware and executor-wide middleware applied. Send every HTTP request the API makes through it.
   */
  readonly fetch: (input: string | URL | Request, init?: RequestInit) => Promise<Response>
  /** Aborts when the call is interrupted or its events are no longer read. */
  readonly signal: AbortSignal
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
          // What `fetch` threw for each failed request, so an API that lets it through fails the call with the request's
          // own cause: its AIError, defect or interruption.
          const failures = new Map<unknown, Cause.Cause<AIError>>()
          const fetch: StreamOptions["fetch"] = async (url, init) => {
            const web = new Request(url, init)
            const exit = await Effect.runPromiseExitWith(context)(
              Effect.tryPromise({
                try: () => fromWebRequest(web, undefined),
                catch: (cause) =>
                  new AIError({
                    reason: new InvalidRequestError({
                      message: `Failed to read the request body: ${cause instanceof Error ? cause.message : String(cause)}`,
                      cause,
                    }),
                  }),
              }).pipe(
                Effect.flatMap(options.execute),
                Effect.map((response) => toWebResponse(response, context)),
              ),
              { signal: AbortSignal.any([controller.signal, web.signal]) },
            )
            if (Exit.isSuccess(exit)) return exit.value
            // A request the API aborts itself rejects with its signal's reason, as `fetch` does.
            if (web.signal.aborted && Cause.hasInterruptsOnly(exit.cause)) throw web.signal.reason
            const thrown = Cause.squash(exit.cause)
            failures.set(thrown, exit.cause)
            throw thrown
          }
          const events = yield* Effect.try({
            try: () => input.stream(request, model, { fetch, signal: controller.signal }),
            catch: toAIError,
          })
          return Stream.fromAsyncIterable(events, (cause) => cause).pipe(
            Stream.catch((cause) => {
              const failure = failures.get(cause)
              return failure === undefined ? Stream.fail(toAIError(cause)) : Stream.failCause(failure)
            }),
          )
        }),
      ),
  })

const toAIError = (cause: unknown) =>
  cause instanceof AIError
    ? cause
    : new AIError({
        reason: new UnknownProviderError({ message: cause instanceof Error ? cause.message : String(cause), cause }),
      })
