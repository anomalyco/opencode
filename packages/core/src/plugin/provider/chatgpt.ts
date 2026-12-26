import type { IntegrationOAuthMethodRegistration } from "@opencode/plugin/effect/integration"
import type { Context as PluginContext } from "@opencode/plugin/effect/plugin"
import { define } from "@opencode/plugin/effect/plugin"
import { Context, Deferred, Effect, Equal, Exit, Option, Schema, Semaphore } from "effect"
import { HttpClientRequest } from "effect/http"
import type { ServerResponse } from "node:http"
import { App } from "../../app.js"
import { Credential } from "../../credential.js"
import { Integration } from "../../integration.js"
import { Model } from "../../model.js"
import { OauthLoopback } from "../../oauth/loopback.js"
import { OauthCallbackPage } from "../../oauth/page.js"
import { OauthRedirect } from "../../oauth/redirect.js"
import { Provider } from "../../provider.js"
import { SessionAffinity } from "../../session/affinity.js"
import type { PluginInternal } from "../internal.js"
import { configuredSettings } from "./configured.js"
import { storedCredential } from "./credential-settings.js"
import { OpenAISubscriptionModels } from "./openai-subscription-models.js"
import { ProviderRefresh } from "./refresh.js"

// First-time sign-in registers a user-owned client; OpenAI returns its issued client ID on the callback.
const registrationClientID = "dynamic_agent_client"
const agentName = "OpenCode"
const issuer = "https://auth.openai.com"
const tokenURL = `${issuer}/api/accounts/oauth/token`
const revokeURL = `${issuer}/api/accounts/oauth/revoke`
/** The token endpoint the plugin refreshes sign-ins against, read when it activates; tests point it at a local server. */
export const TokenURL = Context.Reference<string>("@opencode/ChatGPTPlugin/TokenURL", { defaultValue: () => tokenURL })
const resource = "https://api.openai.com/v1"
const tokenSharingScope = "chatgpt.tokens.use.direct"
const providerID = Provider.ID.openai
const integrationID = Integration.ID.make("openai")
const methodID = Integration.MethodID.make("chatgpt-token-sharing")
const modelCacheKey = (clientID: string) => `models:${clientID}`
// Clients whose refresh token OpenAI rejected. Signing in while the active connection is one of these reconnects it.
const expiredKey = "chatgpt-expired-clients"
// Used when the catalog has no Sign in with ChatGPT list. gpt-5.5 is rejected there.
const fallbackModels = new Set([
  "gpt-5.6-luna",
  "gpt-5.6-luna-fast",
  "gpt-5.6-sol",
  "gpt-5.6-sol-fast",
  "gpt-5.6-terra",
  "gpt-5.6-terra-fast",
  "gpt-6-astra",
  "gpt-6-astra-fast",
  "gpt-6-luna",
  "gpt-6-luna-fast",
  "gpt-6-sol",
  "gpt-6-sol-fast",
  "gpt-6.1-sol",
  "gpt-6.1-sol-fast",
  "gpt-6.1-terra",
  "gpt-6.1-terra-fast",
  "gpt-6.2-astra",
  "gpt-6.2-astra-fast",
  "gpt-6.2-sol",
  "gpt-6.2-sol-fast",
  "gpt-6.3-astra",
  "gpt-6.3-astra-fast",
])
const nonRetryableSharingCodes = [
  "subscription_sharing_usage_limit_exceeded",
  "subscription_sharing_workplace_individual_usage_limit_exceeded",
  "subscription_sharing_user_not_eligible",
  "subscription_sharing_unsupported_capability",
  "subscription_sharing_route_not_supported",
  "subscription_sharing_invalid_user",
  "chatpass_v2_scope_not_authorized",
  "chatpass_v2_invalid_authorization_context",
]
type TokenResponse = {
  access_token: string
  refresh_token: string
  id_token?: string
  expires_in?: number
  scope?: string
}

