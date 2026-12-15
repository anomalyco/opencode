import type { IntegrationOAuthMethodRegistration } from "@opencode/plugin/effect/integration"
import { define } from "@opencode/plugin/effect/plugin"
import { Form } from "@opencode/schema/form"
import { Money } from "@opencode/schema/money"
import { Cause, Clock, Deferred, Effect, Exit, Option, Result, Schema, Stream } from "effect"
import { FetchHttpClient, HttpClient, HttpClientError, HttpClientRequest, HttpClientResponse } from "effect/http"
import type { ServerResponse } from "node:http"
import { App } from "../../app.js"
import { Bus } from "../../bus.js"
import { Config } from "../../config.js"
import { Credential } from "../../credential.js"
import { Identity } from "../../identity.js"
import { Integration } from "../../integration.js"
import { IntegrationConnection } from "../../integration/connection.js"
import { Model } from "../../model.js"
import { OauthLoopback } from "../../oauth/loopback.js"
import { OauthCallbackPage } from "../../oauth/page.js"
import { OauthRedirect } from "../../oauth/redirect.js"
import { Provider } from "../../provider.js"
import { SharedCache } from "../../shared-cache.js"
import { Variant } from "../../variant.js"
import { WebSearch } from "../../websearch.js"
import type { PluginInternal } from "../internal.js"
import { WebSearchMcp } from "../websearch/mcp.js"
import { configuredAPIKey, foldProvider } from "./configured.js"
import { fingerprint, gatewayURL } from "./gateway.js"
import { ProviderRefresh } from "./refresh.js"

const providerID = Provider.ID.make("litellm")
const webSearchID = WebSearch.ID.make("litellm")
const integrationID = Integration.ID.make("litellm")
const methodID = Integration.MethodID.make("browser")
const modelPackage = "@opencode/ai/providers/openai-compatible"
// LiteLLM's dashboard documents LITELLM_API_KEY; its own CLI and SDK read the LITELLM_PROXY_* names.
const keyEnv = ["LITELLM_API_KEY", "LITELLM_PROXY_API_KEY"]
const baseURLEnv = ["LITELLM_BASE_URL", "LITELLM_PROXY_URL"]
const searchToolEnv = ["LITELLM_SEARCH_TOOL"]
// LiteLLM omits `mode` for deployments it has no metadata for, which are usually custom chat models, and serves
// chat completions for "responses" models through its Responses API bridge.
const chatModes = new Set(["chat", "responses"])
// LiteLLM serves its OpenAI routes with and without `/v1`, so both spellings of the URL name the same proxy.
const versionPath = "/v1"

const Count = Schema.optional(Schema.NullOr(Schema.Number))
const Supports = Schema.optional(Schema.NullOr(Schema.Boolean))
const Deployment = Schema.Struct({
  model_name: Schema.NonEmptyString,
  litellm_params: Schema.optional(
    Schema.NullOr(Schema.Struct({ model: Schema.optional(Schema.NullOr(Schema.String)) })),
  ),
  model_info: Schema.optional(
    Schema.NullOr(
      Schema.Struct({
        mode: Schema.optional(Schema.NullOr(Schema.String)),
        max_input_tokens: Count,
        max_output_tokens: Count,
        supports_function_calling: Supports,
        supports_vision: Supports,
        supports_pdf_input: Supports,
        supports_reasoning: Supports,
        input_cost_per_token: Count,
        output_cost_per_token: Count,
        cache_read_input_token_cost: Count,
        cache_creation_input_token_cost: Count,
      }),
    ),
  ),
})
type Deployment = typeof Deployment.Type
const decodeDeployment = Schema.decodeUnknownOption(Deployment)
const decodeListed = Schema.decodeUnknownOption(
  Schema.Struct({
    id: Schema.NonEmptyString,
    mode: Schema.optional(Schema.NullOr(Schema.String)),
    max_input_tokens: Count,
    max_output_tokens: Count,
  }),
)
const List = Schema.Struct({ data: Schema.Array(Schema.Unknown) })

const SearchResultItem = Schema.Struct({
  url: Schema.String,
  title: Schema.NullOr(Schema.String).pipe(Schema.optionalKey),
  snippet: Schema.NullOr(Schema.String).pipe(Schema.optionalKey),
  date: Schema.NullOr(Schema.String).pipe(Schema.optionalKey),
  last_updated: Schema.NullOr(Schema.String).pipe(Schema.optionalKey),
})
const SearchResponse = Schema.Struct({
  results: Schema.Array(SearchResultItem),
})

