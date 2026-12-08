import type { ProviderEditor } from "@opencode/plugin/effect/provider"
import { define } from "@opencode/plugin/effect/plugin"
import { Form } from "@opencode/schema/form"
import { Effect, Option, Result, Schema, Stream } from "effect"
import { HttpClient, HttpClientRequest, HttpClientResponse } from "effect/http"
import { App } from "../../app.js"
import { Config } from "../../config.js"
import { Credential } from "../../credential.js"
import { Flag } from "../../flag.js"
import { Integration } from "../../integration.js"
import { IntegrationConnection } from "../../integration/connection.js"
import { Model } from "../../model.js"
import { Provider } from "../../provider.js"
import { SharedCache } from "../../shared-cache.js"
import { Variant } from "../../variant.js"
import type { PluginInternal } from "../internal.js"
import { foldSettings } from "./configured.js"
import { ProviderRefresh } from "./refresh.js"

const providerID = Provider.ID.make("kong")
const integrationID = Integration.ID.make("kong")
const modelPackage = "@opencode/ai/providers/openai-compatible"
const keyEnv = ["KONG_API_KEY"]
const baseURLEnv = "KONG_BASE_URL"
// Kong's key-auth plugin reads the key from an `apikey` header unless the route's `key_names` name another.
const defaultKeyHeader = "apikey"
// The catalogs of the providers Kong's AI Proxy plugins route to, in the order a bare model ID is looked up.
const catalogs = [
  "openai",
  "anthropic",
  "google",
  "mistral",
  "deepseek",
  "xai",
  "cohere",
  "cerebras",
  "alibaba",
  "amazon-bedrock",
  "azure",
  "huggingface",
].map((id) => Provider.ID.make(id))

// Kong itself lists no models. A gateway that routes `GET <route>/models` to an OpenAI-style list, as Kong's own
// guides set up for clients that need one, answers with these.
const List = Schema.Struct({
  data: Schema.Array(Schema.Unknown),
})
const decodeListed = Schema.decodeUnknownOption(Schema.Struct({ id: Schema.NonEmptyString }))
// Kong's own refusals (key-auth, ACL, OpenID Connect) carry a top-level message; AI Proxy's and upstreams' use OpenAI's.
const decodeRefusal = Schema.decodeUnknownOption(
  Schema.fromJsonString(
    Schema.Struct({
      message: Schema.optional(Schema.String),
      error: Schema.optional(Schema.Struct({ message: Schema.String })),
    }),
  ),
)
// What AI Proxy answers for a body over its max_request_body_size, which a coding agent's first prompt exceeds on Kong
// versions that default it to 8 KB.
const unreadBody = "request body doesn't contain valid prompts"
const decodeMetadata = Schema.decodeUnknownOption(
  Schema.Struct({
    baseURL: Schema.optional(Schema.String),
    keyHeader: Schema.optional(Schema.String),
    models: Schema.optional(Schema.String),
  }),
)

const baseURLField = Form.StringField.make({
  type: "string",
  key: "baseURL",
  title: "Kong route URL",
  description: "The route's URL without /chat/completions",
  placeholder: "e.g. https://kong.example.com/openai",
  pattern: "^https?://\\S+$",
  required: true,
})
const keyHeaderField = Form.StringField.make({
  type: "string",
  key: "keyHeader",
  title: "Key header",
  description: "Where Kong's key-auth plugin looks for the key",
  pattern: "^[A-Za-z0-9_-]+$",
  default: defaultKeyHeader,
})
const modelsField = Form.StringField.make({
  type: "string",
  key: "models",
  title: "Model IDs",
  description: "Comma-separated; leave empty when the gateway lists its models at /models",
  placeholder: "e.g. gpt-5.4, claude-sonnet-4-6",
})

