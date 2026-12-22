import { AI } from "@opencode/ai/effect"
import type { IntegrationEditor, IntegrationOAuthMethodRegistration } from "@opencode/plugin/effect/integration"
import { define, type Context } from "@opencode/plugin/effect/plugin"
import type { ProviderEditor } from "@opencode/plugin/effect/provider"
import { Form } from "@opencode/schema/form"
import { Cause, Clock, Deferred, Effect, Exit, Option, Result, Schema, Scope, Semaphore, Stream } from "effect"
import { FetchHttpClient, HttpClient, HttpClientError, HttpClientRequest, HttpClientResponse } from "effect/http"
import type { ServerResponse } from "node:http"
import { App } from "../../app.js"
import { Bus } from "../../bus.js"
import { Config } from "../../config.js"
import { Credential } from "../../credential.js"
import { AIHttpClient } from "../../effect/app-node-platform.js"
import { Identity } from "../../identity.js"
import { Integration } from "../../integration.js"
import { IntegrationConnection } from "../../integration/connection.js"
import { Model } from "../../model.js"
import { acceptsLiteLLMToken, decodeSignIn, type SignIn } from "../../oauth/litellm.js"
import { OauthLoopback } from "../../oauth/loopback.js"
import { OauthCallbackPage } from "../../oauth/page.js"
import { OauthRedirect } from "../../oauth/redirect.js"
import { Provider } from "../../provider.js"
import { SharedCache } from "../../shared-cache.js"
import { gatewayURL } from "../../util/gateway-url.js"
import { Variant } from "../../variant.js"
import type { PluginInternal } from "../internal.js"
import { configuredAPIKey, foldProvider } from "./configured.js"
import { applyDiscoveredModels, catalogModel, fetchModels, type Listed, listURL, Rejected } from "./discovery.js"
import { fingerprint } from "./gateway.js"
import { ProviderRefresh } from "./refresh.js"

const builtin = "litellm"
const methodID = Integration.MethodID.make("browser")
const modelPackage = "@opencode/ai/providers/openai-compatible"
// LiteLLM's dashboard documents LITELLM_API_KEY; its own CLI and SDK read the LITELLM_PROXY_* names.
const keyEnv = ["LITELLM_API_KEY", "LITELLM_PROXY_API_KEY"]
const baseURLEnv = ["LITELLM_BASE_URL", "LITELLM_PROXY_URL"]
// LiteLLM serves its OpenAI routes with and without `/v1`, so both spellings of the URL name the same proxy.
const versionPath = "/v1"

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
const TeamInfo = Schema.Struct({
  team_info: Schema.Struct({ team_alias: Schema.optional(Schema.NullOr(Schema.String)) }),
})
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

const baseURLField = Form.StringField.make({
  type: "string",
  key: "baseURL",
  title: "LiteLLM proxy URL",
  placeholder: "e.g. http://localhost:4000",
  pattern: "^https?://\\S+$",
  required: true,
})

interface Gateway {
  scope: Scope.Closeable
  connect?: (editor: IntegrationEditor) => void
  catalog?: (editor: ProviderEditor) => void
}

