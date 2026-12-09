import { Cause, Effect, Exit, Schema, Stream } from "effect"
import { HttpClientRequest, HttpClientResponse } from "effect/http"
import { withLanguage, type Custom } from "./api.js"
import { fromWebRequest } from "./fetch-middleware.js"
import { flattenRequest, wrapSystemUpdate } from "./protocols/shared.js"
import { providerErrorMessage } from "./provider-error.js"
import { RequestExecutor } from "./route/executor.js"
import { networkError, responseStream } from "./route/executor-service.js"
import {
  AIError,
  InvalidRequestError,
  UserMessage,
  type LLMRequest,
  type StreamEvent,
  type TextPart,
} from "./schema/index.js"
import { encodeJson } from "./utils/json.js"
import { isRecord } from "./utils/record.js"

/** `fetch`'s own signature. */
export type Fetch = (input: string | URL | Request, init?: RequestInit) => Promise<Response>

/** What `stream` is given besides the request. */
export interface Context {
  /**
   * Sends one request like `fetch`, and like `fetch` returns every response, failed statuses included. The request's
   * TLS, timeouts and `fetch` apply, and so do the caller's and the client's middleware. Hand it to the SDK the API
   * wraps.
   */
  readonly fetch: Fetch
  /** Aborts when the call is interrupted or its events are no longer read. */
  readonly signal: AbortSignal
  readonly apiKey?: LLMRequest["apiKey"]
}

/**
 * Turns a normalized request into events; the last one must be a `finish` event. It may fail with anything. What
 * `fetch` threw, as is or as an error's `cause`, keeps its failure; an `AIError` fails the call as is; an error naming
 * the status of the failed response `fetch` last returned (until a later request succeeds), a failed `Response`, or a
 * runtime network error (such as one with code `ECONNRESET`) is classified like a built-in API's; and anything else
 * by its message and body.
 */
export type StreamFunction = (request: LLMRequest, context: Context) => Stream.Stream<StreamEvent, unknown>

/**
 * A language API from one function, served by a provider like a built-in one (`with` included). The request it gets
 * is normalized: tool namespaces flattened (definitions, past calls and results, a forced choice), chronological
 * system messages sent as `<system-update>` user text in place, tool updates folded into `request.tools`, and tool
 * schemas passed through unsanitized.
 */
export const make = <const Name extends string>(input: {
  readonly name: Name
  readonly kind: "language"
  readonly stream: StreamFunction
  /** Sends this API's requests instead of the client's HTTP executor, unless a request names its own `http.fetch`. */
  readonly fetch?: typeof globalThis.fetch
}): Custom<Name> => ({
  name: input.name,
  kind: input.kind,
  compact: undefined,
  run: (request, { runtime, options }) =>
    Stream.unwrap(
      Effect.gen(function* () {
        const services = yield* Effect.context<never>()
        const controller = yield* Effect.acquireRelease(
          Effect.sync(() => new AbortController()),
          (controller) => Effect.sync(() => controller.abort()),
        )
        const execute = RequestExecutor.withTimeout(
          RequestExecutor.withTls(runtime.http.execute, request.http?.tls),
          request.http?.timeout,
        )
        const send = RequestExecutor.withFetch(request.http?.fetch ?? input.fetch, options?.http)
        // What `fetch` threw, and what reading a body it returned failed with, each with its whole cause, so a function
        // that lets one through fails with that cause: its AIError, defect or interruption.
        const failures = new Map<unknown, Cause.Cause<AIError>>()
        // The failed response `fetch` last returned, until a later request on this call succeeds.
        const failed: { response?: AIError } = {}
        const toWeb = (response: HttpClientResponse.HttpClientResponse) =>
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
          )
        const fetch: Fetch = async (url, init) => {
          const web = url instanceof Request ? new Request(url, init) : new Request(String(url), init)
          const exit = await Effect.runPromiseExitWith(services)(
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
              Effect.flatMap((sent) => execute(sent, send)),
              Effect.map((response) => {
                failed.response = undefined
                return toWeb(response)
              }),
              // The executor reads and classifies a failed response; the function gets it back as `fetch` would.
              Effect.catch((error) => {
                const reason = error.reason
                if (reason._tag === "Transport" || !("http" in reason) || reason.http === undefined)
                  return Effect.fail(error)
                failed.response = error
                return Effect.succeed(
                  new Response(reason.body ?? null, { status: reason.http.status, headers: reason.http.headers }),
                )
              }),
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
        return input.stream(normalize(request), { fetch, signal: controller.signal, apiKey: request.apiKey }).pipe(
          Stream.tap(() => Effect.sync(() => (reading.started = true))),
          Stream.catch((error) => {
            const chain = causeChain(error)
            const failure = chain.map((item) => failures.get(item)).find((item) => item !== undefined)
            if (failure) return Stream.failCause(failure)
            if (error instanceof AIError) return Stream.fail(error)
            // An SDK reports a failed response as an error naming its status.
            const status = failed.response?.reason.http?.status
            if (
              failed.response &&
              chain.some((item) => isRecord(item) && (item.status === status || item.statusCode === status))
            )
              return Stream.fail(failed.response)
            if (error instanceof Response && error.status >= 400)
              return Stream.fromEffect(
                RequestExecutor.failedResponse(HttpClientResponse.fromWeb(HttpClientRequest.post(error.url), error)),
              ).pipe(Stream.flatMap(Stream.fail))
            return Stream.fail(networkError(error, reading.started ? "read" : "request") ?? thrownError(error))
          }),
        )
      }),
    ),
  with: withLanguage as Custom<Name>["with"],
})

// An error and the causes it wraps, outermost first.
const causeChain = (error: unknown): ReadonlyArray<unknown> =>
  Array.from({ length: 5 }).reduce<ReadonlyArray<unknown>>(
    (chain) => {
      const last = chain.at(-1)
      return last instanceof Error && last.cause !== undefined ? [...chain, last.cause] : chain
    },
    [error],
  )

// A null-body status can't be given a body, even an empty one.
const NULL_BODY = new Set([204, 205, 304])

const normalize = (request: LLMRequest): LLMRequest => {
  const flat = flattenRequest(request)
  return {
    ...flat,
    messages: flat.messages.map((message) => {
      if (message.role !== "system" || message.content.length === 0) return message
      const text = message.content.filter((part): part is TextPart => part.type === "text")
      return new UserMessage({
        id: message.id,
        role: "user",
        content: [{ type: "text", text: wrapSystemUpdate(text), cache: text.at(-1)?.cache }],
      })
    }),
  }
}

// A failure no response or network failure explains. An object's `value`, such as the payload a validation error
// rejected, can carry the provider's error and its codes.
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

export * as CustomApi from "./custom-api.js"
