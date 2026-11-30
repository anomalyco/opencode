import { Effect } from "effect"
import { Headers, HttpClientRequest } from "effect/http"
import { Auth } from "../auth.js"
import { render as renderEndpoint } from "../endpoint.js"
import { Framing } from "../framing.js"
import type { HttpMiddleware, Transport, TransportPrepareInput } from "./index.js"
import * as ProviderShared from "../../protocols/shared.js"
import { mergeJsonRecords, type LLMRequest } from "../../schema/index.js"
import { RequestExecutor } from "../executor.js"

export type JsonRequestInput<Body> = TransportPrepareInput<Body>

export interface JsonRequestParts<Body = unknown> {
  readonly url: string
  readonly jsonBody: Body | Record<string, unknown>
  readonly bodyText: string
  readonly headers: Headers.Headers
}

export interface HttpPrepared<Frame> {
  readonly request: HttpClientRequest.HttpClientRequest
  readonly framing: Framing.Definition<Frame>
  readonly middleware?: HttpMiddleware
}

const bodyWithOverlay = <Body>(body: Body, request: LLMRequest, encodeBody: (body: Body) => string) =>
  Effect.gen(function* () {
    if (request.http?.body === undefined) return { jsonBody: body, bodyText: encodeBody(body) }
    if (ProviderShared.isRecord(body)) {
      const overlaid = mergeJsonRecords(body, request.http.body) ?? {}
      return { jsonBody: overlaid, bodyText: ProviderShared.encodeJson(overlaid) }
    }
    return yield* ProviderShared.invalidRequest("http.body can only overlay JSON object request bodies")
  })

const unsignedParts = <Body>(input: JsonRequestInput<Body>) =>
  Effect.gen(function* () {
    const endpoint = renderEndpoint(input.endpoint, { request: input.request, body: input.body })
    if (input.request.http?.query) {
      Object.entries(input.request.http.query).forEach(([key, value]) => endpoint.searchParams.set(key, value))
    }
    const url = endpoint.toString()
    const body = yield* bodyWithOverlay(input.body, input.request, input.encodeBody)
    const headers = Headers.fromInput({
      ...input.headers?.({ request: input.request }),
      ...input.request.headers,
    })
    return { url, ...body, headers }
  })

export const jsonRequestParts = <Body>(input: JsonRequestInput<Body>) =>
  Effect.gen(function* () {
    const parts = yield* unsignedParts(input)
    const headers = yield* Auth.toEffect(input.auth)({
      request: input.request,
      method: "POST",
      url: parts.url,
      body: parts.bodyText,
      headers: parts.headers,
    })
    return { ...parts, headers }
  })

export interface HttpJsonInput<_Body, Frame> {
  readonly framing: Framing.Definition<Frame>
}

export type HttpJsonPatch<Body, Frame> = Partial<HttpJsonInput<Body, Frame>>

export interface HttpJsonTransport<Body, Frame> extends Transport<Body, HttpPrepared<Frame>, Frame> {
  readonly with: (patch: HttpJsonPatch<Body, Frame>) => HttpJsonTransport<Body, Frame>
}

// Capture the signed payload before any executor or caller middleware can replace it.
function verifySignedPost(
  url: string,
  headers: Headers.Headers,
  payload: () => Uint8Array,
): HttpMiddleware | undefined {
  const signature = headers.authorization
  if (!signature?.startsWith("AWS4-HMAC-SHA256 ")) return undefined
  const signedHeaders = /SignedHeaders=([^,]+)/.exec(signature)?.[1]?.split(";") ?? []
  const bytes = Uint8Array.from(payload())
  return (final, send) =>
    Effect.gen(function* () {
      const web = yield* HttpClientRequest.toWeb(final)
      const body = final.body._tag === "Uint8Array" ? final.body.body : undefined
      if (
        web.method !== "POST" ||
        web.url !== url ||
        final.headers.authorization !== signature ||
        final.headers["content-encoding"] !== headers["content-encoding"] ||
        signedHeaders.some((key) => final.headers[key] !== headers[key]) ||
        body?.length !== bytes.length ||
        !bytes.every((byte, i) => byte === body[i])
      )
        return yield* Effect.fail(new Error("Signed HTTP request changed after signing"))
      return yield* send(final)
    })
}

export const httpJson = <Body, Frame>(input: HttpJsonInput<Body, Frame>): HttpJsonTransport<Body, Frame> => ({
  id: "http-json",
  with: (patch) => httpJson({ ...input, ...patch }),
  prepare: (prepareInput) =>
    Effect.gen(function* () {
      const parts = yield* unsignedParts(prepareInput)
      const request = yield* ProviderShared.jsonPostEffect({
        url: parts.url,
        body: parts.bodyText,
        headers: parts.headers,
        encoding: prepareInput.request.http?.encoding,
      })
      const payload = request.body
      if (payload._tag !== "Uint8Array") return yield* ProviderShared.invalidRequest("Expected encoded JSON body")
      const headers = yield* Auth.toEffect(prepareInput.auth)({
        request: prepareInput.request,
        method: "POST",
        url: parts.url,
        body: parts.bodyText,
        get wireBody() {
          return payload.body
        },
        headers: request.headers,
      })
      return {
        request: HttpClientRequest.post(parts.url, { headers, body: payload }),
        framing: input.framing,
        middleware: RequestExecutor.composeMiddleware(
          prepareInput.middleware,
          verifySignedPost(parts.url, headers, () => payload.body),
        ),
      }
    }),
  execute: (prepared, request, runtime) =>
    Effect.gen(function* () {
      const response = yield* RequestExecutor.withTimeout(
        RequestExecutor.withTls(runtime.http.execute, request.http?.tls),
        request.timeout,
      )(prepared.request, prepared.middleware)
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