export const KongPlugin = define({
  id: "opencode.provider.kong",
  effect: Effect.fn(function* (ctx) {
    if (!(yield* Flag.enabled("kong"))) return
    const config = yield* Effect.serviceOption(Config.Service)
    const providers = yield* Provider.Service
    const cache = yield* SharedCache.Service
    const http = HttpClient.filterStatusOk(yield* HttpClient.HttpClient)
    const credentials = yield* Credential.Service
    const readConfig = Effect.fnUntraced(function* () {
      const entries = Option.isSome(config) ? yield* config.value.entries() : []
      return {
        settings: foldSettings(entries, providerID, undefined),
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
    const configured = yield* readConfig()
    // Chat requests send the catalog provider's headers, which config fills, and fall back to its `settings.apiKey`
    // without a connection, so discovery reads the same.
    const requestAuth = Effect.fnUntraced(function* () {
      const provider = yield* providers.get(providerID)
      return { headers: provider?.headers ?? {}, apiKey: configuredAPIKey(provider?.settings) }
    })
    // The key and the header it goes in: a saved or environment key first, then the provider's `settings.apiKey`.
    const keyAuth = Effect.fnUntraced(function* () {
      const connection = yield* ctx.integration.connection.active(integrationID)
      const credential = connection
        ? yield* ctx.integration.connection.resolve(connection).pipe(Effect.orElseSucceed(() => undefined))
        : undefined
      const request = yield* requestAuth()
      const key = credential?.type === "key" ? credential.key : request.apiKey
      return { connection, credential, headers: request.headers, key, header: keyHeader(credential) }
    })

    const discovered = yield* ProviderRefresh.start({
      integrationID,
      initial: undefined as
        | {
            readonly key: string
            readonly baseURL: string
            readonly listed: readonly string[]
            readonly discovered: readonly string[]
          }
        | undefined,
      active: ctx.integration.connection.active(integrationID),
      reload: ctx.provider.reload(),
      load: Effect.fn("KongPlugin.load")(function* (current, options) {
        const auth = yield* keyAuth()
        const metadata = Option.getOrUndefined(decodeMetadata(auth.credential?.metadata))
        // Config overlays the provider's settings after this plugin, so it also wins for discovery.
        const baseURL = resolveBaseURL(configured.settings?.baseURL ?? metadata?.baseURL ?? process.env[baseURLEnv])
        if (!baseURL) return { connection: auth.connection, value: undefined, poll: false }
        const headers = { ...auth.headers, ...(auth.key ? keyHeaders(auth.header, auth.key) : {}) }
        const key = `kong:${IntegrationConnection.key(auth.connection) ?? "settings"}:${fingerprint(JSON.stringify(headers))}:${baseURL}`
        const previous = current?.key === key ? current : undefined
        const models = yield* cache
          .get({ key, ...options, load: fetchModels(http, baseURL, headers, ctx.app) })
          .pipe(Effect.result)
        return {
          connection: auth.connection,
          value: {
            key,
            baseURL,
            listed: splitList(metadata?.models),
            // Most routes answer 400 or 404 here because nothing serves the list; their models come from /connect or config.
            discovered: Result.isSuccess(models) ? models.success : (previous?.discovered ?? []),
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
        IntegrationConnection.key(connection),
        fingerprint(request.apiKey),
        fingerprint(JSON.stringify(request.headers)),
      ].join(":")
    })
    const watched = { inputs: yield* inputs(), models: JSON.stringify([...configured.models]) }
    // Config's own plugin applies the provider's headers, key and env variables after this one starts, and again after
    // each config change, so discovery follows the catalog as well as the config.
    yield* ctx.event.subscribe({ types: ["config.updated", "provider.updated", "integration.updated"] }).pipe(
      Stream.runForEach(() =>
        Effect.gen(function* () {
          Object.assign(configured, yield* readConfig())
          const next = yield* inputs()
          const models = JSON.stringify([...configured.models])
          if (models !== watched.models) {
            watched.models = models
            yield* ctx.provider.reload()
          }
          if (next === watched.inputs) return
          watched.inputs = next
          yield* ctx.integration.reload()
          yield* discovered.refresh
        }),
      ),
      Effect.forkScoped({ startImmediately: true }),
    )

    yield* ctx.integration.transform((editor) => {
      const preset = resolveBaseURL(configured.settings?.baseURL ?? process.env[baseURLEnv])
      // Models listed in config need no answer here.
      const models = configured.models.size > 0 ? [] : [modelsField]
      editor.update(integrationID, (integration) => {
        integration.name = "Kong AI Gateway"
      })
      editor.method.update({
        integrationID,
        method: {
          type: "key",
          label: "Kong API key",
          // A URL from config or the environment is used instead, so the field would only collect an ignored value.
          form: preset
            ? Form.Fields.make([keyHeaderField, ...models])
            : Form.Fields.make([baseURLField, keyHeaderField, ...models]),
        },
      })
      editor.method.update({ integrationID, method: { type: "env", names: keyEnv } })
    })

    yield* ctx.provider.transform((editor) => {
      const state = discovered.current
      if (!state) return
      const ids = new Map([
        ...[...state.discovered, ...state.listed].map((id) => [id, id] as const),
        ...configured.models,
      ])
      if (ids.size === 0) return
      editor.update(providerID, (provider) => {
        provider.name = "Kong AI Gateway"
        provider.integrationID = integrationID
        provider.package = modelPackage
        // The gateway answered with its models, so it works without a stored key too, as a route without key-auth does.
        if (state.discovered.length > 0) provider.activation = "enabled"
        provider.settings = { ...provider.settings, baseURL: state.baseURL, provider: providerID }
      })
      for (const [id, target] of ids) {
        const known = lookup(editor, target)
        editor.models.update(providerID, id, (model) => {
          model.modelID = Model.ID.make(target)
          model.name = known?.name ?? id
          if (!known) return
          model.type = known.type
          model.family = known.family
          model.time = { ...known.time }
          model.limit = { ...known.limit }
          // Kong speaks chat completions to every upstream, so only what that API carries is kept: no freeform tools,
          // and text and images in.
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

    // The OpenAI-compatible package sends the key as `Authorization: Bearer`; key-auth reads it from its own header.
    // Only a key OpenCode knows is moved, so a token set in the provider's headers is left as it is. Saved keys other
    // than the active one count too: a session resolved before a switch still sends the key it resolved.
    yield* ctx.session.hook(
      "http.request",
      (event) =>
        Effect.gen(function* () {
          const authorization = event.request.headers.get("authorization")
          if (!authorization?.startsWith("Bearer ")) return
          const auth = yield* keyAuth()
          const saved = (yield* credentials.list(integrationID)).flatMap((item) =>
            item.value.type === "key" ? [{ key: item.value.key, header: keyHeader(item.value) }] : [],
          )
          const match = [...(auth.key ? [{ key: auth.key, header: auth.header }] : []), ...saved].find(
            (item) => authorization === `Bearer ${item.key}`,
          )
          if (!match || match.header === "authorization") return
          event.request.headers.delete("authorization")
          event.request.headers.set(match.header, match.key)
        }),
      { providerID },
    )
    yield* ctx.session.hook(
      "http.response",
      Effect.fn(function* (event) {
        const status = event.response.status
        if (status !== 400 && status !== 401 && status !== 403) return
        const body = Option.getOrUndefined(decodeRefusal(yield* Effect.promise(() => event.response.clone().text())))
        const message =
          status === 400
            ? body?.error?.message === unreadBody
              ? `Kong AI Gateway couldn't read the request (${unreadBody}). This usually means it was larger than the AI Proxy plugin's max_request_body_size, which older Kong versions set to 8 KB: raise it on the route.`
              : undefined
            : body?.message
              ? `Kong AI Gateway refused the request: ${body.message}. Check the key and the header it is sent in with /connect, or the token in the provider's headers.`
              : undefined
        if (!message) return
        // A new body, so the original's length and encoding no longer apply.
        const headers = new Headers(event.response.headers)
        headers.delete("content-length")
        headers.delete("content-encoding")
        event.response = Response.json({ error: { message } }, { status, headers })
      }),
      { providerID },
    )
  }),
} satisfies PluginInternal.InternalPlugin)

function fetchModels(
  http: HttpClient.HttpClient,
  baseURL: string,
  headers: Readonly<Record<string, string>>,
  app: App.Info,
) {
  return http
    .execute(
      HttpClientRequest.get(`${baseURL}/models`).pipe(
        HttpClientRequest.acceptJson,
        HttpClientRequest.setHeader("User-Agent", App.useragent(app)),
        HttpClientRequest.setHeaders(headers),
      ),
    )
    .pipe(
      Effect.flatMap(HttpClientResponse.schemaBodyJson(List)),
      Effect.map((list) => [
        ...new Set(list.data.flatMap((raw) => Option.toArray(decodeListed(raw)).map((item) => item.id))),
      ]),
      Effect.timeout("15 seconds"),
    )
}

// A model ID Kong routes is usually the upstream's own, sometimes prefixed with its provider (`openai/gpt-5.2`).
function lookup(editor: ProviderEditor, id: string) {
  const slash = id.indexOf("/")
  const prefix = slash > 0 ? Provider.ID.make(id.slice(0, slash)) : undefined
  const bare = slash > 0 ? id.slice(slash + 1) : id
  const order = prefix && catalogs.includes(prefix) ? [prefix, ...catalogs.filter((item) => item !== prefix)] : catalogs
  return [id, bare]
    .flatMap((candidate) => order.map((catalog) => editor.get(catalog)?.models.get(candidate)))
    .find((model) => model !== undefined && model.enabled)
}

function keyHeader(credential: Credential.Value | undefined) {
  const header = Option.getOrUndefined(decodeMetadata(credential?.metadata))?.keyHeader?.trim()
  return (header || defaultKeyHeader).toLowerCase()
}

function keyHeaders(header: string, key: string): Record<string, string> {
  return header === "authorization" ? { authorization: `Bearer ${key}` } : { [header]: key }
}

function splitList(value: string | undefined) {
  return [
    ...new Set(
      (value ?? "")
        .split(",")
        .map((item) => item.trim())
        .filter(Boolean),
    ),
  ]
}

// Kong routes match by path prefix and the package appends `/chat/completions`, so the route's URL is used as entered.
function resolveBaseURL(input: unknown) {
  if (typeof input !== "string") return undefined
  const url = URL.parse(input.trim())
  if (!url || (url.protocol !== "http:" && url.protocol !== "https:")) return undefined
  return `${url.origin}${url.pathname}`.replace(/\/+$/, "").replace(/\/chat\/completions$/, "")
}

function configuredAPIKey(settings: Provider.Settings | undefined) {
  return typeof settings?.apiKey === "string" && settings.apiKey !== "" ? settings.apiKey : undefined
}

function fingerprint(secret: string | undefined) {
  return secret ? SharedCache.fingerprint(secret) : ""
}