export const LiteLLMPlugin = define({
  id: "opencode.provider.litellm",
  effect: Effect.fn(function* (ctx) {
    const config = yield* Effect.serviceOption(Config.Service)
    const parent = yield* Effect.scope
    const gateways = new Map<string, Gateway>()
    // Keep the built-in transforms ahead of config's overlays when a gateway is added on reload.
    yield* ctx.integration.transform((editor) => {
      for (const gateway of gateways.values()) gateway.connect?.(editor)
    })
    yield* ctx.provider.transform((editor) => {
      for (const [id, gateway] of gateways) {
        if (id !== builtin)
          editor.update(id, (provider) => {
            provider.canonical = Provider.ID.make(builtin)
            provider.integrationID = Integration.ID.make(id)
            provider.package = modelPackage
          })
        gateway.catalog?.(editor)
      }
    })
    const lock = yield* Semaphore.make(1)
    const sync = lock.withPermit(
      Effect.gen(function* () {
        const entries = Option.isSome(config) ? yield* config.value.entries() : []
        const ids = new Set([builtin])
        for (const entry of entries) {
          if (entry.type !== "document") continue
          for (const [id, item] of Object.entries(entry.info.providers ?? {})) {
            if (id === builtin || item.canonical === undefined) continue
            if (item.canonical === builtin) ids.add(id)
            else ids.delete(id)
          }
        }
        if (gateways.size === ids.size && [...ids].every((id) => gateways.has(id))) return
        for (const [id, gateway] of gateways) {
          if (ids.has(id)) continue
          gateways.delete(id)
          yield* Scope.close(gateway.scope, Exit.void)
        }
        for (const id of ids) {
          if (gateways.has(id)) continue
          const gateway: Gateway = { scope: yield* Scope.fork(parent) }
          gateways.set(id, gateway)
          yield* register(ctx, id, gateway).pipe(
            Scope.provide(gateway.scope),
            Effect.onExit((exit) =>
              Exit.isFailure(exit)
                ? Scope.close(gateway.scope, exit).pipe(
                    Effect.andThen(
                      Effect.sync(() => {
                        if (gateways.get(id) === gateway) gateways.delete(id)
                      }),
                    ),
                  )
                : Effect.void,
            ),
          )
        }
        yield* ctx.provider.reload()
        yield* ctx.integration.reload()
      }),
    )
    yield* ctx.event.subscribe({ types: ["config.updated"] }).pipe(
      Stream.runForEach(() =>
        sync.pipe(
          Effect.catchCause((cause) =>
            Cause.hasInterruptsOnly(cause)
              ? Effect.failCause(cause)
              : Effect.logWarning("LiteLLM gateway sync failed", { cause }).pipe(Effect.asVoid),
          ),
        ),
      ),
      Effect.forkScoped({ startImmediately: true }),
    )
    yield* sync
  }),
} satisfies PluginInternal.InternalPlugin)

