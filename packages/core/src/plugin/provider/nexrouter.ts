import { define } from "@opencode/plugin/effect/plugin"
import { Effect, Option, Result, Schema } from "effect"
import { HttpClient, HttpClientRequest, HttpClientResponse } from "effect/http"
import { App } from "../../app.js"
import { Config } from "../../config.js"
import { Identity } from "../../identity.js"
import { Integration } from "../../integration.js"
import { IntegrationConnection } from "../../integration/connection.js"
import { Model } from "../../model.js"
import { Provider } from "../../provider.js"
import { SharedCache } from "../../shared-cache.js"
import { Variant } from "../../variant.js"
import type { PluginInternal } from "../internal.js"
import { catalogModel, chatAuth, configuration, filterStatus, fingerprint, Rejected, watch } from "./gateway.js"
import { ProviderRefresh } from "./refresh.js"

const providerID = Provider.ID.make("nexrouter")
const integrationID = Integration.ID.make("nexrouter")
const modelPackage = "@opencode/ai/providers/openai-compatible"
const keyEnv = ["NEXROUTER_API_KEY"]
const baseURLEnv = "NEXROUTER_BASE_URL"
// NexRouter's OpenAI-compatible API lives under `/v1` on its API host.
const defaultBaseURL = "https://api.nexrouter.ai/v1"
const maxPages = 20

const Page = Schema.Struct({
  data: Schema.Array(Schema.Unknown),
  has_more: Schema.optional(Schema.NullOr(Schema.Boolean)),
  last_id: Schema.optional(Schema.NullOr(Schema.String)),
})
const decodeListed = Schema.decodeUnknownOption(Schema.Struct({ id: Schema.NonEmptyString }))
// NexRouter's refusals carry OpenAI's `error.message`.
const decodeRefusal = Schema.decodeUnknownOption(
  Schema.fromJsonString(
    Schema.Struct({
      message: Schema.optional(Schema.String),
      error: Schema.optional(Schema.Struct({ message: Schema.String })),
    }),
  ),
)

export const NexRouterPlugin = define({
  id: "opencode.provider.nexrouter",
  effect: Effect.fn(function* (ctx) {
    const config = yield* Effect.serviceOption(Config.Service)
    const providers = yield* Provider.Service
    const identities = yield* Identity.Service
    const cache = yield* SharedCache.Service
    const http = yield* HttpClient.HttpClient
    const providerConfig = configuration(config, providers, providerID)
    const readConfigured = Effect.fnUntraced(function* () {
      const entries = Option.isSome(config) ? yield* config.value.entries() : []
      return {
        ...(yield* providerConfig.read(entries)),
        // Their IDs, and the model each one names, so the catalog lookup below sees them before config overlays them.
        models: new Map(
          entries.flatMap((entry) =>
            entry.type === "document"
              ? Object.entries(entry.info.providers?.[providerID]?.models ?? {}).map(
                  ([id, model]) => [id, model.modelID ?? id] as const,
                )
              : [],
          ),
        ),
      }
    })
    const configured = yield* readConfigured()
    // Chat requests fall back to the provider's configured key and headers without a connection.
    const requestAuth = () => providerConfig.auth(configured)

    // Registered before the first discovery, so it already sees a key from NEXROUTER_API_KEY.
    yield* ctx.integration.transform((editor) => {
      editor.update(integrationID, (integration) => {
        integration.name = "NexRouter"
      })
      editor.method.update({
        integrationID,
        method: { type: "key", label: "NexRouter API key" },
      })
      editor.method.update({ integrationID, method: { type: "env", names: keyEnv } })
    })

    const discovered = yield* ProviderRefresh.start({
      integrationID,
      initial: undefined as
        | { readonly key: string; readonly baseURL: string; readonly discovered: readonly string[] }
        | undefined,
      active: ctx.integration.connection.active(integrationID),
      reload: ctx.provider.reload(),
      load: Effect.fn("NexRouterPlugin.load")(function* (current, options) {
        const connection = yield* ctx.integration.connection.active(integrationID)
        const request = yield* requestAuth()
        // As in chat: a provider that names an identity sends its token and never a saved key, and `{identity:<id>}`
        // in a header value is filled with that identity's token.
        const named = request.identity
        const auth = yield* chatAuth(ctx, identities, {
          integrationID,
          identity: named,
          headers: request.headers,
          apiKey: request.apiKey,
          connection,
        }).pipe(Effect.result)
        // Without a sign-in for the identity, chat asks for one, so the discovered models go until it signs in again.
        // Any other failure fails chat too, so the list stays as it was.
        if (Result.isFailure(auth))
          return {
            connection,
            value:
              auth.failure instanceof Identity.SignInRequiredError || auth.failure instanceof Identity.NotFoundError
                ? undefined
                : current,
            poll: true,
          }
        // Config overlays the provider's settings after this plugin, so it also wins for discovery.
        const baseURL = resolveBaseURL(configured.settings?.baseURL ?? process.env[baseURLEnv])
        // Without any credential there is no key to list models for, and polling an endpoint that only answers 401
        // would repeat forever. Connecting or setting the key reloads through the watch below and the switch.
        const authed =
          named !== undefined ||
          auth.success.secret !== "" ||
          Object.keys(auth.success.headers).some((header) => header.toLowerCase() === "authorization")
        if (!authed) return { connection, value: undefined, poll: false }
        const key = `nexrouter:${IntegrationConnection.key(connection) ?? "settings"}:${auth.success.secret}:${fingerprint(JSON.stringify(request.headers))}:${baseURL}`
        const previous = current?.key === key ? current : undefined
        const models = yield* cache
          .get({
            key,
            ...options,
            load: fetchModels(http, baseURL, auth.success.headers, ctx.app),
            keep: (error) => !(error instanceof Rejected),
          })
          .pipe(Effect.result)
        // A rejected key asks for a new one in /connect; an unreachable gateway leaves the connection as it was.
        const refused = Result.isFailure(models) && models.failure instanceof Rejected ? models.failure : undefined
        if (connection && !named && (Result.isSuccess(models) || refused))
          yield* ctx.integration.connection.status({
            integrationID,
            connection,
            status: refused ? { status: "needs_auth", message: refused.message } : undefined,
          })
        return {
          connection,
          value: {
            key,
            baseURL,
            // A refused key's discovered models go, but configured ones stay so their requests show why. Any other
            // failure keeps the last good list.
            discovered: Result.isSuccess(models) ? models.success : refused ? [] : (previous?.discovered ?? []),
          },
          poll: true,
        }
      }),
    })

    const inputs = Effect.fnUntraced(function* () {
      const request = yield* requestAuth()
      const connection = yield* ctx.integration.connection.active(integrationID)
      return [
        resolveBaseURL(configured.settings?.baseURL),
        request.identity,
        IntegrationConnection.key(connection),
        fingerprint(request.apiKey),
        fingerprint(JSON.stringify(request.headers)),
      ].join(":")
    })
    yield* watch(ctx, {
      configured,
      read: readConfigured(),
      auth: requestAuth(),
      inputs: inputs(),
      models: (configured) => JSON.stringify([...configured.models]),
      refresh: discovered.refresh,
    })

    yield* ctx.provider.transform((editor) => {
      const state = discovered.current
      // Configured models need NexRouter's package before the first discovery ends, so the configured or default URL
      // stands in until then.
      const baseURL = state?.baseURL ?? resolveBaseURL(configured.settings?.baseURL ?? process.env[baseURLEnv])
      const ids = new Map([...(state?.discovered ?? []).map((id) => [id, id] as const), ...configured.models])
      if (ids.size === 0) return
      editor.update(providerID, (provider) => {
        provider.name = "NexRouter"
        provider.integrationID = integrationID
        provider.package = modelPackage
        // Discovery succeeded, so the provider works without a stored key too, as it does from the environment.
        if (state && state.discovered.length > 0) provider.activation = "enabled"
        provider.settings = { ...provider.settings, baseURL, provider: providerID }
      })
      for (const [id, target] of ids) {
        const known = catalogModel(editor, target, providerID)
        editor.models.update(providerID, id, (model) => {
          model.modelID = Model.ID.make(target)
          model.name = known?.name ?? id
          if (!known) return
          model.type = known.type
          model.family = known.family
          model.time = { ...known.time }
          model.limit = { ...known.limit }
          // NexRouter speaks chat completions to every upstream, so only what that API carries is kept: no freeform
          // tools, and text and images in.
          model.capabilities = {
            tools: known.capabilities.tools,
            input: known.capabilities.input.filter((input) => input === "text" || input === "image"),
            output: ["text"],
            ...(known.capabilities.temperature === undefined ? {} : { temperature: known.capabilities.temperature }),
          }
          model.variants =
            known.variants.length > 0
              ? [
                  ...Variant.resolve({ ...model, package: modelPackage }, [
                    { type: "effort", values: known.variants.map((variant) => variant.id) },
                  ]),
                ]
              : []
        })
      }
    })
  }),
} satisfies PluginInternal.InternalPlugin)