const RemoteModel = Schema.Struct({
  slug: Schema.String,
  display_name: Schema.String,
  visibility: Schema.String,
  supported_in_api: Schema.Boolean,
  context_window: Schema.Int.check(Schema.isGreaterThan(1)),
  input_modalities: Schema.Array(Schema.String),
  supported_reasoning_levels: Schema.optional(Schema.Array(Schema.Struct({ effort: Schema.String }))),
})
const decodeCachedModels = Schema.decodeUnknownOption(Schema.Array(RemoteModel))

const decodeInvalidGrant = Schema.decodeUnknownOption(
  Schema.fromJsonString(Schema.Struct({ error: Schema.Literal("invalid_grant") })),
)
const decodeExpired = Schema.decodeUnknownOption(Schema.Array(Schema.String))
const expiredClients = (storage: PluginContext["storage"]) =>
  storage
    .get(expiredKey)
    .pipe(Effect.map((value) => Option.getOrElse(decodeExpired(value), (): readonly string[] => [])))
const Metadata = Schema.Struct({
  clientID: Schema.String,
  scopes: Schema.optional(Schema.Array(Schema.String)),
  email: Schema.optional(Schema.String),
})
const decodeMetadata = Schema.decodeUnknownOption(
  Schema.Struct({
    ...Metadata.fields,
    models: Schema.optional(Schema.Array(RemoteModel)),
  }),
)

const signIn = (app: App.Info, active: () => Credential.OAuth | undefined, storage: PluginContext["storage"]) =>
  ({
    integrationID,
    method: {
      id: methodID,
      type: "oauth",
      label: "Sign in with ChatGPT",
    },
    authorize: () =>
      Effect.gen(function* () {
        const storedHostID = yield* storage.get("chatgpt-agent-host-id")
        const hostID = typeof storedHostID === "string" ? storedHostID : `urn:uuid:${crypto.randomUUID()}`
        if (typeof storedHostID !== "string") yield* storage.set("chatgpt-agent-host-id", hostID)
        const pkce = yield* OauthLoopback.pkce()
        const state = OauthLoopback.random()
        const nonce = OauthLoopback.random()
        // Each issued client only accepts its own ChatGPT account. Signing in while connected adds another account,
        // which needs a new client, unless the active connection has expired and this reconnects it.
        const metadata = Option.getOrUndefined(decodeMetadata(active()?.metadata))
        const expired = yield* expiredClients(storage)
        const reconnect = metadata && expired.includes(metadata.clientID) ? metadata : undefined
        const savedID = reconnect?.clientID
        // `response` is the browser's pending callback request; a pasted redirect has none.
        const received = yield* Deferred.make<{ code: string; clientID?: string; response?: ServerResponse }, Error>()
        const { port } = yield* OauthLoopback.listenLoopback({
          port: 0,
          handler: (request, response) => {
            const url = new URL(request.url ?? "/", "http://127.0.0.1")
            if (url.pathname !== "/auth/callback") {
              response.writeHead(404).end("Not found")
              return
            }
            const error = url.searchParams.get("error_description") || url.searchParams.get("error")
            const authorizationCode = url.searchParams.get("code")
            if (error) {
              Deferred.doneUnsafe(received, Exit.fail(new Error(error)))
              response
                .writeHead(400, { "Content-Type": "text/html" })
                .end(
                  url.searchParams.get("state") === state && url.searchParams.get("error") === "access_denied"
                    ? OauthCallbackPage.cancelled({ provider: "ChatGPT" })
                    : OauthCallbackPage.error(error, { provider: "ChatGPT" }),
                )
              return
            }
            if (!authorizationCode || url.searchParams.get("state") !== state) {
              const message = authorizationCode ? "Invalid OAuth state" : "Missing authorization code"
              Deferred.doneUnsafe(received, Exit.fail(new Error(message)))
              response
                .writeHead(400, { "Content-Type": "text/html" })
                .end(OauthCallbackPage.error(message, { provider: "ChatGPT" }))
              return
            }
            if (
              !Deferred.doneUnsafe(
                received,
                Exit.succeed({
                  code: authorizationCode,
                  clientID: url.searchParams.get("client_id") ?? undefined,
                  response,
                }),
              )
            )
              response.writeHead(409).end("OAuth callback already received")
          },
        })
        const redirect = `http://127.0.0.1:${port}/auth/callback`
        return {
          mode: "auto" as const,
          url: authorizeURL(redirect, pkce, state, nonce, savedID, hostID, reconnect),
          instructions: "Complete authorization in your browser. This window will close automatically.",
          callback: Effect.gen(function* () {
            const result = yield* Deferred.await(received)
            const respond = (error?: string) => OauthLoopback.answer(result.response, "ChatGPT", error)
            return yield* Effect.gen(function* () {
              // Reauthorization callbacks may omit the client ID; reuse the one this attempt started with.
              if (savedID && result.clientID && result.clientID !== savedID)
                return yield* Effect.fail(
                  new Error("ChatGPT returned a different client than this connection. Connect again."),
                )
              const clientID = savedID ?? result.clientID
              if (!clientID)
                return yield* Effect.fail(new Error("ChatGPT sign-in did not return a client ID. Connect again."))
              const tokens = yield* exchange(result.code, clientID, redirect, pkce, app)
              if (!tokens.scope?.split(" ").includes(tokenSharingScope))
                return yield* Effect.fail(
                  new Error(
                    "ChatGPT sign-in finished without token sharing. Sign in again and allow token sharing, or connect OpenAI with an API key.",
                  ),
                )
              if (!tokens.id_token) return yield* Effect.fail(new Error("ChatGPT sign-in did not return an ID token."))
              const email = yield* verifyIDToken(tokens.id_token, clientID, nonce)
              const stale = yield* expiredClients(storage)
              if (stale.includes(clientID))
                yield* storage.set(
                  expiredKey,
                  stale.filter((id) => id !== clientID),
                )
              return credential(tokens, { clientID, email })
            }).pipe(
              Effect.tap(() => respond()),
              Effect.tapError((error) => respond(error instanceof Error ? error.message : "ChatGPT sign-in failed")),
              Effect.onInterrupt(() => Effect.sync(() => result.response?.destroy())),
            )
          }),
          submit: OauthRedirect.submit({
            state,
            callback: received,
            received: (code, params) => ({ code, clientID: params.get("client_id") ?? undefined }),
          }),
        }
      }),
    refresh: (value) => refreshSignIn(value, app, storage),
    revoke: (value) => revoke(value, app),
  }) satisfies IntegrationOAuthMethodRegistration

