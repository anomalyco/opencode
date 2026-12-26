import { Effect } from "effect"
import { HttpClientRequest } from "effect/http"
import { Framing } from "../framing.js"
import { RequestExecutor } from "../executor.js"
import { Send } from "../send.js"
import type { HttpMiddleware, Transport } from "./index.js"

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
      return {
        frames: prepared.framing.frame(RequestExecutor.responseStream(response)),
        http: RequestExecutor.responseHttp(response),
        body: prepared.framing.body,
        raw: prepared.framing.raw,
      }
    }),
})

export const sseJson = {
  id: "http-json/sse",
  with: <Body>() => httpJson<Body, string>({ framing: Framing.sse }),
} as const

export * as HttpTransport from "./http.js"
