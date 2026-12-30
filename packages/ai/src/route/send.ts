import { Effect } from "effect"
import { Headers, type HttpClientRequest } from "effect/http"
import { Auth } from "./auth.js"
import { Endpoint } from "./endpoint.js"
import type { HttpMiddleware, Interface } from "./executor-service.js"
import { RequestExecutor } from "./executor.js"
import type { TransportPrepareInput } from "./transport/index.js"
import { ProviderShared } from "../protocols/shared.js"
import { mergeJsonRecords, type TextRequest, type RequestHttpOptions } from "../schema/index.js"

type Execute = Interface["execute"]

const bodyWithOverlay = <Body>(body: Body, request: TextRequest, encodeBody: (body: Body) => string) => {
  if (request.http?.body === undefined) return Effect.succeed({ jsonBody: body, encode: () => encodeBody(body) })
  if (!ProviderShared.isRecord(body))
    return ProviderShared.invalidRequest("http.body can only overlay JSON object request bodies")
  const overlaid = mergeJsonRecords(body, request.http.body) ?? {}
  return Effect.succeed({ jsonBody: overlaid, encode: () => ProviderShared.encodeJson(overlaid) })
}

export const jsonParts = <Body>(input: TransportPrepareInput<Body>, options?: { readonly deferBody?: boolean }) =>
  Effect.gen(function* () {
    const endpoint = Endpoint.applyQuery(
      yield* Endpoint.render(input.endpoint, { request: input.request, body: input.body }),
      input.request.http?.query,
    )
    const url = endpoint.toString()
    const body = yield* bodyWithOverlay(input.body, input.request, input.encodeBody)
    let encoded: string | undefined
    const bodyText = () => {
      if (encoded === undefined) encoded = body.encode()
      return encoded
    }
    const eager = !options?.deferBody || Auth.needsBody(input.auth)
    const headers = yield* signedHeaders(input, url, eager ? bodyText() : "")
    return { url, jsonBody: body.jsonBody, bodyText, headers }
  })

/** Request headers with auth applied for exactly `bodyText`, which a signing scheme covers. */
export const signedHeaders = <Body>(input: TransportPrepareInput<Body>, url: string, bodyText: string) =>
  Auth.toEffect(input.auth)({
    request: input.request,
    method: "POST",
    url,
    body: bodyText,
    headers: Headers.fromInput({ ...input.headers?.({ request: input.request }), ...input.request.http?.headers }),
  })

export const prepareJson = <Body>(input: TransportPrepareInput<Body>) =>
  jsonParts(input).pipe(
    Effect.flatMap((parts) =>
      ProviderShared.jsonPostEffect({
        url: parts.url,
        body: parts.bodyText(),
        headers: parts.headers,
        encoding: input.request.http?.encoding,
      }),
    ),
  )

export const execute = (base: Execute, http: Pick<RequestHttpOptions, "tls" | "timeout"> | undefined): Execute =>
  RequestExecutor.withTimeout(RequestExecutor.withTls(base, http?.tls), http?.timeout)

export const run = (
  base: Execute,
  request: HttpClientRequest.HttpClientRequest,
  http: Pick<RequestHttpOptions, "tls" | "timeout" | "fetch"> | undefined,
  middleware?: HttpMiddleware,
) => execute(base, http)(request, RequestExecutor.withFetch(http?.fetch, middleware))

export * as Send from "./send.js"
