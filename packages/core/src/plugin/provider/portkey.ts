import { define } from "@opencode/plugin/effect/plugin"
import { Form } from "@opencode/schema/form"
import { Effect, Option, Result, Schema, Stream } from "effect"
import { HttpClient, HttpClientRequest, HttpClientResponse } from "effect/http"
import { App } from "../../app.js"
import { Config } from "../../config.js"
import { Flag } from "../../flag.js"
import { Integration } from "../../integration.js"
import { IntegrationConnection } from "../../integration/connection.js"
import { Model } from "../../model.js"
import { Provider } from "../../provider.js"
import { SharedCache } from "../../shared-cache.js"
import { Variant } from "../../variant.js"
import type { PluginInternal } from "../internal.js"
import { foldSettings } from "./configured.js"
import { activeCredential } from "./credential-settings.js"
import { ProviderRefresh } from "./refresh.js"

const providerID = Provider.ID.make("portkey")
const integrationID = Integration.ID.make("portkey")
const modelPackage = "@opencode/ai/providers/openai-compatible"
const cloud = "https://api.portkey.ai"
// The names Portkey's SDKs read.
const keyEnv = ["PORTKEY_API_KEY"]
const baseURLEnv = "PORTKEY_BASE_URL"
const keyHeader = "x-portkey-api-key"
// A Model Catalog lists every model its integrations enable, embeddings and media models included, and says nothing
// about their type. models.dev's type decides for a model it knows; these names leave out the rest.
const nonChat = /embed|rerank|moderation|whisper|transcribe|tts|dall-e|image-gen/i
// When several models.dev providers serve a model ID, its maker's entry has the limits and prices Portkey passes on.
const makers = ["openai", "anthropic", "google", "xai", "mistral", "deepseek"]
const maxPages = 50

const Listed = Schema.Struct({
  id: Schema.NonEmptyString,
  slug: Schema.optional(Schema.NullOr(Schema.String)),
  canonical_slug: Schema.optional(Schema.NullOr(Schema.String)),
})
const decodeListed = Schema.decodeUnknownOption(Listed)
const Page = Schema.Struct({
  data: Schema.Array(Schema.Unknown),
  total: Schema.optional(Schema.NullOr(Schema.Number)),
})
const decodeError = Schema.decodeUnknownOption(
  Schema.fromJsonString(
    Schema.Struct({
      message: Schema.optional(Schema.String),
      error: Schema.optional(Schema.Union([Schema.String, Schema.Struct({ message: Schema.optional(Schema.String) })])),
    }),
  ),
)

/** Portkey refused the key, a JWT in its place, or what it may do. */
class Rejected extends Schema.TaggedError<Rejected>()("Portkey.Rejected", {
  status: Schema.Number,
  reason: Schema.optional(Schema.String),
}) {
  override get message() {
    return `Portkey rejected the API key (HTTP ${this.status})${this.reason ? `: ${this.reason}` : ""}`
  }
}

type Listed = {
  readonly id: string
  /** The provider's own model IDs this one may go by, most specific first, to find it on models.dev. */
  readonly names: readonly string[]
}

const baseURLField = Form.StringField.make({
  type: "string",
  key: "baseURL",
  title: "Gateway URL, for a self-hosted Portkey gateway",
  placeholder: `${cloud}/v1`,
  pattern: "^https?://\\S+$",
})

