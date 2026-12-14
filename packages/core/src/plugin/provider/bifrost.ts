import type { ProviderEditor } from "@opencode/plugin/effect/provider"
import { define } from "@opencode/plugin/effect/plugin"
import { Form } from "@opencode/schema/form"
import { Money } from "@opencode/schema/money"
import { Effect, Option, Result, Schema, Stream } from "effect"
import { HttpClient, HttpClientRequest, HttpClientResponse } from "effect/http"
import { App } from "../../app.js"
import { Bus } from "../../bus.js"
import { Config } from "../../config.js"
import { Credential } from "../../credential.js"
import { Flag } from "../../flag.js"
import { Identity } from "../../identity.js"
import { Integration } from "../../integration.js"
import { IntegrationConnection } from "../../integration/connection.js"
import { Model } from "../../model.js"
import { Provider } from "../../provider.js"
import { SharedCache } from "../../shared-cache.js"
import { Variant } from "../../variant.js"
import type { PluginInternal } from "../internal.js"
import { configuredAPIKey, foldProvider } from "./configured.js"
import { ProviderRefresh } from "./refresh.js"

const providerID = Provider.ID.make("bifrost")
const integrationID = Integration.ID.make("bifrost")
const modelPackage = "@opencode/ai/providers/openai-compatible"
const keyEnv = ["BIFROST_API_KEY"]
const baseURLEnv = "BIFROST_BASE_URL"
// Bifrost reads a virtual key from `x-bf-vk` before any other header, and only from there when it lacks the `sk-bf-`
// prefix. A bearer token stays free for an identity provider's token, which Bifrost Enterprise accepts.
const keyHeader = "x-bf-vk"
// Bifrost names a model `<provider>/<model>`. The providers whose name differs from their models.dev ID.
const catalogIDs: Record<string, string> = {
  bedrock: "amazon-bedrock",
  fireworks: "fireworks-ai",
  gemini: "google",
  "opencode-zen": "opencode",
  vertex: "google-vertex",
}
// When the provider's own catalog doesn't know a model, its maker's entry has the limits and capabilities.
const makers = ["openai", "anthropic", "google", "xai", "mistral", "deepseek"]
// A provider lists its embeddings and media models too. models.dev's type decides for a model it knows; these names
// leave out the rest.
const nonChat = /embed|rerank|moderation|whisper|transcri|tts|dall-e|image|audio|realtime|speech|container/i
const maxPages = 20

const Price = Schema.optional(Schema.NullOr(Schema.String))
const Count = Schema.optional(Schema.NullOr(Schema.Number))
const Listed = Schema.Struct({
  id: Schema.NonEmptyString,
  context_length: Count,
  max_input_tokens: Count,
  max_output_tokens: Count,
  architecture: Schema.optional(
    Schema.NullOr(
      Schema.Struct({
        input_modalities: Schema.optional(Schema.NullOr(Schema.Array(Schema.String))),
        output_modalities: Schema.optional(Schema.NullOr(Schema.Array(Schema.String))),
      }),
    ),
  ),
  pricing: Schema.optional(
    Schema.NullOr(
      Schema.Struct({
        prompt: Price,
        completion: Price,
        input_cache_read: Price,
        input_cache_write: Price,
      }),
    ),
  ),
})
type Listed = typeof Listed.Type
const decodeListed = Schema.decodeUnknownOption(Listed)
const Page = Schema.Struct({
  data: Schema.Array(Schema.Unknown),
  next_page_token: Schema.optional(Schema.NullOr(Schema.String)),
})
// Bifrost's refusals carry OpenAI's `error.message` and a `type` such as `virtual_key_required` or `access_blocked`.
const decodeRefusal = Schema.decodeUnknownOption(
  Schema.fromJsonString(
    Schema.Struct({
      type: Schema.optional(Schema.String),
      error: Schema.optional(Schema.Struct({ message: Schema.optional(Schema.String) })),
    }),
  ),
)

/** Bifrost refused the virtual key or token. */
class Rejected extends Schema.TaggedError<Rejected>()("Bifrost.Rejected", {
  status: Schema.Number,
  reason: Schema.optional(Schema.String),
}) {
  override get message() {
    return `Bifrost rejected the virtual key (HTTP ${this.status})${this.reason ? `: ${this.reason}` : ""}`
  }
}