// Refreshes a sign-in, remembering its client when OpenAI refuses the refresh token so signing in again reconnects it.
const refreshSignIn = (value: Credential.OAuth, app: App.Info, storage: PluginContext["storage"], url = tokenURL) =>
  refresh(value, app, url).pipe(
    Effect.tapError((error) =>
      Effect.gen(function* () {
        const clientID = Option.getOrUndefined(decodeMetadata(value.metadata))?.clientID
        if (!(error instanceof SignInExpired) || !clientID) return
        const expired = yield* expiredClients(storage)
        if (!expired.includes(clientID)) yield* storage.set(expiredKey, [...expired, clientID])
      }),
    ),
  )

export const ChatGPTPlugin = define({
  id: "opencode.provider.chatgpt",
  effect: Effect.fn(function* (ctx) {
    const credentials = yield* Credential.Service
    const loading = Semaphore.makeUnsafe(1)
    let chatgpt: Credential.OAuth | undefined
    let source: Effect.Success<ReturnType<typeof ctx.integration.connection.active>>

    const load = Effect.fn("ChatGPTPlugin.load")(function* () {
      const { connection, credential } = yield* storedCredential(ctx, integrationID)
      chatgpt = credential?.type === "oauth" && credential.methodID === methodID ? credential : undefined
      const previous = source
      source = chatgpt ? connection : undefined
      return !Equal.equals(previous, source)
    })

    yield* ctx.integration.transform((editor) => {
      editor.method.update(signIn(ctx.app, () => chatgpt, ctx.storage))
    })
    yield* Effect.forEach(
      yield* credentials.list(Integration.ID.make("openai")),
      (entry) => {
        const value = entry.value
        if (value.type !== "oauth" || value.methodID !== Integration.MethodID.make("chatgpt-browser"))
          return Effect.void
        const metadata = Option.getOrUndefined(decodeMetadata(value.metadata))
        if (!metadata) return Effect.void
        return Effect.gen(function* () {
          const saved = yield* ctx.storage.get(modelCacheKey(metadata.clientID))
          if (!Option.isSome(decodeCachedModels(saved)) && metadata.models)
            yield* ctx.storage.set(modelCacheKey(metadata.clientID), metadata.models)
          const { models: _, ...rest } = value.metadata ?? {}
          yield* credentials.update(entry.id, {
            value: Credential.OAuth.make({ ...value, methodID, metadata: rest }),
          })
        })
      },
      { discard: true },
    )
    yield* load()
    // Temporary: the Sign in with ChatGPT list from models.dev, see openai-subscription-models.ts.
    const plan = yield* OpenAISubscriptionModels.track("openai-chatgpt", ctx.provider.reload())
    const account = yield* OpenAISubscriptionModels.live(ctx, {
      methods: new Set([methodID]),
      request: (credential) =>
        HttpClientRequest.get(`${resource}/models`).pipe(HttpClientRequest.bearerToken(credential.access)),
    })
    yield* ctx.session.hook(
      "retry",
      (event) =>
        Effect.sync(() => {
          if (!chatgpt || !nonRetryableSharingCodes.some((code) => event.error.response?.body.includes(code))) return
          event.decision = { retry: false }
        }),
      { providerID },
    )
    // OpenAI can revoke an access token before its stored expiry, such as after a plan change, so a 401 refreshes the
    // sign-in and replays the request once instead of resending the rejected token until that expiry passes.
    const refreshURL = yield* TokenURL
    // The token the last forced refresh issued: a 401 for it means refreshing again would not help.
    let forced: string | undefined
    yield* ctx.session.hook(
      "retry",
      Effect.fn(function* (event) {
        if (!chatgpt || source?.type !== "credential" || event.error.status !== 401 || event.attempt !== 2) return
        const current = yield* credentials.get(Credential.ID.make(source.id))
        if (current?.value.type !== "oauth" || current.value.methodID !== methodID) return
        const rejected = current.value.access
        if (!rejected || rejected === forced) return
        const refreshed = yield* credentials
          .refresh(current.id, {
            stale: (value) => value.access === rejected,
            // Runs under the credential's refresh lock, so only the version OpenAI refused is invalidated.
            refresh: (value) =>
              refreshSignIn(value, ctx.app, ctx.storage, refreshURL).pipe(
                Effect.catch((error) =>
                  error instanceof SignInExpired
                    ? Effect.logWarning("chatgpt sign-in expired", { credentialID: current.id }).pipe(
                        Effect.as(Credential.invalidated(value)),
                      )
                    : Effect.fail(error),
                ),
              ),
          })
          // A network or server failure leaves the credential as it was, so the usual retry decision stands.
          .pipe(Effect.orElseSucceed(() => undefined))
        if (!refreshed) return
        if (Credential.isInvalidated(refreshed) || !refreshed.access) {
          event.decision = { retry: false }
          return
        }
        forced = refreshed.access
        event.decision = { retry: true, delay: 0 }
      }),
      { providerID },
    )
    yield* ctx.session.hook(
      "model.request",
      (evt) =>
        Effect.gen(function* () {
          if (!chatgpt) return
          const session = yield* ctx.session
            .get({ sessionID: evt.sessionID })
            .pipe(Effect.orElseSucceed(() => undefined))
          // Mirror the Codex client's session headers: ChatGPT derives prompt-cache affinity from session-id.
          evt.headers["session-id"] = session ? SessionAffinity.get(session) : evt.sessionID
          evt.headers["thread-id"] = evt.sessionID
          evt.headers["x-client-request-id"] = evt.sessionID
        }),
      { providerID },
    )
    // Config applies after provider plugins, so read it here: a custom baseURL may not decode zstd.
    const configured = yield* configuredSettings(providerID)
    yield* ctx.provider.transform((providers) => {
      const item = providers.get(providerID)
      if (!item) return
      if (!chatgpt || !source) return
      providers.update(providerID, (provider) => {
        provider.settings = Provider.mergeOverlay(provider.settings, {
          baseURL: resource,
          transport: "http",
          compaction: { type: "summary" },
          // ChatGPT sign-in rejects uncompressed bodies over ~1 MiB and decodes zstd.
          ...(configured?.baseURL === undefined ? { encoding: provider.settings?.encoding ?? "zstd" } : {}),
        })
      })
      const updated = providers.get(providerID)
      if (!updated) return
      const listed = account.current(source)
      providers.add({
        info: updated.provider,
        // The account's own list decides, like GitHub Copilot's; the models.dev list, then the built-in one, stand in
        // until it loads.
        models: Array.from(item.models.values()).filter((model) =>
          listed ? OpenAISubscriptionModels.allowed(listed, model) : (plan.current ?? fallbackModels).has(model.id),
        ),
        sourceConnection: source,
      })
    })
    yield* ctx.model.transform((models) => {
      for (const model of models.list(providerID)) {
        models.update(model.providerID, model.id, (draft) => {
          if (!chatgpt) return
          // The account can offer speeds absent from the plan list. They share the base model's modalities.
          const modalities = plan.current?.get(draft.id) ?? plan.current?.get(draft.modelID ?? draft.id)
          if (modalities) draft.capabilities = Model.mergeCapabilities(modalities, draft.capabilities)
          draft.compatibility = { ...draft.compatibility, supportsEffortUpdates: false }
          // Token sharing does not support native /responses/compact.
          draft.settings = { ...draft.settings, compaction: { type: "summary" } }
          if (Schema.is(Schema.Struct({ mode: Schema.Literal("pro") }))(draft.body?.reasoning)) {
            draft.enabled = false
            return
          }
          draft.cost = []
        })
      }
    })
    yield* ProviderRefresh.onSwitch(
      integrationID,
      loading.withPermit(ProviderRefresh.reloadIfChanged(load(), ctx.provider.reload())),
    )
  }),
} satisfies PluginInternal.InternalPlugin)

