import type { ProviderEditor } from "@opencode/plugin/effect/provider"
import { define } from "@opencode/plugin/effect/plugin"
import { Form } from "@opencode/schema/form"
import { Effect, Option, Result, Schema, Stream } from "effect"
import { HttpClient, HttpClientRequest, HttpClientResponse } from "effect/http"
import { App } from "../../app.js"
import { Bus } from "../../bus.js"
import { Config } from "../../config.js"
import { Credential } from "../../credential.js"
import { Identity } from "../../identity.js"
import { Integration } from "../../integration.js"
import { IntegrationConnection } from "../../integration/connection.js"
import { Model } from "../../model.js"
import { Provider } from "../../provider.js"
import { SharedCache } from "../../shared-cache.js"
import { gatewayURL } from "../../util/gateway-url.js"
import { Variant } from "../../variant.js"
import type { PluginInternal } from "../internal.js"
import { configuredAPIKey, foldProvider } from "./configured.js"
import { fingerprint } from "./gateway.js"
import { ProviderRefresh } from "./refresh.js"

const providerID = Provider.ID.make("kong")
const integrationID = Integration.ID.make("kong")
const modelPackage = "@opencode/ai/providers/openai-compatible"
const keyEnv = ["KONG_API_KEY"]
const baseURLEnv = "KONG_BASE_URL"
// Kong's key-auth plugin reads the key from an `apikey` header unless the route's `key_names` name another, which goes
// in the provider's `headers` instead.
const keyHeader = "apikey"
// Kong routes match by path prefix and the package appends `/chat/completions`, so the route's URL is used as entered.
const chatPath = "/chat/completions"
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
const decodeMetadata = Schema.decodeUnknownOption(Schema.Struct({ baseURL: Schema.optional(Schema.String) }))

/** Kong refused the key or token. */
class Rejected extends Schema.TaggedError<Rejected>()("Kong.Rejected", {
  status: Schema.Number,
  reason: Schema.optional(Schema.String),
}) {
  override get message() {
    return `Kong rejected the API key (HTTP ${this.status})${this.reason ? `: ${this.reason}` : ""}`
  }
}

const baseURLField = Form.StringField.make({
  type: "string",
  key: "baseURL",
  title: "Kong route URL",
  description: "The route's URL without /chat/completions",
  placeholder: "e.g. https://kong.example.com/openai",
  format: "uri",
  required: true,
})