const baseURLField = Form.StringField.make({
  type: "string",
  key: "baseURL",
  title: "Bifrost gateway URL",
  placeholder: "e.g. http://localhost:8080",
  pattern: "^https?://\\S+$",
  required: true,
})

export const BifrostPlugin = define({
  id: "opencode.provider.bifrost",
  effect: Effect.fn(function* (ctx) {
    if (!(yield* Flag.enabled("bifrost"))) return
    const config = yield* Effect.serviceOption(Config.Service)
    const bus = yield* Bus.Service
    const providers = yield* Provider.Service
    const identities = yield* Identity.Service
    const cache = yield* SharedCache.Service
    const http = yield* HttpClient.HttpClient
    const credentials = yield* Credential.Service
    const readConfigured = Effect.fnUntraced(function* () {
      const entries = Option.isSome(config) ? yield* config.value.entries() : []
      return {
        ...foldProvider(entries, providerID),
        // Models listed by hand, which need Bifrost's package even when discovery fails.
        models: entries.flatMap((entry) =>
          entry.type === "document" ? Object.keys(entry.info.providers?.[providerID]?.models ?? {}) : [],
        ),
      }
    })
    const configured = yield* readConfigured()
    // Chat requests send the catalog provider's headers and fall back to its `settings.apiKey` without a connection.
    // Config's own plugin puts them there only after this one starts, so until then they come from config directly.
    const requestAuth = Effect.fnUntraced(function* () {
      const provider = yield* providers.get(providerID)
      return {
        identity: provider?.experimental?.identity ?? configured.identity,
        headers: provider?.headers ?? configured.headers ?? {},
        apiKey:
          configured.env.map((name) => process.env[name]).find(Boolean) ??
          configuredAPIKey(provider?.settings) ??
          configuredAPIKey(configured.settings),
      }
    })
    // The key chat sends without an identity: the active saved or environment key, else the configured one.
    const activeKey = Effect.fnUntraced(function* () {
      const connection = yield* ctx.integration.connection.active(integrationID)
      const credential = connection
        ? yield* ctx.integration.connection.resolve(connection).pipe(Effect.orElseSucceed(() => undefined))
        : undefined
      return credential?.type === "key" ? credential.key : (yield* requestAuth()).apiKey
    })

    // Registered before the first discovery, so it already sees a key from BIFROST_API_KEY.
    yield* ctx.integration.transform((editor) => {
      editor.update(integrationID, (integration) => {
        integration.name = "Bifrost"
      })
      editor.method.update({
        integrationID,
        method: {
          type: "key",
          label: "Bifrost virtual key",
          // A URL from config or the environment is used instead, so the form would only collect an ignored value.
          form:
            resolveRoot(configured.settings?.baseURL ?? process.env[baseURLEnv]) === undefined
              ? Form.Fields.make([baseURLField])
              : undefined,
        },
      })
      editor.method.update({ integrationID, method: { type: "env", names: keyEnv } })
    })

    const discovered = yield* ProviderRefresh.start({
      integrationID,
      initial: undefined as
        | { readonly key: string; readonly baseURL: string; readonly models: readonly Listed[] }
        | undefined,
      active: ctx.integration.connection.active(integrationID),
      reload: ctx.provider.reload(),
      load: Effect.fn("BifrostPlugin.load")(function* (current, options) {
        const connection = yield* ctx.integration.connection.active(integrationID)
        const request = yield* requestAuth()
        // As in chat: a provider that names an identity sends its token and never a saved key, and `{identity:<id>}`
        // in a header value is filled with that identity's token.
        const named = request.identity
        const auth = yield* Effect.all({
          token: named ? identities.token(named) : Effect.succeed(undefined),
          headers: identities.headers(request.headers),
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
        // The connection is the one requests use: a saved key first, then the integration's env variables, which
        // include a configured provider's `env` list.
        const credential =
          !named && connection
            ? yield* ctx.integration.connection.resolve(connection).pipe(Effect.orElseSucceed(() => undefined))
            : undefined
        // Config overlays the provider's settings after this plugin, so it also wins for discovery. Bifrost is
        // self-hosted, so without a URL this provider isn't in use.
        const root = resolveRoot(
          configured.settings?.baseURL ?? credential?.metadata?.baseURL ?? process.env[baseURLEnv],
        )
        if (!root) return { connection, value: undefined, poll: false }
        const apiKey = named ? undefined : credential?.type === "key" ? credential.key : request.apiKey
        // What a chat request sends once the hook below has moved the key: a header that carries the identity's token
        // replaces the bearer token.
        const bearer = named && !Identity.referenced(request.headers).has(named) ? auth.success.token : undefined
        const headers = {
          ...(bearer ? Identity.bearer(auth.success.headers, bearer) : auth.success.headers),
          ...(apiKey ? { [keyHeader]: apiKey } : {}),
        }
        // An identity's token changes on every renewal, but the user it names stays the same.
        const secret = named ? `identity:${named}` : fingerprint(apiKey)
        const key = `bifrost:${IntegrationConnection.key(connection) ?? "settings"}:${secret}:${fingerprint(JSON.stringify(request.headers))}:${root}`
        const previous = current?.key === key ? current : undefined
        const loaded = yield* cache
          .get({ key, ...options, load: fetchModels(http, root, headers, ctx.app) })
          .pipe(Effect.result)
        // A rejected key asks for a new one in /connect; an unreachable gateway leaves the connection as it was.
        const refused = Result.isFailure(loaded) && loaded.failure instanceof Rejected ? loaded.failure : undefined
        if (connection && !named && (Result.isSuccess(loaded) || refused))
          yield* ctx.integration.connection.status({
            integrationID,
            connection,
            status: refused ? { status: "needs_auth", message: refused.message } : undefined,
          })
        // A refused key's models go, but the URL stays for the models config lists, so their requests show why.
        if (Result.isFailure(loaded))
          return { connection, value: refused ? { key, baseURL: `${root}/v1`, models: [] } : previous, poll: true }
        return { connection, value: { key, baseURL: `${root}/v1`, models: loaded.success }, poll: true }
      }),
    })

    const inputs = Effect.fnUntraced(function* () {
      const request = yield* requestAuth()
      const connection = yield* ctx.integration.connection.active(integrationID)
      return [
        resolveRoot(configured.settings?.baseURL),
        request.identity,
        IntegrationConnection.key(connection),
        fingerprint(request.apiKey),
        fingerprint(JSON.stringify(request.headers)),
      ].join(":")
    })
    const watched = { inputs: yield* inputs(), models: configured.models.join("\n") }
    // Config's own plugin applies the provider's headers, key and env variables after this one starts, and again after
    // each config change, so discovery follows the catalog as well as the config.
    yield* ctx.event.subscribe({ types: ["config.updated", "provider.updated", "integration.updated"] }).pipe(
      Stream.runForEach(() =>
        Effect.gen(function* () {
          Object.assign(configured, yield* readConfigured())
          const models = configured.models.join("\n")
          if (models !== watched.models) {
            watched.models = models
            yield* ctx.provider.reload()
          }
          const next = yield* inputs()
          if (next === watched.inputs) return
          watched.inputs = next
          yield* ctx.integration.reload()
          yield* discovered.refresh
        }),
      ),
      Effect.forkScoped({ startImmediately: true }),
    )
    // An identity keeps its sign-in under its own integration, so signing in or out of it switches no Bifrost credential.
    yield* bus.subscribe(Credential.Event.Switched).pipe(
      Stream.filterEffect((event) =>
        requestAuth().pipe(
          Effect.map(
            (request) =>
              request.identity !== undefined && event.data.integrationID === Identity.integrationID(request.identity),
          ),
        ),
      ),
      Stream.runForEach(() => discovered.refresh),
      Effect.forkScoped({ startImmediately: true }),
    )

    // The package sends the key as a bearer token, which Bifrost reads only with the `sk-bf-` prefix. Only a key
    // OpenCode knows is moved, so an identity's token or one set in the provider's headers is left as it is. Saved keys
    // other than the active one count too: a session resolved before a switch still sends the key it resolved.
    yield* ctx.session.hook(
      "http.request",
      (event) =>
        Effect.gen(function* () {
          const authorization = event.request.headers.get("authorization")
          if (!authorization?.startsWith("Bearer ")) return
          const active = yield* activeKey()
          const saved = (yield* credentials.list(integrationID)).flatMap((item) =>
            item.value.type === "key" ? [item.value.key] : [],
          )
          const match = [...(active ? [active] : []), ...saved].find((key) => authorization === `Bearer ${key}`)
          if (!match) return
          event.request.headers.delete("authorization")
          event.request.headers.set(keyHeader, match)
        }),
      { providerID },
    )
    // Bifrost's own wording points at its headers; these point at what to change in OpenCode.
    yield* ctx.session.hook(
      "http.response",
      Effect.fn(function* (event) {
        const status = event.response.status
        if (status !== 401 && status !== 403) return
        const body = Option.getOrUndefined(decodeRefusal(yield* Effect.promise(() => event.response.clone().text())))
        const reason = body?.error?.message?.replace(/\.$/, "")
        if (!body?.type || !reason) return
        const message =
          body.type === "virtual_key_required"
            ? "Bifrost requires a virtual key. Add one in /connect, set BIFROST_API_KEY, or set the provider's identity."
            : status === 401
              ? `Bifrost refused the request: ${reason}. Check the virtual key in /connect, or the header or token set in the provider's headers.`
              : // Bifrost knows the key but won't let it make this request, such as a model outside its allow-list; a new
                // key or sign-in from the same team wouldn't help.
                `Bifrost denied the request: ${reason}.`
        // A new body, so the original's length and encoding no longer apply.
        const headers = new Headers(event.response.headers)
        headers.delete("content-length")
        headers.delete("content-encoding")
        event.response = Response.json({ type: body.type, error: { message } }, { status, headers })
      }),
      { providerID },
    )

    yield* ctx.provider.transform((editor) => {
      const state = discovered.current
      const models = state?.models ?? []
      // Models listed in config need Bifrost's package before the first discovery ends, or after it fails, so the URL
      // from config or the environment stands in until then.
      const root = resolveRoot(configured.settings?.baseURL ?? process.env[baseURLEnv])
      const baseURL = state?.baseURL ?? (root ? `${root}/v1` : undefined)
      // A configured provider is Bifrost's even before discovery succeeds, or when it fails.
      if (configured.configured)
        editor.update(providerID, (provider) => {
          provider.name = "Bifrost"
          provider.integrationID = integrationID
        })
      if (!baseURL || (models.length === 0 && configured.models.length === 0)) return
      editor.update(providerID, (provider) => {
        provider.name = "Bifrost"
        provider.integrationID = integrationID
        provider.package = modelPackage
        // Discovery succeeded, so the provider works without a stored key too, as a gateway without enforced auth does.
        if (models.length > 0) provider.activation = "enabled"
        provider.settings = { ...provider.settings, baseURL, provider: providerID }
      })
      for (const item of models) {
        const slash = item.id.indexOf("/")
        const prefix = slash > 0 ? item.id.slice(0, slash) : undefined
        const bare = slash > 0 ? item.id.slice(slash + 1) : item.id
        const known = lookup(editor, prefix, bare)
        const outputs = item.architecture?.output_modalities
        if (
          known
            ? known.type !== undefined && known.type !== "chat"
            : nonChat.test(bare) || (outputs && !outputs.includes("text"))
        )
          continue
        const claude = bare.toLowerCase().includes("claude")
        const cost = pricing(item)
        editor.models.update(providerID, item.id, (model) => {
          model.modelID = Model.ID.make(item.id)
          model.name = known && prefix ? `${known.name} (${prefix})` : item.id
          // Without models.dev's word on a model, tools stay on so it can run an agent, and only the inputs Bifrost
          // reports are sent. Config can say otherwise.
          model.capabilities = {
            tools: true,
            input: ["text", ...(item.architecture?.input_modalities?.includes("image") ? ["image" as const] : [])],
            output: ["text"],
          }
          if (known) {
            if (known.family) model.family = known.family
            model.capabilities = {
              tools: known.capabilities.tools,
              input: [...known.capabilities.input],
              output: [...known.capabilities.output],
              ...(known.capabilities.temperature === undefined ? {} : { temperature: known.capabilities.temperature }),
            }
            model.limit = { ...known.limit }
            model.cost = structuredClone([...known.cost])
            model.time = { ...known.time }
            model.status = known.status
          }
          // Bifrost's own limits and prices are the ones it routes and bills budgets by.
          const context = positive(item.context_length) ?? positive(item.max_input_tokens)
          if (context) model.limit.context = context
          const input = positive(item.max_input_tokens)
          if (input && model.limit.input !== undefined) model.limit.input = input
          const output = positive(item.max_output_tokens)
          if (output) model.limit.output = output
          if (cost) model.cost = [cost]
          // Bifrost passes Claude's `cache_control` breakpoints on to Anthropic, Bedrock and Vertex, and turns a
          // reasoning effort into each provider's own parameter.
          if (claude) model.compatibility = { cacheFormat: "anthropic", ...model.compatibility }
          if (known && known.variants.length > 0)
            model.variants = [...Variant.resolve({ ...model, package: modelPackage })]
        })
      }
    })
  }),
} satisfies PluginInternal.InternalPlugin)

// `headers` are what a chat request sends once the hook above has run. A virtual key lists only the providers and
// models it may use.
function fetchModels(
  http: HttpClient.HttpClient,
  root: string,
  headers: Readonly<Record<string, string>>,
  app: App.Info,
) {
  const page = (token: string | undefined) =>
    http
      .execute(
        HttpClientRequest.get(`${root}/v1/models`).pipe(
          HttpClientRequest.acceptJson,
          HttpClientRequest.setHeader("User-Agent", App.useragent(app)),
          HttpClientRequest.setHeaders(headers),
          (request) => (token ? HttpClientRequest.setUrlParam(request, "page_token", token) : request),
        ),
      )
      .pipe(
        Effect.flatMap(
          Effect.fnUntraced(function* (response) {
            if (response.status !== 401 && response.status !== 403)
              return yield* HttpClientResponse.filterStatusOk(response)
            const text = yield* response.text.pipe(Effect.orElseSucceed(() => ""))
            return yield* new Rejected({
              status: response.status,
              reason: Option.getOrUndefined(decodeRefusal(text))?.error?.message,
            })
          }),
        ),
        Effect.flatMap(HttpClientResponse.schemaBodyJson(Page)),
        Effect.timeout("15 seconds"),
      )
  return Effect.gen(function* () {
    const found = new Map<string, Listed>()
    for (let pages = 0, token: string | undefined; pages < maxPages; pages++) {
      const response = yield* page(token)
      for (const item of response.data.flatMap((raw) => Option.toArray(decodeListed(raw)))) found.set(item.id, item)
      token = response.next_page_token || undefined
      if (!token) break
    }
    return Array.from(found.values())
  })
}

// The model's entry in its provider's models.dev catalog, else in its maker's.
function lookup(editor: ProviderEditor, prefix: string | undefined, bare: string) {
  const own = prefix ? (catalogIDs[prefix] ?? prefix) : undefined
  return [...(own ? [own] : []), ...makers.filter((maker) => maker !== own)]
    .map((catalog) => editor.get(Provider.ID.make(catalog))?.models.get(bare))
    .find((model) => model !== undefined && model.enabled)
}

// Bifrost prices per token as decimal strings; OpenCode per million. Rounding drops the float noise of the conversion.
function pricing(item: Listed): Model.Info["cost"][number] | undefined {
  const input = perMillion(item.pricing?.prompt)
  const output = perMillion(item.pricing?.completion)
  if (input === undefined || output === undefined) return undefined
  // Without a cache price, cached tokens are priced as input so a cost is never understated.
  return {
    input,
    output,
    cache: {
      read: perMillion(item.pricing?.input_cache_read) ?? input,
      write: perMillion(item.pricing?.input_cache_write) ?? input,
    },
  }
}

function perMillion(perToken: string | null | undefined) {
  const value = perToken ? Number(perToken) : Number.NaN
  return Number.isFinite(value) && value >= 0
    ? Money.USDPerMillionTokens.make(Math.round(value * 1e12) / 1e6)
    : undefined
}

function positive(value: number | null | undefined) {
  return typeof value === "number" && value > 0 ? Math.floor(value) : undefined
}

// Bifrost serves its OpenAI-compatible API under `/v1`, behind any `server.base_path`, so both spellings of the URL
// name the same gateway.
function resolveRoot(input: unknown) {
  if (typeof input !== "string") return undefined
  const url = URL.parse(input.trim())
  if (!url || (url.protocol !== "http:" && url.protocol !== "https:")) return undefined
  return `${url.origin}${url.pathname}`.replace(/\/+$/, "").replace(/\/v1$/, "")
}

function fingerprint(secret: string | undefined) {
  return secret ? SharedCache.fingerprint(secret) : ""
}
