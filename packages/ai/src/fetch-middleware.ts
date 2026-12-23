import { Cause, Context, Effect, Exit, Option, Result, Stream } from "effect"
import { HttpBody, HttpClientRequest, HttpClientResponse } from "effect/http"
import type { HttpMiddleware } from "./route/executor-service.js"

/**
 * Wraps a provider request with standard fetch types: change the `Request`, inspect or replace the `Response`, or answer
 * without calling `next`. Response bodies stream through unread, and `request.signal` aborts when the call does.
 */
export type FetchMiddleware = (request: Request, next: (request: Request) => Promise<Response>) => Promise<Response>

// Hands `middleware` a web `Request` that aborts with the call, and maps each `Request` it forwards and the `Response`
// it returns back to the executor's types. Response bodies are converted as streams, never buffered.
export const fromFetch =
  (middleware: FetchMiddleware): HttpMiddleware =>
  (request, handler) =>
    Effect.contextWith((context) => {
      const sent = new WeakMap<Response, HttpClientRequest.HttpClientRequest>()
      // What `next` threw for each failed send, so a middleware that lets it through fails the call with the send's own
      // cause: its error, defect or interruption, never a wrapped copy.
      const failures = new Map<unknown, Cause.Cause<Error>>()
      return Effect.tryPromise({
        try: async (signal) => {
          const web = Result.getOrThrow(HttpClientRequest.toWebResult(request, { signal, context }))
          const response = await middleware(web, async (forwarded) => {
            const next = await fromWebRequest(forwarded, web.body === forwarded.body ? request.body : undefined)
            const value = await runWeb(context, handler(next), [signal, forwarded.signal], forwarded.signal, failures)
            const result = toWebResponse(value, context)
            sent.set(result, next)
            return result
          })
          return HttpClientResponse.fromWeb(sent.get(response) ?? request, response)
        },
        catch: (cause) => cause,
      }).pipe(
        Effect.catch((cause) => {
          const failure = failures.get(cause)
          if (failure !== undefined) return Effect.failCause(failure)
          return Effect.fail(cause instanceof Error ? cause : new Error(String(cause)))
        }),
      )
    })

// A forwarded request whose body is still the one it was handed keeps the original body; a replaced body is read into
// bytes so the executor can send it more than once.
export const fromWebRequest = async (request: Request, body: HttpBody.HttpBody | undefined) => {
  const converted = HttpClientRequest.fromWeb(request)
  if (body !== undefined) return HttpClientRequest.setBody(converted, body)
  if (converted.body._tag === "Empty") return converted
  return HttpClientRequest.bodyUint8Array(
    converted,
    new Uint8Array(await request.arrayBuffer()),
    request.headers.get("content-type") ?? undefined,
  )
}

/** Runs an Effect for a web-fetch caller, preserving its full Cause in `failures` and surfacing local aborts as `fetch` does. */
export const runWeb = async <A, E, R>(
  context: Context.Context<R>,
  effect: Effect.Effect<A, E, R>,
  signals: ReadonlyArray<AbortSignal>,
  localSignal: AbortSignal,
  failures: Map<unknown, Cause.Cause<E>>,
): Promise<A> => {
  const exit = await Effect.runPromiseExitWith(context)(effect, { signal: AbortSignal.any([...signals]) })
  if (Exit.isSuccess(exit)) return exit.value
  if (localSignal.aborted && Cause.hasInterruptsOnly(exit.cause)) throw localSignal.reason
  const thrown = Cause.squash(exit.cause)
  failures.set(thrown, exit.cause)
  throw thrown
}

// A null-body status can't be given a body, even an empty one.
export const NULL_BODY = new Set([204, 205, 304])

const streamToWebResponse = <R>(
  response: HttpClientResponse.HttpClientResponse,
  stream: Stream.Stream<Uint8Array, unknown, R>,
  context: Context.Context<R>,
  signal?: AbortSignal,
) =>
  new Response(
    NULL_BODY.has(response.status)
      ? null
      : Stream.toReadableStreamWith(stream, context, signal ? { signal } : undefined),
    {
      status: response.status,
      headers: response.headers,
    },
  )

export const toWebResponse = <R = never>(
  response: HttpClientResponse.HttpClientResponse,
  context: Context.Context<R>,
  stream?: Stream.Stream<Uint8Array, unknown, R>,
  signal?: AbortSignal,
) =>
  stream === undefined
    ? Option.getOrElse(HttpClientResponse.toWeb(response), () =>
        streamToWebResponse(response, response.stream, context, signal),
      )
    : streamToWebResponse(response, stream, context, signal)
