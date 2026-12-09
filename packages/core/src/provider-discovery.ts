export * as ProviderDiscovery from "./provider-discovery.js"

import { Effect, Option, Schema } from "effect"
import { HttpClient, HttpClientRequest } from "effect/http"
import { ProviderDiscovery as Contract } from "@opencode/schema/provider-discovery"

export class DiscoveryError extends Schema.TaggedError<DiscoveryError>()("ProviderDiscovery.DiscoveryError", {
  message: Schema.String,
}) {}

const decodePage = Schema.decodeUnknownOption(
  Schema.Struct({
    data: Schema.Array(
      Schema.Struct({
        id: Schema.NonEmptyString,
        display_name: Schema.optional(Schema.NullOr(Schema.String)),
      }),
    ),
    has_more: Schema.optional(Schema.NullOr(Schema.Boolean)),
    last_id: Schema.optional(Schema.NullOr(Schema.String)),
  }),
)

const decodeErrorMessage = Schema.decodeUnknownOption(
  Schema.Struct({
    error: Schema.Union([Schema.String, Schema.Struct({ message: Schema.String })]),
  }),
)

// Anthropic pages its list; a gateway that keeps saying there is more must not loop forever.
const maxPages = 20

/**
 * Lists the models an OpenAI- or Anthropic-compatible endpoint serves, from `GET {baseURL}/models`.
 * It runs on the server, so the browser's CORS rules don't stop a client from reading any provider's list.
 */
export const discover = Effect.fn("ProviderDiscovery.discover")(function* (input: Contract.Input) {
  const http = yield* HttpClient.HttpClient
  const endpoint = `${input.baseURL.trim().replace(/\/+$/u, "")}/models`
  const authorize = (request: HttpClientRequest.HttpClientRequest) => {
    if (input.api === "anthropic")
      return request.pipe(
        HttpClientRequest.setHeader("anthropic-version", "2023-06-01"),
        input.key ? HttpClientRequest.setHeader("x-api-key", input.key) : (value) => value,
      )
    return input.key ? request.pipe(HttpClientRequest.bearerToken(input.key)) : request
  }

  const page = Effect.fnUntraced(function* (after: string | undefined) {
    const request = HttpClientRequest.get(endpoint).pipe(
      HttpClientRequest.acceptJson,
      input.api === "anthropic"
        ? HttpClientRequest.setUrlParams({ limit: "1000", ...(after ? { after_id: after } : {}) })
        : (value) => value,
      authorize,
    )
    const response = yield* http
      .execute(request)
      .pipe(
        Effect.timeout("15 seconds"),
        Effect.mapError(
          (cause) => new DiscoveryError({ message: `Could not reach ${endpoint}: ${cause.message}` }),
        ),
      )
    const body = yield* response.json.pipe(Effect.orElseSucceed((): unknown => undefined))
    if (response.status < 200 || response.status >= 300) {
      const detail = Option.match(decodeErrorMessage(body), {
        onNone: () => undefined,
        onSome: ({ error }) => (typeof error === "string" ? error : error.message),
      })
      return yield* new DiscoveryError({
        message: `${endpoint} returned HTTP ${response.status}${detail ? `: ${detail}` : ""}`,
      })
    }
    const decoded = decodePage(body)
    if (Option.isNone(decoded))
      return yield* new DiscoveryError({ message: `${endpoint} did not return a model list` })
    return decoded.value
  })

  const collect = (after: string | undefined, found: Contract.Model[], remaining: number): Effect.Effect<Contract.Model[], DiscoveryError> =>
    page(after).pipe(
      Effect.flatMap((current) => {
        const next = [
          ...found,
          ...current.data.map((item) => (item.display_name ? { id: item.id, name: item.display_name } : { id: item.id })),
        ]
        return input.api === "anthropic" && current.has_more && current.last_id && remaining > 1
          ? collect(current.last_id, next, remaining - 1)
          : Effect.succeed(next)
      }),
    )

  const models = yield* collect(undefined, [], maxPages)
  return [...new Map(models.map((model) => [model.id, model])).values()].toSorted((a, b) =>
    a.id.localeCompare(b.id),
  )
})
