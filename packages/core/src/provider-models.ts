export * as ProviderModels from "./provider-models.js"

import { makeLocationNode } from "@opencode/util/effect/app-node"
import { httpClient } from "@opencode/util/effect/app-node-platform"
import { Context, Effect, Layer, Option, Schema } from "effect"
import { HttpClient, HttpClientRequest, HttpClientResponse } from "effect/http"
import type { Credential } from "./credential.js"
import { Integration } from "./integration.js"
import { Model } from "./model.js"
import { Provider } from "./provider.js"

/** A model the provider's own API lists, before OpenCode resolves it against the catalog and config. */
export type RemoteModel = { readonly id: string; readonly name?: string }

/** The provider's package or settings leave OpenCode no endpoint to ask for its models. */
export class UnsupportedError extends Schema.TaggedError<UnsupportedError>()("ProviderModels.UnsupportedError", {
  providerID: Schema.String,
  package: Schema.String,
  message: Schema.String,
}) {}

/** The provider answered the model list request with an error or an unrecognized body. */
export class RequestError extends Schema.TaggedError<RequestError>()("ProviderModels.RequestError", {
  providerID: Schema.String,
  message: Schema.String,
  status: Schema.optional(Schema.Int),
}) {}

export interface Interface {
  /** The models the provider's API lists now. Only providers with a base URL can answer. */
  readonly list: (providerID: Provider.ID) => Effect.Effect<readonly RemoteModel[], UnsupportedError | RequestError>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/ProviderModels") {}

const OpenAIModels = Schema.Struct({
  data: Schema.Array(Schema.Struct({ id: Schema.String, name: Schema.optional(Schema.String) })),
})

const GoogleModels = Schema.Struct({
  models: Schema.Array(Schema.Struct({ name: Schema.String, displayName: Schema.optional(Schema.String) })),
})

export const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const providers = yield* Provider.Service
    const models = yield* Model.Service
    const integrations = yield* Integration.Service
    const http = yield* HttpClient.HttpClient

    const list = Effect.fn("ProviderModels.list")(function* (providerID: Provider.ID) {
      const provider = yield* providers.get(providerID)
      const settings = provider?.settings ?? {}
      const configured = typeof settings.baseURL === "string" ? settings.baseURL : undefined
      // Catalog providers keep their API URL on each model instead of the provider settings.
      const catalog = (yield* models.all()).find((model) => model.providerID === providerID)?.settings?.baseURL
      const baseURL = configured ?? (typeof catalog === "string" ? catalog : undefined)
      const packageName = provider?.package ?? ""
      if (!baseURL)
        return yield* new UnsupportedError({
          providerID,
          package: packageName,
          message: `Provider ${providerID} has no base URL to list models from`,
        })

      const connection = yield* integrations.connection.active(
        provider?.integrationID ?? Integration.ID.make(providerID),
      )
      const credential = connection
        ? yield* integrations.connection.resolve(connection).pipe(Effect.orElseSucceed(() => undefined))
        : undefined
      const configuredKey = typeof settings.apiKey === "string" && settings.apiKey !== "" ? settings.apiKey : undefined
      const auth = authHeaders(packageName, credential, configuredKey)
      // Config headers win, so a gateway that takes its own auth header keeps working.
      const headers = { ...auth, ...provider?.headers }

      const request = HttpClientRequest.get(`${baseURL.replace(/\/+$/, "")}/models`).pipe(
        HttpClientRequest.acceptJson,
        HttpClientRequest.setHeaders(headers),
      )
      const response = yield* HttpClient.withScope(http)
        .execute(request)
        .pipe(
          Effect.flatMap((response) => read(response, providerID, packageName)),
          Effect.scoped,
          Effect.timeout("15 seconds"),
          Effect.mapError((error) =>
            error instanceof RequestError || error instanceof UnsupportedError
              ? error
              : new RequestError({ providerID, message: `Could not reach ${providerID}: ${error.message}` }),
          ),
        )
      return response
    })

    return Service.of({ list })
  }),
)

export const node = makeLocationNode({
  service: Service,
  layer,
  deps: [Provider.node, Model.node, Integration.node, httpClient],
})

function authHeaders(packageName: string, credential: Credential.Value | undefined, configuredKey: string | undefined) {
  const key =
    credential?.type === "key" ? credential.key : credential?.type === "oauth" ? credential.access : configuredKey
  if (!key) return {}
  // Anthropic and Gemini authenticate their model list with their own headers rather than a bearer token.
  if (packageName.includes("anthropic")) return { "x-api-key": key, "anthropic-version": "2023-06-01" }
  if (packageName.includes("google")) return { "x-goog-api-key": key }
  return { Authorization: `Bearer ${key}` }
}

function read(response: HttpClientResponse.HttpClientResponse, providerID: Provider.ID, packageName: string) {
  const body = HttpClientResponse.schemaBodyJson(Schema.Unknown)(response).pipe(
    Effect.mapError(
      (error) =>
        new RequestError({
          providerID,
          status: response.status,
          message: `Provider ${providerID} returned HTTP ${response.status}: ${error.message}`,
        }),
    ),
  )
  if (response.status < 200 || response.status >= 300)
    return body.pipe(
      Effect.orElseSucceed(() => undefined),
      Effect.flatMap((body) =>
        Effect.fail(
          new RequestError({
            providerID,
            status: response.status,
            message: messageOf(body) ?? `Provider ${providerID} returned HTTP ${response.status}`,
          }),
        ),
      ),
    )
  return body.pipe(
    Effect.flatMap((body) => {
      const found = decodeModels(body)
      if (found) return Effect.succeed(found)
      return Effect.fail(
        new RequestError({
          providerID,
          status: response.status,
          message: `Provider ${providerID} returned a model list OpenCode does not understand`,
        }),
      )
    }),
  )
}

/** The provider's error text, which is more useful to the reader than the status alone. */
function messageOf(body: unknown) {
  if (typeof body !== "object" || body === null) return undefined
  const record = body as Record<string, unknown>
  const error = record.error
  if (typeof error === "string" && error.trim()) return error.trim()
  if (typeof error === "object" && error !== null) {
    const message = (error as Record<string, unknown>).message
    if (typeof message === "string" && message.trim()) return message.trim()
  }
  if (typeof record.message === "string" && record.message.trim()) return record.message.trim()
  const text = JSON.stringify(body)
  return text.length > 300 ? `${text.slice(0, 297)}...` : text
}

function decodeModels(body: unknown): readonly RemoteModel[] | undefined {
  const openai = Option.getOrUndefined(Schema.decodeUnknownOption(OpenAIModels)(body))
  if (openai) return normalize(openai.data.map((model) => ({ id: model.id, name: model.name })))
  const google = Option.getOrUndefined(Schema.decodeUnknownOption(GoogleModels)(body))
  if (google)
    return normalize(
      google.models.map((model) => ({ id: model.name.replace(/^models\//, ""), name: model.displayName })),
    )
  // A provider that speaks a shape this version does not know is reported, never silently treated as empty.
  return undefined
}

function normalize(found: ReadonlyArray<{ id: string; name?: string | undefined }>) {
  const unique = new Map<string, RemoteModel>()
  for (const model of found) {
    const id = model.id.trim()
    if (!id) continue
    const name = model.name?.trim()
    unique.set(id, { id, ...(name && name !== id ? { name } : {}) })
  }
  return Array.from(unique.values()).sort((a, b) => a.id.localeCompare(b.id))
}
