import { Effect, Exit, Scope, Stream, type Pull } from "effect"
import { HttpClientRequest } from "effect/http"
import type { AIError } from "../../schema/index.js"
import { Framing } from "../framing.js"
import { RequestExecutor } from "../executor.js"
import { Send } from "../send.js"
import type { HttpMiddleware, Transport } from "./index.js"

const DRAIN_TIMEOUT_MS = 1000
const DRAIN_MAX_BYTES = 64 * 1024

// Keep the raw response body open in its own scope so stopping at a terminal SSE frame
// (e.g. `[DONE]`) can drain a late `0\r\n\r\n` chunk in the background and return the
// HTTP/1.1 connection to the pool without blocking the caller or delaying early aborts.
const drainable = (bytes: Stream.Stream<Uint8Array, AIError>) => {
  let terminal = false
  const stream = Stream.unwrap(
    Effect.gen(function* () {
      const bodyScope = yield* Scope.make()
      let ended = false
      let pull: Pull.Pull<ReadonlyArray<Uint8Array>, AIError> | undefined
      yield* Effect.addFinalizer((exit) =>
        ended || !terminal || pull === undefined ? Scope.close(bodyScope, exit) : drainBody(pull, bodyScope),
      )
      const next = yield* Stream.toPull(bytes).pipe(Scope.provide(bodyScope))
      pull = next
      return Stream.fromPull(
        Effect.succeed(
          Effect.tapCause(next, () =>
            Effect.sync(() => {
              ended = true
            }),
          ),
        ),
      )
    }),
  )
  return {
    stream,
    terminal: () => {
      terminal = true
    },
  }
}

const drainBody = (
  pull: Pull.Pull<ReadonlyArray<Uint8Array>, AIError>,
  scope: Scope.Closeable,
): Effect.Effect<void> => {
  const read = Effect.gen(function* () {
    let drained = 0
    while (drained < DRAIN_MAX_BYTES) {
      const chunks = yield* pull
      for (const chunk of chunks) drained += chunk.byteLength
    }
  }).pipe(Effect.ignoreCause)
  // Use an unref'd wall-clock timer so a stalled drain neither keeps the process alive nor parks on TestClock.
  const deadline = Effect.callback<void>((resume) => {
    const timer = setTimeout(() => resume(Effect.void), DRAIN_TIMEOUT_MS)
    timer.unref?.()
    return Effect.sync(() => clearTimeout(timer))
  })
  return Effect.raceFirst(read, deadline).pipe(
    Effect.ensuring(Scope.close(scope, Exit.void)),
    Effect.forkDetach({ startImmediately: true, uninterruptible: false }),
    Effect.asVoid,
  )
}

export interface HttpPrepared<Frame> {
  readonly request: HttpClientRequest.HttpClientRequest
  readonly framing: Framing.Definition<Frame>
  readonly middleware?: HttpMiddleware
}

export interface HttpJsonInput<_Body, Frame> {
  readonly framing: Framing.Definition<Frame>
}

export type HttpJsonPatch<Body, Frame> = Partial<HttpJsonInput<Body, Frame>>

export interface HttpJsonTransport<Body, Frame> extends Transport<Body, HttpPrepared<Frame>, Frame> {
  readonly with: (patch: HttpJsonPatch<Body, Frame>) => HttpJsonTransport<Body, Frame>
}

export const httpJson = <Body, Frame>(input: HttpJsonInput<Body, Frame>): HttpJsonTransport<Body, Frame> => ({
  id: "http-json",
  with: (patch) => httpJson({ ...input, ...patch }),
  prepare: (prepareInput) =>
    Send.prepareJson(prepareInput).pipe(
      Effect.map((request) => ({
        request,
        framing: input.framing,
        middleware: prepareInput.middleware,
      })),
    ),
  execute: (prepared, request, runtime) =>
    Effect.gen(function* () {
      const response = yield* Send.execute(runtime.http.execute, request.http)(prepared.request, prepared.middleware)
      const body = drainable(RequestExecutor.responseStream(response))
      return {
        frames: prepared.framing.frame(body.stream),
        http: RequestExecutor.responseHttp(response),
        body: prepared.framing.body,
        raw: prepared.framing.raw,
        terminal: body.terminal,
      }
    }),
})

export const sseJson = {
  id: "http-json/sse",
  with: <Body>() => httpJson<Body, string>({ framing: Framing.sse }),
} as const

export * as HttpTransport from "./http.js"
