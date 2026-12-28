import { Clock, Duration, Effect, Fiber, Layer, Option, Queue, Ref } from "effect"
import * as TestClock from "effect/testing/TestClock"
import { HttpClient, HttpClientError, HttpClientRequest, HttpClientResponse } from "effect/http"
import { AI } from "../../src/effect.js"
import { RequestExecutor } from "../../src/route/executor.js"
import type { Service as RequestExecutorService } from "../../src/route/executor.js"

export type HandlerInput = {
  readonly request: HttpClientRequest.HttpClientRequest
  readonly text: string
  readonly respond: (
    body: ConstructorParameters<typeof Response>[0],
    init?: ResponseInit,
  ) => HttpClientResponse.HttpClientResponse
}

export type Handler = (
  input: HandlerInput,
) => Effect.Effect<HttpClientResponse.HttpClientResponse, HttpClientError.HttpClientError>

export interface Call {
  readonly method: string
  readonly url: string
  readonly headers: Headers
  readonly body: string
}

/** Record every request and tell the handler how many times this exact method+URL has been seen (1-based). */
export const observe = (calls: Array<Call>, input: HandlerInput) =>
  Effect.gen(function* () {
    const web = yield* HttpClientRequest.toWeb(input.request).pipe(Effect.orDie)
    const call = { method: web.method, url: web.url, headers: web.headers, body: input.text }
    calls.push(call)
    return { call, nth: calls.filter((seen) => seen.method === call.method && seen.url === call.url).length }
  })

export const json = (input: HandlerInput, value: unknown, init?: ResponseInit) =>
  input.respond(JSON.stringify(value), { ...init, headers: { "content-type": "application/json", ...init?.headers } })

/**
 * Run `program` on the test clock, reporting each sleep it starts. The program's requests finish on real promises, so
 * a test can't know when it has reached its next sleep except by being told.
 */
export const watchSleeps = <A, E, R>(program: Effect.Effect<A, E, R>) =>
  Effect.gen(function* () {
    const clock = yield* Clock.Clock
    const sleeps = yield* Queue.unbounded<Duration.Duration>()
    const watched: Clock.Clock = {
      ...clock,
      sleep: (duration) => Queue.offer(sleeps, duration).pipe(Effect.andThen(clock.sleep(duration))),
    }
    const fiber = yield* Effect.forkChild(program.pipe(Effect.provideService(Clock.Clock, watched)), {
      startImmediately: true,
    })
    return { fiber, sleeps }
  })

/**
 * Fork the polling program and join it, moving the test clock past each poll or retry gap as the program starts it.
 * Sleeps longer than `seconds` are request and job timeouts that the test doesn't reach, so they don't move the clock.
 */
export const settle = <A, E, R>(program: Effect.Effect<A, E, R>, seconds: number) =>
  Effect.gen(function* () {
    const watched = yield* watchSleeps(program)
    while (true) {
      const slept = yield* Effect.raceFirst(
        Fiber.await(watched.fiber).pipe(Effect.as(Option.none<Duration.Duration>())),
        Queue.take(watched.sleeps).pipe(Effect.map(Option.some)),
      )
      if (Option.isNone(slept)) break
      if (Duration.toSeconds(slept.value) <= seconds) yield* TestClock.adjust(slept.value)
    }
    return yield* Fiber.join(watched.fiber)
  })

export const handlerLayer = (handler: Handler): Layer.Layer<HttpClient.HttpClient> =>
  Layer.succeed(
    HttpClient.HttpClient,
    HttpClient.make((request) =>
      Effect.gen(function* () {
        const web = yield* HttpClientRequest.toWeb(request).pipe(Effect.orDie)
        const text = yield* Effect.promise(() => web.text())
        return yield* handler({
          request,
          text,
          respond: (body, init) => HttpClientResponse.fromWeb(request, new Response(body, init)),
        })
      }),
    ),
  )

/** A `fetch` that answers through `handler`, for Promise clients built with `AI.make({ fetch })`. */
export const handlerFetch = (handler: Handler): typeof globalThis.fetch =>
  Object.assign(
    async (input: RequestInfo | URL, init?: RequestInit) => {
      const web = new Request(input, init)
      const text = await web.clone().text()
      const request = HttpClientRequest.fromWeb(web)
      const response = await Effect.runPromise(
        handler({
          request,
          text,
          respond: (body, init) => HttpClientResponse.fromWeb(request, new Response(body, init)),
        }),
      )
      return Option.getOrThrow(HttpClientResponse.toWeb(response))
    },
    { preconnect: globalThis.fetch.preconnect },
  )

/** An HTTP client for tests that must not send HTTP. */
export const noHttp = Layer.suspend(() => handlerLayer(() => Effect.die("unexpected HTTP request")))

export type RuntimeEnv = RequestExecutorService | AI.Services

export interface SystemError extends Error {
  readonly code: string
}

export const systemError = (code: string, message: string): SystemError => Object.assign(new Error(message), { code })

export const runtimeLayer = (layer: Layer.Layer<HttpClient.HttpClient>): Layer.Layer<RuntimeEnv> => {
  const requestExecutorLayer = RequestExecutor.layer.pipe(Layer.provide(layer))
  return Layer.mergeAll(requestExecutorLayer, AI.layerWith(layer))
}

const SSE_HEADERS = { "content-type": "text/event-stream" } as const

/**
 * Layer that returns a single fixed response body. Use for stream-parser
 * fixture tests where the request shape is irrelevant. The body type widens
 * to whatever `Response` accepts so binary fixtures (`Uint8Array`,
 * `ReadableStream`, etc.) flow through without casts.
 */
export const fixedResponse = (
  body: ConstructorParameters<typeof Response>[0],
  init: ResponseInit = { headers: SSE_HEADERS },
) => runtimeLayer(handlerLayer((input) => Effect.succeed(input.respond(body, init))))

/**
 * Layer that builds a response per request. Useful for echo servers.
 */
export const dynamicResponse = (handler: Handler) => runtimeLayer(handlerLayer(handler))

/**
 * Layer that emits the supplied SSE chunks and then aborts mid-stream. Used to
 * exercise transport errors that surface during parsing.
 */
export const truncatedStream = (chunks: ReadonlyArray<string>, error: Error = new Error("connection reset")) =>
  dynamicResponse((input) =>
    Effect.sync(() => {
      const encoder = new TextEncoder()
      let index = 0
      const stream = new ReadableStream({
        pull(controller) {
          const chunk = chunks[index]
          if (chunk !== undefined) {
            index++
            controller.enqueue(encoder.encode(chunk))
            return
          }
          controller.error(error)
        },
      })
      return input.respond(stream, { headers: SSE_HEADERS })
    }),
  )

/**
 * Layer that returns successive bodies on each request. Useful for scripting
 * multi-step model exchanges (e.g. tool-call loops). The last body in the
 * array is reused if the test makes more requests than scripted.
 */
export const scriptedResponses = (bodies: ReadonlyArray<string>, init: ResponseInit = { headers: SSE_HEADERS }) => {
  if (bodies.length === 0) throw new Error("scriptedResponses requires at least one body")
  return Layer.unwrap(
    Effect.gen(function* () {
      const cursor = yield* Ref.make(0)
      return dynamicResponse((input) =>
        Effect.gen(function* () {
          const index = yield* Ref.getAndUpdate(cursor, (n) => n + 1)
          return input.respond(bodies[index] ?? bodies[bodies.length - 1], init)
        }),
      )
    }),
  )
}