function headers(app: App.Info) {
  return { "Content-Type": "application/x-www-form-urlencoded", "User-Agent": App.useragent(app) }
}

function exchange(code: string, clientID: string, redirect: string, pkce: OauthLoopback.Pkce, app: App.Info) {
  return request<TokenResponse>(tokenURL, {
    method: "POST",
    headers: headers(app),
    body: new URLSearchParams({
      grant_type: "authorization_code",
      client_id: clientID,
      code,
      code_verifier: pkce.verifier,
      redirect_uri: redirect,
      resource,
    }).toString(),
  })
}

export function refresh(value: Credential.OAuth, app: App.Info, url = tokenURL) {
  return Effect.gen(function* () {
    const metadata = Option.getOrUndefined(decodeMetadata(value.metadata))
    if (!metadata)
      return yield* Effect.fail(new Error("This ChatGPT connection has no registered client ID. Connect again."))
    const tokens = yield* request<TokenResponse>(
      url,
      {
        method: "POST",
        headers: headers(app),
        body: new URLSearchParams({
          grant_type: "refresh_token",
          client_id: metadata.clientID,
          refresh_token: value.refresh,
          resource,
        }).toString(),
      },
      "This ChatGPT sign-in has expired or was revoked. Connect again.",
    )
    return credential(tokens, metadata)
  })
}