// LiteLLM's browser sign-in (`lite login --pkce`), published at `/.well-known/litellm-cli-auth` since v1.99.0.
const Contract = Schema.Struct({
  contract_version: Schema.Literal(1),
  issuer: Schema.String,
  authorization_endpoint: Schema.String,
  token_endpoint: Schema.String,
  registration_endpoint: Schema.String,
  revocation_endpoint: Schema.String,
  resource: Schema.String,
  code_challenge_methods_supported: Schema.Array(Schema.String),
})
const Registered = Schema.Struct({ client_id: Schema.NonEmptyString })
const Tokens = Schema.Struct({
  access_token: Schema.NonEmptyString,
  expires_in: Schema.Number.check(Schema.isGreaterThan(0)),
  refresh_token: Schema.NonEmptyString,
  user_id: Schema.optional(Schema.NullOr(Schema.String)),
  team_id: Schema.optional(Schema.NullOr(Schema.String)),
})
const decodeOAuthError = Schema.decodeUnknownOption(
  Schema.fromJsonString(
    Schema.Struct({
      error: Schema.optional(Schema.String),
      error_description: Schema.optional(Schema.String),
      detail: Schema.optional(Schema.String),
    }),
  ),
)
// What renewing and revoking a sign-in need, kept on its credential.
const SignIn = Schema.Struct({
  baseURL: Schema.String,
  clientID: Schema.String,
  tokenEndpoint: Schema.String,
  revocationEndpoint: Schema.String,
  resource: Schema.String,
  userID: Schema.optional(Schema.String),
  teamID: Schema.optional(Schema.String),
  teamName: Schema.optional(Schema.String),
})
type SignIn = typeof SignIn.Type
const TeamInfo = Schema.Struct({
  team_info: Schema.Struct({ team_alias: Schema.optional(Schema.NullOr(Schema.String)) }),
})
const decodeSignIn = Schema.decodeUnknownOption(SignIn)
const tooOld =
  "This LiteLLM proxy doesn't offer browser sign-in, which needs LiteLLM v1.99.0 or later. Connect with a LiteLLM API key instead."

/** An OAuth error LiteLLM answered with. */
class Refusal extends Schema.TaggedError<Refusal>()("LiteLLM.Refusal", {
  code: Schema.optional(Schema.String),
  reason: Schema.String,
}) {
  override get message() {
    return `LiteLLM refused the sign-in: ${this.reason}`
  }
}

/** LiteLLM refused a renewal, so the sign-in is over until the user signs in again. */
class RenewalRefused extends Schema.TaggedError<RenewalRefused>()("LiteLLM.RenewalRefused", {
  reason: Schema.String,
}) {
  override get message() {
    return `LiteLLM refused to renew your sign-in (${this.reason}). Sign in with LiteLLM again.`
  }
}

type Discovered = {
  readonly id: string
  // From `/v1/models`, which reports no capabilities.
  readonly listed: boolean
  readonly claude: boolean
  readonly context: number | undefined
  readonly output: number | undefined
  readonly tools: boolean
  readonly vision: boolean
  readonly pdf: boolean
  readonly reasoning: boolean
  readonly cost?: Model.Info["cost"][number]
}

const baseURLField = Form.StringField.make({
  type: "string",
  key: "baseURL",
  title: "LiteLLM proxy URL",
  placeholder: "e.g. http://localhost:4000",
  pattern: "^https?://\\S+$",
  required: true,
})