export const KongPlugin = define({
  id: "opencode.provider.kong",
  effect: Effect.fn(function* (ctx) {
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

    // Registered before the first discovery, so it already sees a key from KONG_API_KEY.
    yield* ctx.integration.transform((editor) => {
      const preset = gatewayURL(configured.settings?.baseURL ?? process.env[baseURLEnv], chatPath)
      editor.update(integrationID, (integration) => {
        integration.name = "Kong AI Gateway"
      })
      editor.method.update({
        integrationID,
        method: {
          type: "key",
          label: "Kong API key",
          // A URL from config or the environment is used instead, so the field would only collect an ignored value.
          form: preset ? undefined : Form.Fields.make([baseURLField]),
        },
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
      load: Effect.fn("KongPlugin.load")(function* (current, options) {
        const connection = yield* ctx.integration.connection.active(integrationID)
        const request = yield* requestAuth()
        // A provider that names an identity sends that identity's token instead of a saved key, as chat does.
        const named = request.identity
        const resolved = named
          ? yield* identities.token(named).pipe(
              Effect.map((token) => Credential.Key.make({ type: "key", key: token })),
              Effect.result,
            )
          : connection
            ? yield* ctx.integration.connection.resolve(connection).pipe(Effect.result)
            : Result.succeed(undefined)
        const stored = Result.isSuccess(resolved) && !named ? resolved.success : undefined
        // Config overlays the provider's settings after this plugin, so it also wins for discovery.
        const baseURL = gatewayURL(
          configured.settings?.baseURL ??
            Option.getOrUndefined(decodeMetadata(stored?.metadata))?.baseURL ??
            process.env[baseURLEnv],
          chatPath,
        )
        if (!baseURL) return { connection, value: undefined, poll: false }
        // Without a sign-in for the identity, chat asks for one, so the discovered models go until it signs in again.
        // Configured models stay.
        if (
          Result.isFailure(resolved) &&
          (resolved.failure instanceof Identity.SignInRequiredError ||
            resolved.failure instanceof Identity.NotFoundError)
        )
          return { connection, value: { key: "", baseURL, discovered: [] }, poll: true }
        // Chat also fills `{identity:<id>}` in header values with that identity's token.
        const filled = yield* identities.headers(request.headers).pipe(Effect.result)
        // Its requests will fail too, so the list stays as it was rather than showing an empty provider.
        if (Result.isFailure(resolved) || Result.isFailure(filled)) return { connection, value: current, poll: true }
        const token = resolved.success?.type === "key" ? resolved.success.key : undefined
        const apiKey = token ?? request.apiKey
        const headers = named
          ? (Identity.requestHeaders({
              identity: named,
              token: token ?? "",
              headers: request.headers,
              filled: filled.success,
            }) ?? {})
          : configured.package !== undefined && apiKey
            ? Identity.bearer(filled.success, apiKey)
            : { ...filled.success, ...(apiKey ? { [keyHeader]: apiKey } : {}) }
        // An identity's token changes on every renewal, but the user it names stays the same.
        const secret = named ? `identity:${named}` : fingerprint(JSON.stringify(headers))
        const key = `kong:${IntegrationConnection.key(connection) ?? "settings"}:${secret}:${fingerprint(JSON.stringify(request.headers))}:${baseURL}`
        const previous = current?.key === key ? current : undefined
        const models = yield* cache
          .get({
            key,
            ...options,
            load: fetchModels(http, baseURL, headers, ctx.app),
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
            // Most routes answer 400 or 404 here because nothing serves the list; their models come from config. A
            // refused key's discovered models go, but configured ones stay so their requests show why.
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
        gatewayURL(configured.settings?.baseURL, chatPath),
        request.identity,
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
          Object.assign(configured, yield* readConfigured())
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
    // An identity keeps its sign-in under its own integration, so signing in or out of it switches no Kong credential.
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

    yield* ctx.provider.transform((editor) => {
      const state = discovered.current
      // Configured models need Kong's package before the first discovery ends, which takes a while for a route that
      // can't be reached, so the URL from config or the environment stands in until then.
      const baseURL = state?.baseURL ?? gatewayURL(configured.settings?.baseURL ?? process.env[baseURLEnv], chatPath)
      const ids = new Map([...(state?.discovered ?? []).map((id) => [id, id] as const), ...configured.models])
      if (!baseURL || ids.size === 0) return
      editor.update(providerID, (provider) => {
        provider.name = "Kong AI Gateway"
        provider.integrationID = integrationID
        provider.package = modelPackage
        // The gateway answered with its models, so it works without a stored key too, as a route without key-auth does.
        if (state && state.discovered.length > 0) provider.activation = "enabled"
        provider.settings = { ...provider.settings, baseURL, provider: providerID }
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

    // The OpenAI-compatible package sends the key as `Authorization: Bearer`; key-auth reads it from `apikey`. Only a key
    // OpenCode knows is moved, so an identity's token or one set in the provider's headers is left as it is. Saved keys
    // other than the active one count too: a session resolved before a switch still sends the key it resolved. A
    // provider that sets its own package was written by hand for a route that takes a bearer token, as every
    // `providers.kong` was before Kong was built in, so its key stays a bearer token, in discovery too.
    yield* ctx.session.hook(
      "http.request",
      (event) =>
        Effect.gen(function* () {
          const authorization = event.request.headers.get("authorization")
          if (configured.package !== undefined || !authorization?.startsWith("Bearer ")) return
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
            : !body?.message
              ? undefined
              : // Kong knows who is calling but won't let them use this model, such as an ACL on their groups; a new key or
                // sign-in wouldn't help.
                status === 403
                ? `Kong AI Gateway denied access to this model: ${body.message}.`
                : `Kong AI Gateway refused the request: ${body.message}. Check the key in /connect, or the header or token set in the provider's headers.`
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
      Effect.flatMap(
        Effect.fnUntraced(function* (response) {
          if (response.status !== 401 && response.status !== 403)
            return yield* HttpClientResponse.filterStatusOk(response)
          const body = Option.getOrUndefined(decodeRefusal(yield* response.text.pipe(Effect.orElseSucceed(() => ""))))
          return yield* new Rejected({ status: response.status, reason: body?.message ?? body?.error?.message })
        }),
      ),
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