// Revokes the refresh token so OpenAI ends the session; already-invalid tokens also answer 200.
export function revoke(value: Credential.OAuth, app: App.Info, url = revokeURL) {
  return Effect.gen(function* () {
    const metadata = Option.getOrUndefined(decodeMetadata(value.metadata))
    if (!metadata) return yield* Effect.fail(new Error("This ChatGPT connection has no registered client ID."))
    yield* Effect.tryPromise({
      try: async (signal) => {
        const response = await fetch(url, {
          method: "POST",
          headers: headers(app),
          body: new URLSearchParams({
            token: value.refresh,
            token_type_hint: "refresh_token",
            client_id: metadata.clientID,
          }).toString(),
          signal,
        })
        if (!response.ok) throw new Error(`Revocation failed: ${response.status}`)
      },
      catch: (cause) => cause,
    }).pipe(
      // Logout waits on this, so give up quickly; an unrevoked token just expires unused.
      Effect.timeout("5 seconds"),
    )
  })
}

export function verifyIDToken(
  token: string,
  clientID: string,
  nonce: string,
  jwksURL = new URL(`${issuer}/.well-known/jwks.json`),
) {
  return Effect.tryPromise({
    try: async () => {
      const { createRemoteJWKSet, jwtVerify } = await import("jose")
      const { payload } = await jwtVerify(token, createRemoteJWKSet(jwksURL), {
        issuer,
        audience: clientID,
        algorithms: ["RS256"],
        requiredClaims: ["exp", "nonce", "sub"],
      })
      if (typeof payload.sub !== "string" || !payload.sub.trim()) throw new Error("ID token subject is missing")
      if (payload.nonce !== nonce) throw new Error("ID token nonce does not match this sign-in attempt")
      return typeof payload.email === "string" ? payload.email : undefined
    },
    catch: (cause) => new Error("ChatGPT sign-in returned an invalid ID token.", { cause }),
  })
}