export const LiteLLMPlugin = define({
  id: "opencode.provider.litellm",
  effect: Effect.fn(function* (ctx) {
    const config = yield* Effect.serviceOption(Config.Service)
    const bus = yield* Bus.Service
    const providers = yield* Provider.Service
    const identities = yield* Identity.Service
    const cache = yield* SharedCache.Service
    const client = yield* HttpClient.HttpClient
    const http = HttpClient.filterStatusOk(client)
    const readConfigured = Effect.fnUntraced(function* () {
      const entries = Option.isSome(config) ? yield* config.value.entries() : []
      return {
        ...foldProvider(entries, providerID),
        // The models config names, and the ones they point at.
        models: new Set(
          entries.flatMap((entry) =>
            entry.type === "document"
              ? Object.entries(entry.info.providers?.[providerID]?.models ?? {}).flatMap(([id, model]) => [
                  id,
                  model.modelID ?? id,
                ])
              : [],
          ),
        ),
      }
    })
    const configured = yield* readConfigured()
    const resolveRoot = (metadataBaseURL?: unknown) =>
      gatewayURL(
        configured.settings?.baseURL ??
          metadataBaseURL ??
          baseURLEnv.map((name) => process.env[name]).find(Boolean),
        versionPath,
      )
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
    const readWebSearchRoot = Effect.fnUntraced(function* () {
      const direct = resolveRoot()
      if (direct) return direct
      const request = yield* requestAuth()
      if (request.identity) return undefined
      const connection = yield* ctx.integration.connection.active(integrationID)
      if (!connection) return undefined
      const resolved = yield* ctx.integration.connection.resolve(connection).pipe(Effect.result)
      if (Result.isFailure(resolved)) return undefined
      return resolveRoot(resolved.success?.metadata?.baseURL)
    })
    const resolveSearchAuth = Effect.fnUntraced(function* () {
      const connection = yield* ctx.integration.connection.active(integrationID)
      const request = yield* requestAuth()
      const credential = request.identity
        ? Credential.Key.make({ type: "key", key: yield* identities.token(request.identity) })
        : connection
          ? yield* ctx.integration.connection.resolve(connection)
          : undefined
      const headers = (yield* identities.headers(request.headers)) ?? {}
      return {
        root: resolveRoot(credential?.metadata?.baseURL),
        apiKey: credentialAPIKey(credential, request.apiKey),
        headers,
      }
    })
    const search = Effect.fn("LiteLLMPlugin.websearch")(function* (query: string, searchTool: string) {
      const { root, apiKey, headers } = yield* resolveSearchAuth()
      if (!root) return yield* Effect.fail(new Error("LiteLLM proxy URL is not configured"))
      const request = yield* HttpClientRequest.post(`${root}/v1/search/${encodeURIComponent(searchTool)}`).pipe(
        HttpClientRequest.acceptJson,
        HttpClientRequest.setHeader("User-Agent", App.useragent(ctx.app)),
        HttpClientRequest.setHeaders(headers),
        (req) => (apiKey ? HttpClientRequest.bearerToken(req, apiKey) : req),
        HttpClientRequest.bodyJson({ query, max_results: 8 }),
      )
      const response = yield* HttpClient.withScope(http)
        .execute(request)
        .pipe(
          Effect.flatMap(HttpClientResponse.schemaBodyJson(SearchResponse)),
          WebSearchMcp.withTimeout("LiteLLM web search"),
        )
      return response.results.map(mapSearchResult)
    })

    // Registered before the first discovery, so it already sees a key from LiteLLM's env variables.
    yield* ctx.integration.transform((editor) => {
      const preset =
        gatewayURL(configured.settings?.baseURL, versionPath) ??
        gatewayURL(baseURLEnv.map((name) => process.env[name]).find(Boolean), versionPath)
      editor.update(integrationID, (integration) => {
        integration.name = "LiteLLM"
      })
      editor.method.update({
        integrationID,
        method: {
          id: methodID,
          type: "oauth",
          label: "Sign in with LiteLLM",
          form: preset ? undefined : Form.Fields.make([baseURLField]),
        },
        authorize: (answer) =>
          signIn(
            client,
            ctx.app,
            gatewayURL(configured.settings?.baseURL, versionPath) ??
              gatewayURL(answer.baseURL, versionPath) ??
              gatewayURL(baseURLEnv.map((name) => process.env[name]).find(Boolean), versionPath),
          ),
        refresh: (value) => renew(client, ctx.app, value),
        revoke: (value) => revoke(client, ctx.app, value),
        // Reads like `maria@acme.dev · Platform`: who signed in and the team the consent page attributed it to.
        label: (value) => {
          const sign = Option.getOrUndefined(decodeSignIn(value.metadata))
          return [sign?.userID, sign?.teamName ?? sign?.teamID].filter(Boolean).join(" · ") || undefined
        },
      } satisfies IntegrationOAuthMethodRegistration)
      editor.method.update({
        integrationID,
        method: {
          type: "key",
          label: "LiteLLM API key",
          // A URL from config or the environment is used instead, so the form would only collect an ignored value.
          form: preset ? undefined : Form.Fields.make([baseURLField]),
        },
      })
      editor.method.update({ integrationID, method: { type: "env", names: keyEnv } })
    })

    const discovered = yield* ProviderRefresh.start({
      integrationID,
      initial: undefined as
        | { readonly key: string; readonly baseURL: string; readonly models: readonly Discovered[] }
        | undefined,
      active: ctx.integration.connection.active(integrationID),
      reload: ctx.provider.reload(),
      load: Effect.fn("LiteLLMPlugin.load")(function* (current, options) {
        // The connection is the one requests use: a saved key or sign-in first, then the integration's env variables,
        // which include a configured provider's `env` list. Resolving it renews a sign-in that is about to expire.
        const connection = yield* ctx.integration.connection.active(integrationID)
        const request = yield* requestAuth()
        // A provider that names an identity sends that identity's token instead, as chat does.
        const named = request.identity
        const resolved = named
          ? yield* identities.token(named).pipe(
              Effect.map((token) => Credential.Key.make({ type: "key", key: token })),
              Effect.result,
            )
          : connection
            ? yield* ctx.integration.connection.resolve(connection).pipe(Effect.result)
            : Result.succeed(undefined)
        const refused =
          Result.isFailure(resolved) &&
          resolved.failure instanceof Integration.AuthorizationError &&
          resolved.failure.cause instanceof RenewalRefused
            ? resolved.failure.cause
            : undefined
        if (connection && !named)
          yield* ctx.integration.connection.status({
            integrationID,
            connection,
            status: refused ? { status: "needs_auth", message: refused.message } : undefined,
          })
        // Without a sign-in for the identity, chat asks for one, so the discovered models go until it signs in again.
        if (
          Result.isFailure(resolved) &&
          (resolved.failure instanceof Identity.SignInRequiredError ||
            resolved.failure instanceof Identity.NotFoundError)
        )
          return { connection, value: undefined, poll: true }
        // Its requests will fail too, so the list stays as it was rather than showing an empty provider.
        // Chat also fills `{identity:<id>}` in header values with that identity's token.
        const headers = yield* identities.headers(request.headers).pipe(Effect.result)
        if (Result.isFailure(resolved) || Result.isFailure(headers)) return { connection, value: current, poll: true }
        const credential = resolved.success
        // Config overlays the provider's settings after this plugin, so it also wins for discovery.
        const root = resolveRoot(credential?.metadata?.baseURL)
        if (!root) return { connection, value: undefined, poll: false }
        const apiKey = credentialAPIKey(credential, request.apiKey)
        // A sign-in's or identity's token changes on every renewal, but the user it names stays the same.
        const secret = named ? `identity:${named}` : credential?.type === "oauth" ? "sign-in" : fingerprint(apiKey)
        const key = `litellm:${IntegrationConnection.key(connection) ?? "settings"}:${secret}:${fingerprint(JSON.stringify(request.headers))}:${root}`
        const previous = current?.key === key ? current : undefined
        const models = yield* cache
          .get({ key, ...options, load: fetchModels(http, root, { apiKey, headers: headers.success ?? {} }, ctx.app) })
          .pipe(Effect.orElseSucceed(() => previous?.models))
        if (!models) return { connection, value: previous, poll: true }
        return { connection, value: { key, baseURL: `${root}/v1`, models }, poll: true }
      }),
    })

    const inputs = Effect.fnUntraced(function* () {
      const request = yield* requestAuth()
      const connection = yield* ctx.integration.connection.active(integrationID)
      return [
        gatewayURL(configured.settings?.baseURL, versionPath),
        request.identity,
        IntegrationConnection.key(connection),
        fingerprint(request.apiKey),
        fingerprint(JSON.stringify(request.headers)),
      ].join(":")
    })
    const initialSearchTool = resolveSearchTool(configured.settings)
    const webSearch = {
      root: initialSearchTool ? yield* readWebSearchRoot() : undefined,
      searchTool: initialSearchTool,
    }
    const refreshWebSearch = Effect.fnUntraced(function* () {
      const nextTool = resolveSearchTool(configured.settings)
      const nextRoot = nextTool ? yield* readWebSearchRoot() : undefined
      if (nextRoot === webSearch.root && nextTool === webSearch.searchTool) return
      webSearch.root = nextRoot
      webSearch.searchTool = nextTool
      yield* ctx.websearch.reload()
    })
    yield* ctx.websearch.transform((editor) => {
      if (!webSearch.root || !webSearch.searchTool) return
      const searchTool = webSearch.searchTool
      editor.add({
        id: webSearchID,
        name: "LiteLLM",
        execute: (input) => search(input.query, searchTool),
      })
    })

    const watched = { inputs: yield* inputs(), models: JSON.stringify([...configured.models]) }
    // Config's own plugin applies the provider's headers, key and env variables after this one starts, and again after
    // each config change, so discovery follows the catalog as well as the config.
    yield* ctx.event.subscribe({ types: ["config.updated", "provider.updated", "integration.updated"] }).pipe(
      Stream.runForEach(() =>
        Effect.gen(function* () {
          Object.assign(configured, yield* readConfigured())
          const models = JSON.stringify([...configured.models])
          if (models !== watched.models) {
            watched.models = models
            yield* ctx.provider.reload()
          }
          yield* refreshWebSearch()
          const next = yield* inputs()
          if (next === watched.inputs) return
          watched.inputs = next
          yield* ctx.integration.reload()
          yield* discovered.refresh
        }),
      ),
      Effect.forkScoped({ startImmediately: true }),
    )
    // An identity keeps its sign-in under its own integration, so signing in or out of it switches no LiteLLM credential.
    yield* bus.subscribe(Credential.Event.Switched).pipe(
      Stream.filterEffect((event) =>
        requestAuth().pipe(
          Effect.map(
            (request) =>
              request.identity !== undefined && event.data.integrationID === Identity.integrationID(request.identity),
          ),
        ),
      ),
      Stream.runForEach(() =>
        Effect.gen(function* () {
          yield* refreshWebSearch()
          yield* discovered.refresh
        }),
      ),
      Effect.forkScoped({ startImmediately: true }),
    )

    yield* ctx.provider.transform((providers) => {
      const state = discovered.current
      if (!state || state.models.length === 0) return
      providers.update(providerID, (provider) => {
        provider.name = "LiteLLM"
        provider.integrationID = integrationID
        provider.package = modelPackage
        // Discovery succeeded, so the provider works without a stored key too, as a proxy without a master key does.
        provider.activation = "enabled"
        provider.settings = { ...provider.settings, baseURL: state.baseURL, provider: providerID }
      })
      for (const item of state.models) {
        providers.models.update(providerID, item.id, (model) => {
          model.modelID = Model.ID.make(item.id)
          model.name = item.id
          // Tools and media stay off unless LiteLLM reports them, so a text-only model never receives an image. A model
          // written in config keeps its own when LiteLLM can't report any, as it did before LiteLLM was built in.
          if (!item.listed || !configured.models.has(item.id))
            model.capabilities = {
              tools: item.tools,
              input: ["text", ...(item.vision ? ["image"] : []), ...(item.pdf ? ["pdf"] : [])],
              output: ["text"],
            }
          if (item.context) model.limit.context = item.context
          if (item.output) model.limit.output = item.output
          if (item.cost) model.cost = [item.cost]
          // LiteLLM forwards Claude's `cache_control` breakpoints to Anthropic, Bedrock and Vertex.
          if (item.claude) model.compatibility = { cacheFormat: "anthropic", ...model.compatibility }
          if (item.reasoning) model.variants = [...Variant.resolve({ ...model, package: modelPackage })]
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
  const get = (path: string) =>
    http
      .execute(
        HttpClientRequest.get(`${root}${path}`).pipe(
          HttpClientRequest.acceptJson,
          HttpClientRequest.setHeader("User-Agent", App.useragent(app)),
          // Like a chat request: the provider's headers, then the key's Authorization over them.
          HttpClientRequest.setHeaders(auth.headers),
          (request) => (auth.apiKey ? HttpClientRequest.bearerToken(request, auth.apiKey) : request),
        ),
      )
      .pipe(Effect.flatMap(HttpClientResponse.schemaBodyJson(List)), Effect.timeout("15 seconds"))
  const listed = get("/v1/models").pipe(
    Effect.map((response) =>
      response.data.flatMap((raw) =>
        Option.toArray(decodeListed(raw)).map(
          (item): Deployment => ({
            model_name: item.id,
            model_info: {
              mode: item.mode,
              max_input_tokens: item.max_input_tokens,
              max_output_tokens: item.max_output_tokens,
            },
          }),
        ),
      ),
    ),
    Effect.map((deployments) => group(deployments, true)),
  )
  return get("/v1/model/info").pipe(
    Effect.flatMap((response) => {
      const deployments = response.data.flatMap((raw) => Option.toArray(decodeDeployment(raw)))
      // A gateway in front of the proxy may answer every path with a plain model list.
      return deployments.length === 0 && response.data.length > 0 ? listed : Effect.succeed(group(deployments, false))
    }),
    // A key limited to inference routes can't read model info, but its model list still names what it can call. An
    // unreachable proxy fails both, so it is left to the shared cache's retries.
    Effect.catchIf(
      (error) => !SharedCache.transient(error),
      () => listed,
    ),
  )
}

// One model name can be several deployments that LiteLLM balances between, so a request may reach any of them: the
// model gets the smallest limits and only the capabilities all of them report.
function group(deployments: readonly Deployment[], listed: boolean): readonly Discovered[] {
  return Array.from(Map.groupBy(deployments, (deployment) => deployment.model_name)).flatMap(([id, items]) => {
    const infos = items.map((item) => item.model_info ?? {})
    if (!infos.every((info) => !info.mode || chatModes.has(info.mode))) return []
    const first = infos[0]
    const all = (supports: (info: (typeof infos)[number]) => boolean | null | undefined) =>
      infos.every((info) => supports(info) === true)
    return [
      {
        id,
        listed,
        claude: (items[0]?.litellm_params?.model ?? id).toLowerCase().includes("claude"),
        context: least(infos.map((info) => info.max_input_tokens)),
        output: least(infos.map((info) => info.max_output_tokens)),
        tools: all((info) => info.supports_function_calling),
        vision: all((info) => info.supports_vision),
        pdf: all((info) => info.supports_pdf_input),
        reasoning: all((info) => info.supports_reasoning),
        ...(typeof first?.input_cost_per_token === "number" && typeof first.output_cost_per_token === "number"
          ? {
              cost: {
                input: price(first.input_cost_per_token),
                output: price(first.output_cost_per_token),
                // Without a cache price, cached tokens are priced as input so a cost is never understated.
                cache: {
                  read: price(first.cache_read_input_token_cost ?? first.input_cost_per_token),
                  write: price(first.cache_creation_input_token_cost ?? first.input_cost_per_token),
                },
              },
            }
          : {}),
      },
    ]
  })
}

function signIn(http: HttpClient.HttpClient, app: App.Info, root: string | undefined) {
  return Effect.gen(function* () {
    if (!root) return yield* Effect.fail(new Error("Enter your LiteLLM proxy URL"))
    const contract = yield* discoverSignIn(http, app, root)
    const state = Buffer.from(crypto.getRandomValues(new Uint8Array(32))).toString("base64url")
    const { verifier, challenge } = yield* OauthLoopback.pkce()
    // `response` is the browser's pending callback request; a pasted redirect has none.
    const callback = yield* Deferred.make<{ code: string; response?: ServerResponse }, Error>()
    const { port } = yield* OauthLoopback.listenLoopback({
      port: 0,
      closeConnections: true,
      handler: (request, response) => {
        const url = new URL(request.url ?? "/", "http://127.0.0.1")
        if (request.method !== "GET" || url.pathname !== "/callback") {
          response.writeHead(404).end()
          return
        }
        if (url.searchParams.get("state") !== state) {
          response.writeHead(400, { "Content-Type": "text/html" }).end(OauthCallbackPage.error("Invalid OAuth state"))
          return
        }
        const error = url.searchParams.get("error_description") ?? url.searchParams.get("error")
        if (error) {
          response
            .writeHead(400, { "Content-Type": "text/html" })
            .end(OauthCallbackPage.error(error, { provider: "LiteLLM" }))
          Deferred.doneUnsafe(callback, Exit.fail(new Error(error)))
          return
        }
        const code = url.searchParams.get("code")
        if (!code) {
          response.writeHead(400).end("Missing authorization code")
          return
        }
        if (!Deferred.doneUnsafe(callback, Exit.succeed({ code, response })))
          response.writeHead(409).end("OAuth callback already received")
      },
    })
    const redirect = `http://127.0.0.1:${port}/callback`
    const clientID = yield* post(http, app, contract.registration_endpoint, {
      json: {
        client_name: "opencode",
        redirect_uris: [redirect],
        grant_types: ["authorization_code", "refresh_token"],
        response_types: ["code"],
        token_endpoint_auth_method: "none",
      },
    }).pipe(
      Effect.flatMap(HttpClientResponse.schemaBodyJson(Registered)),
      Effect.map((registered) => registered.client_id),
    )
    return {
      mode: "auto" as const,
      url: `${contract.authorization_endpoint}?${new URLSearchParams({
        response_type: "code",
        client_id: clientID,
        redirect_uri: redirect,
        state,
        code_challenge: challenge,
        code_challenge_method: "S256",
        resource: contract.resource,
      }).toString()}`,
      instructions: "Sign in to LiteLLM in your browser and approve OpenCode. This window will close automatically.",
      callback: Effect.gen(function* () {
        const received = yield* Deferred.await(callback)
        const respond = (error?: string) => OauthLoopback.answer(received.response, "LiteLLM", error)
        return yield* tokens(
          http,
          app,
          {
            baseURL: root,
            clientID,
            tokenEndpoint: contract.token_endpoint,
            revocationEndpoint: contract.revocation_endpoint,
            resource: contract.resource,
          },
          {
            grant_type: "authorization_code",
            code: received.code,
            redirect_uri: redirect,
            client_id: clientID,
            code_verifier: verifier,
            resource: contract.resource,
          },
        ).pipe(
          Effect.flatMap((credential) => withTeamName(http, app, root, credential)),
          Effect.tap(() => respond()),
          Effect.tapError((error) => respond(error.message)),
          // Bun's server.closeAllConnections() leaves an unanswered callback response pending.
          Effect.onInterrupt(() => Effect.sync(() => received.response?.destroy())),
        )
      }),
      submit: OauthRedirect.submit({ state, callback, received: (code) => ({ code }) }),
    }
  })
}

// The token response names the team only by ID. A member may read their team's info, which has its name; a proxy that
// refuses leaves the ID to name it.
function withTeamName(http: HttpClient.HttpClient, app: App.Info, root: string, credential: Credential.OAuth) {
  const teamID = Option.getOrUndefined(decodeSignIn(credential.metadata))?.teamID
  if (!teamID) return Effect.succeed(credential)
  return HttpClient.filterStatusOk(http)
    .execute(
      HttpClientRequest.get(`${root}/team/info`).pipe(
        HttpClientRequest.setUrlParam("team_id", teamID),
        HttpClientRequest.acceptJson,
        HttpClientRequest.bearerToken(credential.access),
        HttpClientRequest.setHeader("User-Agent", App.useragent(app)),
      ),
    )
    .pipe(
      Effect.flatMap(HttpClientResponse.schemaBodyJson(TeamInfo)),
      Effect.timeout("5 seconds"),
      Effect.map((info) => info.team_info.team_alias),
      Effect.orElseSucceed(() => undefined),
      Effect.map((teamName) =>
        teamName
          ? Credential.OAuth.make({ ...credential, metadata: { ...credential.metadata, teamName } })
          : credential,
      ),
    )
}

// LiteLLM's own client checks the same: the document must be issued for the proxy it was read from, and every
// endpoint must be on that origin, so a sign-in never sends a code or refresh token anywhere else.
function discoverSignIn(http: HttpClient.HttpClient, app: App.Info, root: string) {
  return HttpClient.filterStatusOk(http)
    .execute(
      HttpClientRequest.get(`${root}/.well-known/litellm-cli-auth`).pipe(
        HttpClientRequest.acceptJson,
        HttpClientRequest.setHeader("User-Agent", App.useragent(app)),
      ),
    )
    .pipe(
      Effect.flatMap(HttpClientResponse.schemaBodyJson(Contract)),
      Effect.timeout("15 seconds"),
      // Any answer other than the document means the proxy predates browser sign-in.
      Effect.mapError((error) =>
        Cause.isTimeoutError(error) ||
        (HttpClientError.isHttpClientError(error) && error.reason._tag === "TransportError")
          ? new Error(`Couldn't reach the LiteLLM proxy at ${root}. Check its URL and try again.`)
          : new Error(tooOld),
      ),
      Effect.flatMap((contract) => {
        if (!contract.code_challenge_methods_supported.includes("S256"))
          return Effect.fail(new Error("This LiteLLM proxy doesn't support PKCE S256 sign-in"))
        if (gatewayURL(contract.issuer, versionPath) !== root)
          return Effect.fail(
            new Error(`This LiteLLM proxy signs in at ${contract.issuer}. Set that as its URL, then sign in again.`),
          )
        const origin = new URL(root).origin
        const foreign = [
          contract.authorization_endpoint,
          contract.token_endpoint,
          contract.registration_endpoint,
          contract.revocation_endpoint,
          contract.resource,
        ].filter((endpoint) => URL.parse(endpoint)?.origin !== origin)
        if (foreign.length > 0)
          return Effect.fail(new Error(`LiteLLM's sign-in names endpoints outside ${origin}: ${foreign.join(", ")}`))
        return Effect.succeed(contract)
      }),
    )
}

function renew(http: HttpClient.HttpClient, app: App.Info, value: Credential.OAuth) {
  return Effect.gen(function* () {
    const sign = Option.getOrUndefined(decodeSignIn(value.metadata))
    if (!sign) return yield* new RenewalRefused({ reason: "the sign-in is missing its LiteLLM details" })
    return yield* tokens(http, app, sign, {
      grant_type: "refresh_token",
      refresh_token: value.refresh,
      client_id: sign.clientID,
      resource: sign.resource,
    }).pipe(
      // `invalid_grant` is final: a revoked, already used or expired refresh token, or a user no longer in the team.
      // Anything else, such as a proxy that is briefly down, may pass.
      Effect.mapError((error) =>
        error instanceof Refusal && error.code === "invalid_grant"
          ? new RenewalRefused({ reason: error.reason })
          : error,
      ),
    )
  })
}

// The access token is a LiteLLM key that runs out within its expiry on its own; revoking the refresh token stops it
// from being renewed.
function revoke(http: HttpClient.HttpClient, app: App.Info, value: Credential.OAuth) {
  return Effect.gen(function* () {
    const sign = Option.getOrUndefined(decodeSignIn(value.metadata))
    if (!sign) return
    yield* post(http, app, sign.revocationEndpoint, {
      form: { token: value.refresh, token_type_hint: "refresh_token", client_id: sign.clientID },
    })
  }).pipe(
    // Removal waits on this, so give up quickly.
    Effect.timeout("5 seconds"),
  )
}

// Exchanges a code or refresh token. A refresh token works once: LiteLLM refuses it after it rotates, so the new pair
// is what the credential keeps.
function tokens(
  http: HttpClient.HttpClient,
  app: App.Info,
  sign: Omit<SignIn, "userID" | "teamID">,
  form: Record<string, string>,
) {
  return post(http, app, sign.tokenEndpoint, { form }).pipe(
    Effect.flatMap(HttpClientResponse.schemaBodyJson(Tokens)),
    Effect.flatMap((token) =>
      Clock.currentTimeMillis.pipe(
        Effect.map((now) =>
          Credential.OAuth.make({
            type: "oauth",
            methodID,
            access: token.access_token,
            refresh: token.refresh_token,
            expires: now + token.expires_in * 1000,
            metadata: {
              ...sign,
              ...(token.user_id ? { userID: token.user_id } : {}),
              ...(token.team_id ? { teamID: token.team_id } : {}),
            } satisfies SignIn,
          }),
        ),
      ),
    ),
  )
}

// Posts without following redirects, as LiteLLM's client does: a 307 or 308 would replay the code, verifier or refresh
// token to wherever it points.
function post(
  http: HttpClient.HttpClient,
  app: App.Info,
  url: string,
  body: { readonly json: unknown } | { readonly form: Record<string, string> },
) {
  const request = HttpClientRequest.post(url).pipe(
    HttpClientRequest.acceptJson,
    HttpClientRequest.setHeader("User-Agent", App.useragent(app)),
  )
  return (
    "json" in body
      ? HttpClientRequest.bodyJson(request, body.json)
      : Effect.succeed(HttpClientRequest.bodyUrlParams(request, body.form))
  ).pipe(
    Effect.flatMap(http.execute),
    Effect.flatMap((response) =>
      response.status >= 200 && response.status < 300
        ? Effect.succeed(response)
        : response.text.pipe(
            Effect.orElseSucceed(() => ""),
            Effect.flatMap((text) => {
              const detail = Option.getOrUndefined(decodeOAuthError(text))
              return Effect.fail(
                new Refusal({
                  code: detail?.error,
                  reason: detail?.error_description ?? detail?.detail ?? detail?.error ?? `HTTP ${response.status}`,
                }),
              )
            }),
          ),
    ),
    Effect.provideService(FetchHttpClient.RequestInit, { redirect: "manual" }),
    Effect.timeout("15 seconds"),
  )
}

function least(values: readonly (number | null | undefined)[]) {
  const known = values.filter((value): value is number => typeof value === "number" && value > 0)
  return known.length === 0 ? undefined : Math.floor(Math.min(...known))
}

function resolveSearchTool(settings: Readonly<Record<string, unknown>> | undefined) {
  const fromSettings = typeof settings?.searchTool === "string" ? settings.searchTool.trim() : ""
  if (fromSettings) return fromSettings
  return searchToolEnv.map((name) => process.env[name]?.trim()).find(Boolean)
}

function credentialAPIKey(credential: Credential.Value | undefined, fallback: string | undefined) {
  if (credential?.type === "key") return credential.key
  if (credential?.type === "oauth") return credential.access
  return fallback
}

function parsePublished(date: string | null | undefined, lastUpdated: string | null | undefined) {
  for (const candidate of [date, lastUpdated]) {
    if (!candidate) continue
    const parsed = Date.parse(candidate)
    if (Number.isFinite(parsed)) return parsed
  }
  return undefined
}

function mapSearchResult(item: typeof SearchResultItem.Type): WebSearch.Result {
  const published = parsePublished(item.date, item.last_updated)
  return {
    url: item.url,
    ...(item.title ? { title: item.title } : {}),
    ...(item.snippet ? { content: item.snippet } : {}),
    time: published !== undefined ? { published } : {},
  }
}

// LiteLLM prices per token; OpenCode per million. Rounding drops the float noise of the conversion.
function price(perToken: number) {
  return Money.USDPerMillionTokens.make(Math.round(perToken * 1e12) / 1e6)
}
