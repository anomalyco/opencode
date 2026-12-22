import { Effect } from "effect"
import { Headers, type HttpClientRequest } from "effect/http"
import { Auth } from "./auth.js"
import { Endpoint } from "./endpoint.js"
import type { HttpMiddleware, Interface } from "./executor-service.js"
import { RequestExecutor } from "./executor.js"
import type { TransportPrepareInput } from "./transport/index.js"
import { ProviderShared } from "../protocols/shared.js"
import { mergeJsonRecords, type LLMRequest, type RequestHttpOptions } from "../schema/index.js"

type Execute = Interface["execute"]

const bodyWithOverlay = <Body>(body: Body, request: LLMRequest, encodeBody: (body: Body) => string) => {
  if (request.http?.body === undefined) return Effect.succeed({ jsonBody: body, bodyText: encodeBody(body) })
  if (!ProviderShared.isRecord(body))
    return ProviderShared.invalidRequest("http.body can only overlay JSON object request bodies")
  const overlaid = mergeJsonRecords(body, request.http.body) ?? {}
  return Effect.succeed({ jsonBody: overlaid, bodyText: ProviderShared.encodeJson(overlaid) })
}

export const jsonParts = <Body>(input: TransportPrepareInput<Body>) =>
  Effect.gen(function* () {
    const endpoint = Endpoint.applyQuery(
      yield* Endpoint.render(input.endpoint, { request: input.request, body: input.body }),
      input.request.http?.query,
    )
    const url = endpoint.toString()
    const body = yield* bodyWithOverlay(input.body, input.request, input.encodeBody)
    const headers = yield* Auth.toEffect(input.auth)({
      request: input.request,
      method: "POST",
      url,
      body: body.bodyText,
      headers: Headers.fromInput({
        ...(typeof input.headers === "function" ? input.headers({ request: input.request }) : input.headers),
        ...input.request.http?.headers,
      }),
    })
    return { url, jsonBody: body.jsonBody, bodyText: body.bodyText, headers }
  })

export const prepareJson = <Body>(input: TransportPrepareInput<Body>) =>
  jsonParts(input).pipe(
    Effect.flatMap((parts) =>
      ProviderShared.jsonPostEffect({
        url: parts.url,
        body: parts.bodyText,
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