export const PortkeyPlugin = define({
  id: "opencode.provider.portkey",
  effect: Effect.fn(function* (ctx) {
    if (!(yield* Flag.enabled("portkey"))) return
    const config = yield* Effect.serviceOption(Config.Service)
    const providers = yield* Provider.Service
    const cache = yield* SharedCache.Service
    const http = yield* HttpClient.HttpClient
    const readSettings = Effect.fnUntraced(function* () {
      return foldSettings(Option.isSome(config) ? yield* config.value.entries() : [], providerID, undefined)
    })
    const configured = { settings: yield* readSettings() }
    // Chat requests send the catalog provider's headers and fall back to its `settings.apiKey` without a connection, as
    // config and other plugins leave them, so discovery reads the same.
    const requestAuth = Effect.fnUntraced(function* () {
      const provider = yield* providers.get(providerID)
      return { headers: provider?.headers ?? {}, apiKey: configuredAPIKey(provider?.settings) }
    })

    const discovered = yield* ProviderRefresh.start({
      integrationID,
      initial: undefined as
        | { readonly key: string; readonly baseURL: string; readonly models: readonly Listed[] }
        | undefined,
      active: ctx.integration.connection.active(integrationID),
      reload: ctx.provider.reload(),
      load: Effect.fn("PortkeyPlugin.load")(function* (current, options) {
        // The connection is the one requests use: a saved key first, then the integration's env variables, which
        // include a configured provider's `env` list.
        const { connection, credential } = yield* activeCredential(ctx, integrationID)
        const request = yield* requestAuth()
        // Config overlays the provider's settings after this plugin, so it also wins for discovery.
        const explicit = resolveRoot(
          configured.settings?.baseURL ?? credential?.metadata?.baseURL ?? process.env[baseURLEnv],
        )
        const apiKey = credential?.type === "key" ? credential.key : request.apiKey
        // Portkey Cloud always needs a key, so without one or a gateway of its own this provider isn't in use.
        if (!apiKey && !explicit && !hasAuthHeader(request.headers))
          return { connection, value: undefined, poll: false }
        const root = explicit ?? cloud
        const key = `portkey:${IntegrationConnection.key(connection) ?? "settings"}:${fingerprint(apiKey)}:${fingerprint(JSON.stringify(request.headers))}:${root}`
        const previous = current?.key === key ? current : undefined
        const loaded = yield* cache
          .get({ key, ...options, load: fetchModels(http, root, { apiKey, headers: request.headers }, ctx.app) })
          .pipe(Effect.result)
        // A rejected key asks for a new one in /connect; an unreachable gateway leaves the connection as it was.
        const refused = Result.isFailure(loaded) && loaded.failure instanceof Rejected ? loaded.failure : undefined
        if (connection && (Result.isSuccess(loaded) || refused))
          yield* ctx.integration.connection.status({
            integrationID,
            connection,
            status: refused ? { status: "needs_auth", message: refused.message } : undefined,
          })
        if (Result.isFailure(loaded)) return { connection, value: previous, poll: true }
        return { connection, value: { key, baseURL: `${root}/v1`, models: loaded.success }, poll: true }
      }),
    })

    const inputs = Effect.fnUntraced(function* () {
      const request = yield* requestAuth()
      const connection = yield* ctx.integration.connection.active(integrationID)
      return [
        resolveRoot(configured.settings?.baseURL),
        IntegrationConnection.key(connection),
        fingerprint(request.apiKey),
        fingerprint(JSON.stringify(request.headers)),
      ].join(":")
    })
    const watched = { inputs: yield* inputs() }
    // Config's own plugin applies the provider's headers, key and env variables after this one starts, and again after
    // each config change, so discovery follows the catalog as well as the config.
    yield* ctx.event.subscribe({ types: ["config.updated", "provider.updated", "integration.updated"] }).pipe(
      Stream.runForEach(() =>
        Effect.gen(function* () {
          configured.settings = yield* readSettings()
          const next = yield* inputs()
          if (next === watched.inputs) return
          watched.inputs = next
          yield* ctx.integration.reload()
          yield* discovered.refresh
        }),
      ),
      Effect.forkScoped({ startImmediately: true }),
    )

    yield* ctx.integration.transform((editor) => {
      editor.update(integrationID, (integration) => {
        integration.name = "Portkey"
      })
      editor.method.update({
        integrationID,
        method: {
          type: "key",
          label: "Portkey API key",
          // A URL from config or the environment is used instead, so the form would only collect an ignored value.
          form:
            resolveRoot(configured.settings?.baseURL ?? process.env[baseURLEnv]) === undefined
              ? Form.Fields.make([baseURLField])
              : undefined,
        },
      })
      editor.method.update({ integrationID, method: { type: "env", names: keyEnv } })
    })

    // The package sends the key as a bearer token, which Portkey reads only without `x-portkey-api-key`, so the key
    // goes in both. `Authorization` stays for an open-source gateway, which forwards it to the model's provider.
    yield* ctx.session.hook(
      "http.request",
      (evt) =>
        Effect.sync(() => {
          const token = bearer(evt.request.headers.get("authorization"))
          if (token && !evt.request.headers.has(keyHeader)) evt.request.headers.set(keyHeader, token)
        }),
      { providerID },
    )

    yield* ctx.provider.transform((editor) => {
      const state = discovered.current
      if (!state || state.models.length === 0) return
      const known = catalog(editor.list())
      editor.update(providerID, (provider) => {
        provider.name = "Portkey"
        provider.integrationID = integrationID
        provider.package = modelPackage
        // Discovery succeeded, so the provider works without a stored key too, as with a key in its headers.
        provider.activation = "enabled"
        provider.settings = { ...provider.settings, baseURL: state.baseURL, provider: providerID }
      })
      for (const item of state.models) {
        const match = item.names.map((name) => known.get(name)).find((model) => model !== undefined)
        if (match ? match.type !== undefined && match.type !== "chat" : item.names.some((name) => nonChat.test(name)))
          continue
        const claude = item.names.some((name) => name.toLowerCase().includes("claude"))
        editor.models.update(providerID, item.id, (model) => {
          model.modelID = Model.ID.make(item.id)
          model.name = item.id
          // Without models.dev's word on a model, tools stay on so it can run an agent, and images stay off so a
          // text-only model never receives one. Config can say otherwise.
          model.capabilities = { tools: true, input: ["text"], output: ["text"] }
          // Portkey's own `/v1/models` says nothing of limits, capabilities or prices, so the model it routes to
          // on models.dev does.
          if (match) {
            const slug = item.id.startsWith("@") ? item.id.slice(0, item.id.indexOf("/")) : undefined
            model.name = slug ? `${match.name} (${slug})` : match.name
            if (match.family) model.family = match.family
            model.capabilities = {
              tools: match.capabilities.tools,
              input: [...match.capabilities.input],
              output: [...match.capabilities.output],
              ...(match.capabilities.temperature === undefined ? {} : { temperature: match.capabilities.temperature }),
            }
            model.limit = { ...match.limit }
            model.cost = structuredClone([...match.cost])
            model.time = { ...match.time }
            model.status = match.status
          }
          // Portkey passes Claude's `cache_control` breakpoints on to Anthropic, Bedrock and Vertex.
          if (claude) model.compatibility = { cacheFormat: "anthropic", ...model.compatibility }
          // Portkey's gateway maps OpenAI's `reasoning_effort` for OpenAI-style models; Claude takes its own
          // `thinking` parameter instead, which config can set.
          if (match && match.variants.length > 0 && !claude)
            model.variants = [...Variant.resolve({ ...model, package: modelPackage })]
        })
      }
    })
  }),
} satisfies PluginInternal.InternalPlugin)