// Both spellings of the address name the same API, with or without `/v1`, and a full chat completions endpoint is
// trimmed back to the base URL the package appends to.
function resolveBaseURL(input: unknown) {
  if (typeof input !== "string" || !input.trim()) return defaultBaseURL
  const url = URL.parse(input.trim())
  if (!url || (url.protocol !== "http:" && url.protocol !== "https:")) return defaultBaseURL
  const path = `${url.origin}${url.pathname}`
    .replace(/\/+$/, "")
    .replace(/\/chat\/completions$/, "")
    .replace(/\/v1$/, "")
  return `${path}/v1`
}

function fetchModels(
  http: HttpClient.HttpClient,
  baseURL: string,
  headers: Readonly<Record<string, string>>,
  app: App.Info,
) {
  const get = (cursor: string | undefined) =>
    http
      .execute(
        HttpClientRequest.get(`${baseURL}/models`).pipe(
          HttpClientRequest.acceptJson,
          HttpClientRequest.setHeader("User-Agent", App.useragent(app)),
          HttpClientRequest.setHeaders(headers),
          (request) => (cursor ? HttpClientRequest.setUrlParam(request, "after", cursor) : request),
        ),
      )
      .pipe(
        Effect.flatMap((response) =>
          filterStatus(response, "NexRouter rejected the API key", (body) => {
            const detail = Option.getOrUndefined(decodeRefusal(body))
            return detail?.error?.message ?? detail?.message
          }),
        ),
        Effect.flatMap(HttpClientResponse.schemaBodyJson(Page)),
        Effect.timeout("15 seconds"),
      )
  return Effect.gen(function* () {
    const found = new Map<string, string>()
    for (let count = 0, cursor: string | undefined; count < maxPages; count++) {
      const page = yield* get(cursor)
      const before = found.size
      for (const raw of page.data) {
        const item = Option.getOrUndefined(decodeListed(raw))
        if (item) found.set(item.id, item.id)
      }
      cursor = page.has_more ? (page.last_id ?? Array.from(found.keys()).at(-1)) : undefined
      if (!cursor || found.size === before) break
    }
    return Array.from(found.values())
  })
}