class SignInExpired extends Error {}

// `rejected` replaces the error when OpenAI answers invalid_grant, which means different things per grant type.
function request<A>(url: string, init: RequestInit, rejected?: string) {
  return Effect.tryPromise({
    try: async (signal) => {
      const response = await fetch(url, { ...init, signal })
      if (response.ok) return response.json() as Promise<A>
      if (rejected && Option.isSome(decodeInvalidGrant(await response.text()))) throw new SignInExpired(rejected)
      throw new Error(`Request failed: ${response.status}`)
    },
    catch: (cause) => cause,
  })
}

// `email` preselects the account when it reconnects, and goes away with the credential on logout.
function credential(tokens: TokenResponse, metadata: typeof Metadata.Type) {
  return Credential.OAuth.make({
    type: "oauth",
    methodID,
    refresh: tokens.refresh_token,
    access: tokens.access_token,
    expires: Date.now() + (tokens.expires_in ?? 3600) * 1000,
    metadata: {
      clientID: metadata.clientID,
      scopes: tokens.scope?.split(" ").filter(Boolean) ?? metadata.scopes ?? [],
      ...(metadata.email ? { email: metadata.email } : {}),
    },
  })
}

function authorizeURL(
  redirect: string,
  pkce: OauthLoopback.Pkce,
  state: string,
  nonce: string,
  savedID: string | undefined,
  hostID: string,
  account?: { email?: string },
) {
  return `${issuer}/api/accounts/authorize?${new URLSearchParams({
    client_id: savedID ?? registrationClientID,
    ...(savedID ? {} : { agent_name_hint: agentName }),
    ext_agent_host_id: hostID,
    // Preselect the account being reconnected.
    ...(account?.email ? { login_hint: account.email } : {}),
    // Enable only for user-requested consent retries after OpenAI confirms deployment;
    // ordinary sign-ins must not force reconsent.
    // force_reconsent: "true",
    response_type: "code",
    redirect_uri: redirect,
    scope: `openid profile email offline_access resource.invoke ${tokenSharingScope}`,
    resource,
    state,
    nonce,
    code_challenge_method: "S256",
    code_challenge: pkce.challenge,
  })}`
}