function register(ctx: Context, id: string, gateway: Gateway) {
  return Effect.gen(function* () {
    const providerID = Provider.ID.make(id)
    const integrationID = Integration.ID.make(id)
    const fallback = () => (id === builtin ? baseURLEnv.map((name) => process.env[name]).find(Boolean) : undefined)
    const config = yield* Effect.serviceOption(Config.Service)
    const bus = yield* Bus.Service
    const providers = yield* Provider.Service
    const identities = yield* Identity.Service
    const cache = yield* SharedCache.Service
    const client = yield* HttpClient.HttpClient
    const ai = yield* AIHttpClient
    const readConfigured = Effect.fnUntraced(function* () {
      const entries = Option.isSome(config) ? yield* config.value.entries() : []
      const folded = foldProvider(entries, providerID)
      // Only the literal built-in provider ignores an explicit discovery source.
      const discovery = id === builtin ? undefined : folded.discovery
      // The client certificate also applies to native discovery and sign-in, not only to a custom catalog.
      const tls = Provider.tls(folded.settings ?? {})
      return {
        ...folded,
        discovery,
        tls,
        catalogKey: discovery && fingerprint(JSON.stringify([discovery, folded.settings?.baseURL, tls])),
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
    // Sign-in, renewal and revocation present the provider's client certificate, like its chat requests.
    const http = () => {
      const tls = configured.tls
      return tls
        ? HttpClient.transform(ai, (effect) => effect.pipe(Effect.provideService(AI.CurrentTls, tls)))
        : client
    }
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

    // Registered before the first discovery, so it already sees a key from LiteLLM's env variables.
    gateway.connect = (editor) => {
      const preset = gatewayURL(configured.settings?.baseURL, versionPath) ?? gatewayURL(fallback(), versionPath)
      editor.update(integrationID, (integration) => {
        integration.name = id === builtin ? "LiteLLM" : id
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
            http(),
            ctx.app,
            gatewayURL(configured.settings?.baseURL, versionPath) ??
              gatewayURL(answer.baseURL, versionPath) ??
              gatewayURL(fallback(), versionPath),
          ),
        refresh: (value) => renew(http(), ctx.app, value),
        revoke: (value) => revoke(http(), ctx.app, value),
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
      if (id === builtin) editor.method.update({ integrationID, method: { type: "env", names: keyEnv } })
    }
    yield* ctx.integration.reload()

    const discovered = yield* ProviderRefresh.start({
      integrationID,
      initial: undefined as
        | {
            readonly key: string
            readonly catalogKey?: string
            readonly baseURL: string
            readonly models: readonly Listed[]
          }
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
        // Cleared once the connection's models load again.
        if (connection && !named && refused)
          yield* ctx.integration.connection.status({
            integrationID,
            connection,
            status: { status: "needs_auth", message: refused.message },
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
        const root = gatewayURL(
          configured.settings?.baseURL ?? credential?.metadata?.baseURL ?? fallback(),
          versionPath,
        )
        if (!root) return { connection, value: undefined, poll: false }
        if (!acceptsLiteLLMToken(credential, root, { id: providerID, canonical: builtin })) {
          if (connection)
            yield* ctx.integration.connection.status({
              integrationID,
              connection,
              status: { status: "needs_auth", message: `Sign in to ${id} for its configured LiteLLM proxy.` },
            })
          return { connection, value: undefined, poll: false }
        }
        const apiKey =
          credential?.type === "key"
            ? credential.key
            : credential?.type === "oauth"
              ? credential.access
              : request.apiKey
        // A sign-in's or identity's token changes on every renewal, but the user it names stays the same.
        const secret = named ? `identity:${named}` : credential?.type === "oauth" ? "sign-in" : fingerprint(apiKey)
        // A custom catalog resolves paths against the configured URL, before LiteLLM normalizes its /v1 suffix.
        const source = configured.discovery
        const baseURL = new URL(
          source && typeof configured.settings?.baseURL === "string"
            ? configured.settings.baseURL.trim()
            : `${root}/v1`,
        )
        const url = source ? listURL(source, baseURL) : `${root}/v1/model/info`
        if (!url) return { connection, value: undefined, poll: false }
        const tls = configured.tls
        const catalogKey = configured.catalogKey
        const key = [
          "litellm",
          id,
          IntegrationConnection.key(connection) ?? "settings",
          secret,
          fingerprint(JSON.stringify(request.headers)),
          root,
          ...(tls ? [fingerprint(JSON.stringify(tls))] : []),
          ...(catalogKey ? [catalogKey] : []),
        ].join(":")
        // Like a chat request: the provider's headers, then the key's Authorization over them.
        const sent =
          named && credential?.type === "key"
            ? Identity.requestHeaders({
                identity: named,
                token: credential.key,
                headers: request.headers,
                filled: headers.success,
              })
            : apiKey
              ? Identity.bearer(headers.success, apiKey)
              : headers.success
        const previous = current?.key === key ? current : undefined
        const loaded = yield* cache
          .get({
            key,
            ...options,
            load: fetchModels(
              tls ? ai : client,
              { source: source ?? { format: "litellm" }, url, baseURL },
              sent ?? {},
              ctx.app,
            ).pipe(Effect.provideService(AI.CurrentTls, tls)),
            keep: (error) => !(error instanceof Rejected),
          })
          .pipe(Effect.result)
        // A rejected key asks for a new one in /connect; an unreachable proxy leaves the connection as it was.
        const rejected = Result.isFailure(loaded) && loaded.failure instanceof Rejected ? loaded.failure : undefined
        if (connection && !named && (Result.isSuccess(loaded) || rejected))
          yield* ctx.integration.connection.status({
            integrationID,
            connection,
            status: rejected
              ? {
                  status: "needs_auth",
                  message: `LiteLLM rejected the credential (HTTP ${rejected.status})${rejected.reason ? `: ${rejected.reason}` : ""}`,
                }
              : undefined,
          })
        // A rejected key's models go until a new one works.
        if (Result.isFailure(loaded)) return { connection, value: rejected ? undefined : previous, poll: true }
        return {
          connection,
          value: {
            key,
            catalogKey,
            baseURL: `${root}/v1`,
            models: loaded.success.filter((item) => item.chat !== false),
          },
          poll: true,
        }
      }),
    })

    const inputs = Effect.fnUntraced(function* () {
      const request = yield* requestAuth()
      const connection = yield* ctx.integration.connection.active(integrationID)
      return [
        gatewayURL(configured.settings?.baseURL, versionPath),
        configured.catalogKey,
        configured.tls && fingerprint(JSON.stringify(configured.tls)),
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
          const models = JSON.stringify([...configured.models])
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
      Stream.runForEach(() => discovered.refresh),
      Effect.forkScoped({ startImmediately: true }),
    )

    gateway.catalog = (providers) => {
      const state = discovered.current
      if (!state || state.catalogKey !== configured.catalogKey || state.models.length === 0) return
      providers.update(providerID, (provider) => {
        provider.name = id === builtin ? "LiteLLM" : id
        provider.integrationID = integrationID
        provider.package = modelPackage
        // Discovery succeeded, so the provider works without a stored key too, as a proxy without a master key does.
        provider.activation = "enabled"
        provider.settings = { ...provider.settings, baseURL: state.baseURL, provider: providerID }
      })
      if (state.catalogKey) return applyDiscoveredModels(providers, providerID, state.models)
      for (const item of state.models) {
        // An exposed model name is often an alias, so the underlying target decides the catalog entry first.
        const known = [item.upstream, ...(item.targets ?? []), item.id]
          .filter((id): id is string => id !== undefined && id.length > 0)
          .map((id) => catalogModel(providers, id, providerID))
          .find((model) => model !== undefined)
        if (known?.type !== undefined && known.type !== "chat" && !configured.models.has(item.id)) continue
        providers.models.update(providerID, item.id, (model) => {
          model.modelID = Model.ID.make(item.id)
          // The model picker searches the display name, so keep the proxy's alias alongside the catalog label.
          model.name =
            known && item.id !== known.id && item.id !== `${known.providerID}/${known.id}`
              ? `${known.name} (${item.id})`
              : (known?.name ?? item.id)
          // LiteLLM's tools and media win, and what it doesn't report comes from models.dev. Without anyone's word on
          // the model, tools stay off so a text-only model never receives an image. A model written in config keeps its
          // own when LiteLLM can't report any, as it did before LiteLLM was built in.
          if (!item.plain || !configured.models.has(item.id)) {
            const reported = item.modalities?.filter((input) => input !== "text") ?? []
            const inputs = item.modalities
              ? ["text", ...reported]
              : known
                ? known.capabilities.input.filter(
                    (input) =>
                      !(model.package ?? modelPackage).endsWith("openai-compatible") ||
                      input === "text" ||
                      input === "image" ||
                      (input === "pdf" && reported.includes("pdf")),
                  )
                : ["text" as const]
            model.capabilities = {
              tools: item.tools ?? known?.capabilities.tools ?? false,
              input: inputs,
              output: ["text"],
              ...(known?.capabilities.temperature === undefined ? {} : { temperature: known.capabilities.temperature }),
            }
          }
          if (known) {
            if (known.family) model.family = known.family
            model.limit = { ...known.limit }
            model.time = { ...known.time }
            model.status = known.status
          }
          if (item.context) model.limit.context = item.context
          if (item.output) model.limit.output = item.output
          if (item.cost) model.cost = [item.cost]
          // LiteLLM forwards Claude's `cache_control` breakpoints to Anthropic, Bedrock and Vertex.
          if ((item.upstream ?? item.id).toLowerCase().includes("claude"))
            model.compatibility = { cacheFormat: "anthropic", ...model.compatibility }
          const effort =
            item.efforts ?? (known?.variants.length ? known.variants.map((variant) => variant.id) : undefined)
          const reasoning = item.reasoning ?? effort !== undefined
          model.variants = reasoning
            ? [
                ...Variant.resolve(
                  { ...model, package: modelPackage },
                  effort ? Variant.supports({ supported: true, effort }) : undefined,
                ),
              ]
            : []
          // The default only sticks when it names a variant that is offered, the generic ladder included.
          if (
            reasoning &&
            item.defaultEffort !== undefined &&
            model.variants.some((variant) => variant.id === item.defaultEffort)
          )
            model.settings = { ...model.settings, reasoningEffort: item.defaultEffort }
        })
      }
    }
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
        const error = url.searchParams.get("error_description") || url.searchParams.get("error")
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