function fetchModels(
  http: HttpClient.HttpClient,
  root: string,
  auth: { readonly apiKey: string | undefined; readonly headers: Readonly<Record<string, string>> },
  app: App.Info,
) {
  // Like a chat request after the hook above: the provider's headers, the key's bearer token over them, and Portkey's
  // own header with the same key unless the headers already name one.
  const page = (offset: number) =>
    http
      .execute(
        HttpClientRequest.get(`${root}/v1/models`).pipe(
          HttpClientRequest.acceptJson,
          HttpClientRequest.setHeader("User-Agent", App.useragent(app)),
          HttpClientRequest.setHeaders(auth.headers),
          (request) => (auth.apiKey ? HttpClientRequest.bearerToken(request, auth.apiKey) : request),
          (request) =>
            auth.apiKey && !hasHeader(auth.headers, keyHeader)
              ? HttpClientRequest.setHeader(request, keyHeader, auth.apiKey)
              : request,
          (request) => (offset > 0 ? HttpClientRequest.setUrlParam(request, "offset", String(offset)) : request),
        ),
      )
      .pipe(
        Effect.flatMap(
          Effect.fnUntraced(function* (response) {
            if (response.status !== 401 && response.status !== 403)
              return yield* HttpClientResponse.filterStatusOk(response)
            const text = yield* response.text.pipe(Effect.orElseSucceed(() => ""))
            return yield* new Rejected({ status: response.status, reason: reason(text) })
          }),
        ),
        Effect.flatMap(HttpClientResponse.schemaBodyJson(Page)),
        Effect.timeout("15 seconds"),
      )
  // The catalog pages its list and reports a `total`; a provider's own list, which Portkey proxies when the headers
  // name one, comes in one piece.
  return Effect.gen(function* () {
    const found = new Map<string, Listed>()
    for (let pages = 0, offset = 0; pages < maxPages; pages++) {
      const response = yield* page(offset)
      const before = found.size
      for (const item of response.data.flatMap((raw) => Option.toArray(decodeListed(raw))))
        found.set(item.id, { id: item.id, names: names(item) })
      offset += response.data.length
      if (typeof response.total !== "number" || found.size >= response.total || found.size === before) break
    }
    return Array.from(found.values())
  })
}

// A catalog ID is `@<integration slug>/<model>`; Portkey also reports the model's slug and canonical slug.
function names(item: typeof Listed.Type) {
  const bare = item.id.startsWith("@") && item.id.includes("/") ? item.id.slice(item.id.indexOf("/") + 1) : item.id
  return [item.slug, item.canonical_slug, bare].filter(
    (name, index, all): name is string => typeof name === "string" && name !== "" && all.indexOf(name) === index,
  )
}

// models.dev's models by the ID their provider calls them. A later entry wins, so the makers' come last.
function catalog(
  records: readonly { readonly provider: Provider.Info; readonly models: ReadonlyMap<string, Model.Info> }[],
) {
  const rank = (id: string) => {
    const index = makers.indexOf(id)
    return index === -1 ? makers.length : index
  }
  return new Map<string, Model.Info>(
    records
      .filter((record) => record.provider.id !== providerID)
      .toSorted((a, b) => rank(b.provider.id) - rank(a.provider.id))
      .flatMap((record) => Array.from(record.models.values(), (model) => [model.modelID, model] as const)),
  )
}

// Portkey answers `{ "message" }`; a gateway in front of it may answer OpenAI's `{ "error": { "message" } }`.
function reason(body: string) {
  const detail = Option.getOrUndefined(decodeError(body))
  return detail?.message ?? (typeof detail?.error === "string" ? detail.error : detail?.error?.message)
}

// Portkey normalizes its gateway URL with or without `/v1`, so both spellings name the same gateway.
function resolveRoot(input: unknown) {
  if (typeof input !== "string") return undefined
  const url = URL.parse(input.trim())
  if (!url || (url.protocol !== "http:" && url.protocol !== "https:")) return undefined
  return `${url.origin}${url.pathname}`.replace(/\/+$/, "").replace(/\/v1$/, "")
}

function hasHeader(headers: Readonly<Record<string, string>>, name: string) {
  return Object.keys(headers).some((key) => key.toLowerCase() === name)
}

function hasAuthHeader(headers: Readonly<Record<string, string>>) {
  return hasHeader(headers, keyHeader) || hasHeader(headers, "authorization")
}

function bearer(value: string | null) {
  const match = value?.match(/^Bearer\s+(\S+)$/i)
  return match?.[1]
}

function configuredAPIKey(settings: Provider.Settings | undefined) {
  return typeof settings?.apiKey === "string" && settings.apiKey !== "" ? settings.apiKey : undefined
}

function fingerprint(secret: string | undefined) {
  return secret ? SharedCache.fingerprint(secret) : ""
}
