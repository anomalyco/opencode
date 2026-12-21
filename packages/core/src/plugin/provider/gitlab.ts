import os from "os"
import { App } from "../../app.js"
import { Clock, Effect, Equal, Option, Schema, Semaphore } from "effect"
import { HttpClient, HttpClientRequest, HttpClientResponse } from "effect/http"
import { define } from "@opencode/plugin/effect/plugin"
import { Form } from "@opencode/schema/form"
import type { DiscoveredWorkflowModel } from "gitlab-ai-provider"
import { Credential } from "../../credential.js"
import { Flag } from "../../flag.js"
import { Integration } from "../../integration.js"
import { IntegrationConnection } from "../../integration/connection.js"
import { Model } from "../../model.js"
import { OauthLoopback } from "../../oauth/loopback.js"
import { Provider } from "../../provider.js"
import { Variant } from "../../variant.js"
import type { PluginInternal } from "../internal.js"
import { credentialSettings, metadataSettings } from "./credential-settings.js"
import { ProviderRefresh } from "./refresh.js"

const providerID = Provider.ID.gitlab
const integrationID = Integration.ID.make("gitlab")
const methodID = Integration.MethodID.make("pkce")
// Instance-owned, trusted GitLab OAuth application for OpenCode. Registered with
// redirect URI http://127.0.0.1:8080/callback on gitlab.com. Self-managed instances
// need their own application; override with GITLAB_OAUTH_CLIENT_ID in that case.
const bundledClientID = "fd180700a8f9c5d5557aca231632dd0611a1135a3bb510a741d5a988a3394fa7"
// Application used by every opencode-gitlab-auth release (and gitlab-ai-provider's
// OPENCODE_GITLAB_AUTH_CLIENT_ID). Refresh tokens stay bound to the issuing
// application, so credentials created by that plugin must refresh with it.
const legacyClientID = "1d89f9fdb23ee96d4e603201f6861dab6e143c5c3c00469a018a2d94bdc03d4e"
const gitlabComHost = "gitlab.com"
const oauthScope = "api"
const callbackHost = "127.0.0.1"
const callbackPort = 8080
const redirectURI = `http://${callbackHost}:${callbackPort}/callback`

const Token = Schema.Struct({
  access_token: Schema.NonEmptyString,
  refresh_token: Schema.NonEmptyString,
  expires_in: Schema.optional(Schema.Number),
})
const decodeError = Schema.decodeUnknownOption(
  Schema.fromJsonString(
    Schema.Struct({ error: Schema.optional(Schema.String), error_description: Schema.optional(Schema.String) }),
  ),
)
const discoveryTimeout = "10 seconds"
type ChatModel = { readonly id: string; readonly name: string; readonly limit?: Model.Info["limit"] }

export const GitLabPlugin = define({
  id: "opencode.provider.gitlab",
  effect: Effect.fn(function* (ctx) {
    const providers = yield* Provider.Service
    const http = yield* HttpClient.HttpClient
    const loading = Semaphore.makeUnsafe(1)
    const loaded: {
      models?: DiscoveredWorkflowModel[]
      // Set while models.yml is the source of the duo-chat models; unset, models.dev lists them.
      chatModels?: readonly ChatModel[]
      connection?: Effect.Success<ReturnType<typeof ctx.integration.connection.active>>
    } = {}

    // models.yml describes the gitlab.com AI Gateway. A self-managed or Dedicated gateway may serve
    // other models, so those instances get no duo-chat models, only workflow and configured ones.
    const discoverChat = Effect.fn("GitLabPlugin.discoverChat")(function* (instanceUrl: string, refs?: string[]) {
      if (!(yield* Flag.enabled("gitlab_models_yml"))) return undefined
      if (URL.parse(instanceUrl)?.host !== gitlabComHost) return []
      const models = yield* Effect.tryPromise({
        try: async () => {
          const { discoverProxyModels } = await import("gitlab-ai-provider")
          // The workflow refs are the models the user may select. Without them the SDK returns every model.
          return discoverProxyModels({ availableRefs: refs })
        },
        catch: (cause) => cause,
      }).pipe(
        Effect.timeout(discoveryTimeout),
        Effect.catch((cause) =>
          Effect.logWarning("failed to discover GitLab models from models.yml", { cause }).pipe(Effect.as([])),
        ),
      )
      if (models.length > 0)
        return models.map(
          (model): ChatModel => ({
            id: model.id,
            name: model.name,
            limit: { context: model.context, output: model.output },
          }),
        )
      // The SDK returns nothing when models.yml can't be fetched and isn't cached. Its built-in IDs
      // keep the provider usable until the next load.
      const { MODEL_MAPPINGS } = yield* Effect.promise(() => import("gitlab-ai-provider"))
      return Object.entries(MODEL_MAPPINGS)
        .filter(([id]) => id.startsWith("duo-chat-"))
        .map(([id, mapping]): ChatModel => ({ id, name: mapping.model }))
    })

    // Drops results for a connection the user switched away from while discovery ran.
    const commit = Effect.fn("GitLabPlugin.commit")(function* (
      connection: typeof loaded.connection,
      next: typeof loaded,
    ) {
      if (
        IntegrationConnection.key(connection) !==
        IntegrationConnection.key(yield* ctx.integration.connection.active(integrationID))
      )
        return false
      const changed =
        !Equal.equals(next.models, loaded.models) ||
        !Equal.equals(next.chatModels, loaded.chatModels) ||
        !Equal.equals(next.connection, loaded.connection)
      loaded.models = next.models
      loaded.chatModels = next.chatModels
      loaded.connection = next.connection
      return changed
    })

    const load = Effect.fn("GitLabPlugin.load")(function* () {
      const connection = yield* ctx.integration.connection.active(integrationID)
      // Like v1, only stored logins drive workflow discovery; ambient GITLAB_TOKEN users are not probed.
      const stored = connection?.type === "credential" ? connection : undefined
      const credential = stored
        ? yield* ctx.integration.connection.resolve(stored).pipe(Effect.orElseSucceed(() => undefined))
        : undefined
      // models.yml is public, so a GITLAB_TOKEN user still gets every chat model, just not filtered.
      if (!stored || !credential || credential.type === "external")
        return yield* commit(connection, {
          chatModels: connection
            ? yield* discoverChat(providerInstanceUrl(yield* providers.get(providerID)))
            : undefined,
        })

      const provider = yield* providers.get(providerID)
      // An OAuth login pins the instance it was issued against; prefer it over ambient defaults.
      const instanceUrl =
        credential.type === "oauth" && typeof credential.metadata?.instanceUrl === "string"
          ? credential.metadata.instanceUrl
          : providerInstanceUrl(provider)
      const headers: Record<string, string> =
        credential.type === "oauth"
          ? { Authorization: `Bearer ${credential.access}` }
          : { "PRIVATE-TOKEN": credential.key }
      // The SDK owns project detection, GraphQL discovery, caching and token limits.
      const remote = yield* Effect.tryPromise({
        try: async (signal) => {
          const { discoverWorkflowModels } = await import("gitlab-ai-provider")
          return discoverWorkflowModels(
            {
              instanceUrl,
              getHeaders: () => headers,
              fetch: Object.assign(
                (input: Parameters<typeof fetch>[0], init?: RequestInit) =>
                  fetch(input, { ...init, signal: init?.signal ? AbortSignal.any([init.signal, signal]) : signal }),
                { preconnect: fetch.preconnect },
              ),
            },
            { workingDirectory: ctx.location.directory, cacheKey: stored.id },
          )
        },
        catch: (cause) => cause,
      }).pipe(
        // Discovered models are tied to this connection, so an unresponsive host would
        // otherwise keep the provider hidden and hold the permit for later switches.
        Effect.timeout(discoveryTimeout),
        Effect.catch((cause) =>
          Effect.logWarning("failed to discover GitLab workflow models", { cause }).pipe(Effect.as(undefined)),
        ),
      )
      return yield* commit(connection, {
        models: remote?.models,
        chatModels: yield* discoverChat(
          instanceUrl,
          remote?.models.map((model) => model.ref),
        ),
        connection,
      })
    })

    yield* ctx.integration.transform((editor) => {
      editor.method.update({
        integrationID,
        method: {
          id: methodID,
          type: "oauth",
          label: "Login with GitLab (OAuth)",
          form: Form.Fields.make([
            {
              type: "string",
              key: "instanceUrl",
              title: "GitLab instance URL",
              description: "Leave the default to use gitlab.com, or enter your self-managed GitLab URL.",
              placeholder: resolveDefaultInstanceUrl(),
              default: resolveDefaultInstanceUrl(),
              pattern: "^https?://\\S+$",
            },
          ]),
        },
        label: (value) => new URL(credentialInstanceUrl(value.metadata)).host,
        refresh: (value) => {
          const instanceUrl = credentialInstanceUrl(value.metadata)
          const clientID = credentialClientID(value.metadata)
          return exchange(
            http,
            instanceUrl,
            clientID,
            { grant_type: "refresh_token", refresh_token: value.refresh, redirect_uri: redirectURI },
            describeRefreshFailure,
          ).pipe(Effect.flatMap((tokens) => credential(instanceUrl, clientID, tokens)))
        },
        // Revoking the refresh token also revokes the access tokens issued with it.
        revoke: (value) =>
          http
            .execute(
              HttpClientRequest.post(`${credentialInstanceUrl(value.metadata)}/oauth/revoke`).pipe(
                HttpClientRequest.bodyUrlParams({
                  token: value.refresh,
                  token_type_hint: "refresh_token",
                  client_id: credentialClientID(value.metadata),
                }),
              ),
            )
            .pipe(
              Effect.flatMap((response) =>
                response.status >= 200 && response.status < 300
                  ? Effect.void
                  : Effect.fail(new Error(`GitLab revocation failed: HTTP ${response.status}`)),
              ),
              // Removal waits on this, so give up quickly; an unrevoked token just expires unused.
              Effect.timeout("5 seconds"),
            ),
        authorize: (answer) =>
          Effect.gen(function* () {
            // Capture once so the authorize request and the token exchange cannot
            // disagree if the environment changes mid-flow.
            const override = process.env.GITLAB_OAUTH_CLIENT_ID?.trim()
            const clientID = override || bundledClientID
            const url = new URL(
              (typeof answer.instanceUrl === "string" ? answer.instanceUrl.trim() : "") || resolveDefaultInstanceUrl(),
            )
            // Keep the path so instances served under a relative URL root (e.g. /gitlab) work.
            const instanceUrl = `${url.origin}${url.pathname.replace(/\/+$/, "")}`
            if (!override && url.host !== gitlabComHost)
              return yield* Effect.fail(
                new Error(
                  `The bundled GitLab OAuth application only exists on ${gitlabComHost}. To sign in to ${url.host},` +
                    ` register an OAuth application there with redirect URI ${redirectURI} and the \`${oauthScope}\`` +
                    ` scope (not marked "Confidential"), then set GITLAB_OAUTH_CLIENT_ID to its application ID.`,
                ),
              )
            const flow = yield* OauthLoopback.codeFlow({
              provider: "GitLab",
              port: callbackPort,
              host: callbackHost,
              // GitLab matches redirect_uri exactly, so the port cannot be ephemeral.
              inUse: (port) =>
                `GitLab login needs local port ${port}, but it is already in use. Stop the process using that port and try again.`,
            })

            return {
              mode: "auto" as const,
              url: `${instanceUrl}/oauth/authorize?${new URLSearchParams({
                client_id: clientID,
                redirect_uri: redirectURI,
                response_type: "code",
                state: flow.state,
                scope: oauthScope,
                code_challenge: flow.challenge,
                code_challenge_method: "S256",
              }).toString()}`,
              instructions: "Complete authorization in your browser. This window will close automatically.",
              callback: flow.callback((received) =>
                exchange(
                  http,
                  instanceUrl,
                  clientID,
                  {
                    grant_type: "authorization_code",
                    code: received.code,
                    redirect_uri: redirectURI,
                    code_verifier: flow.verifier,
                  },
                  describeGrantFailure,
                ).pipe(Effect.flatMap((tokens) => credential(instanceUrl, clientID, tokens))),
              ),
              submit: flow.submit,
            }
          }),
      })
    })

    // An OAuth login pins the instance it was issued against, so requests go there too.
    const login = yield* credentialSettings(ctx, integrationID, (value) =>
      value.type === "oauth" ? metadataSettings(value.metadata, ["instanceUrl"]) : {},
    )
    yield* ctx.provider.transform((editor) => {
      if (login.settings.instanceUrl && editor.get(providerID))
        editor.update(providerID, (provider) => {
          provider.settings = { ...provider.settings, ...login.settings }
        })
      const item = editor.get(providerID)
      const chat = loaded.chatModels
      if (!item || (!chat && !loaded.models?.length)) return
      // models.yml replaces every models.dev entry. Configured models still apply, after this transform.
      const base = chat ? [] : [...item.models.values()]
      editor.add({
        info: item.provider,
        sourceConnection: loaded.connection ?? item.sourceConnection,
        models: [
          ...base,
          ...(chat ?? []).map((model) => {
            const info: Model.Info = {
              ...Model.Info.default(providerID, Model.ID.make(model.id)),
              name: model.name,
              package: Provider.aisdk("gitlab-ai-provider"),
              capabilities: { tools: true, input: ["text", "image", "pdf"], output: ["text"], temperature: false },
              ...(model.limit ? { limit: model.limit } : {}),
            }
            // models.yml has no reasoning metadata, so the effort levels come from the model family.
            return { ...info, variants: Variant.resolve(info) }
          }),
          ...(loaded.models ?? [])
            .filter((model) => chat || !item.models.has(model.id))
            .map((model) => ({
              ...Model.Info.default(providerID, Model.ID.make(model.id)),
              name: `Agent Platform (${model.name})`,
              package: Provider.aisdk("gitlab-ai-provider"),
              settings: { workflowRef: model.ref },
              capabilities: { tools: true, input: ["text", "image", "pdf"], output: ["text"] },
              limit: { context: model.context, output: model.output },
            })),
        ],
      })
    })
    const refresh = loading.withPermit(ProviderRefresh.reloadIfChanged(load(), ctx.provider.reload()))
    yield* ProviderRefresh.onSwitch(integrationID, refresh)
    yield* refresh.pipe(Effect.forkScoped)

    yield* ctx.aisdk.hook(
      "sdk",
      Effect.fn(function* (evt) {
        if (evt.package !== "gitlab-ai-provider") return
        const mod = yield* Effect.promise(() => import("gitlab-ai-provider"))
        evt.sdk = mod.createGitLab({
          ...evt.options,
          instanceUrl:
            typeof evt.options.instanceUrl === "string"
              ? evt.options.instanceUrl
              : (process.env.GITLAB_INSTANCE_URL ?? "https://gitlab.com"),
          apiKey: typeof evt.options.apiKey === "string" ? evt.options.apiKey : process.env.GITLAB_TOKEN,
          aiGatewayHeaders: {
            "User-Agent": `${App.useragent(ctx.app)} gitlab-ai-provider/${mod.VERSION} (${os.platform()} ${os.release()}; ${os.arch()})`,
            "anthropic-beta": "context-1m-2025-08-07",
            ...evt.options.aiGatewayHeaders,
          },
          featureFlags: {
            duo_agent_platform_agentic_chat: true,
            duo_agent_platform: true,
            ...evt.options.featureFlags,
          },
        })
      }),
    )
    yield* ctx.aisdk.hook(
      "language",
      Effect.fn(function* (evt) {
        const featureFlags =
          typeof evt.options.featureFlags === "object" && evt.options.featureFlags ? evt.options.featureFlags : {}
        const id = evt.model.modelID ?? evt.model.id
        if (id.startsWith("duo-workflow-")) {
          const gitlab = yield* Effect.promise(() => import("gitlab-ai-provider"))
          const workflowRef =
            typeof evt.model.settings?.workflowRef === "string" ? evt.model.settings.workflowRef : undefined
          const workflowDefinition =
            typeof evt.model.settings?.workflowDefinition === "string"
              ? evt.model.settings.workflowDefinition
              : undefined
          const language = evt.sdk.workflowChat(gitlab.isWorkflowModel(id) ? id : "duo-workflow", {
            featureFlags,
            workflowDefinition,
            // The server's own cwd isn't the session's repository, and the provider detects the GitLab project from it.
            workingDirectory: ctx.location.directory,
          })
          if (workflowRef) language.selectedModelRef = workflowRef
          evt.language = language
          return
        }
        evt.language = evt.sdk.agenticChat(id, {
          aiGatewayHeaders: evt.options.aiGatewayHeaders,
          featureFlags,
        })
      }),
      { providerID: Provider.ID.gitlab },
    )
  }),
} satisfies PluginInternal.InternalPlugin)

function resolveDefaultInstanceUrl() {
  return process.env.GITLAB_INSTANCE_URL ?? "https://gitlab.com"
}

function providerInstanceUrl(provider: Provider.Info | undefined) {
  return typeof provider?.settings?.instanceUrl === "string"
    ? provider.settings.instanceUrl
    : resolveDefaultInstanceUrl()
}

function credentialInstanceUrl(metadata: Readonly<Record<string, unknown>> | undefined) {
  const value = metadata?.instanceUrl
  return typeof value === "string" && value ? value : resolveDefaultInstanceUrl()
}

// The application that issued the token. Credentials without a recorded client ID were
// issued by opencode-gitlab-auth, using GITLAB_OAUTH_CLIENT_ID or its default.
function credentialClientID(metadata: Readonly<Record<string, unknown>> | undefined) {
  return (
    (typeof metadata?.clientID === "string" ? metadata.clientID : undefined) ||
    process.env.GITLAB_OAUTH_CLIENT_ID?.trim() ||
    legacyClientID
  )
}

function describeClient(clientID: string) {
  const source =
    clientID === bundledClientID
      ? "bundled default"
      : clientID === legacyClientID
        ? "opencode-gitlab-auth application"
        : "from GITLAB_OAUTH_CLIENT_ID"
  return `client_id used: ${clientID.slice(0, 12)}... (${source})`
}

// GitLab returns one generic `invalid_grant` for a reused/expired code, a PKCE
// verifier mismatch, a redirect-URI mismatch, and a missing client-secret alike.
// Surface enough context to tell those apart without leaking the verifier/code.
function describeGrantFailure(detail: string, clientID: string) {
  const custom = clientID !== bundledClientID
  const hints = [
    "the authorization code was already used, or came from an older login attempt. Codes are" +
      " single-use and bound to one PKCE verifier, so a stale browser tab or a reloaded callback" +
      " page fails here. Start a completely fresh login.",
    `redirect_uri sent: ${redirectURI} — the application must register this exactly`,
    describeClient(clientID),
  ]
  if (custom) {
    hints.push(
      "confirm that application registers the redirect URI above, grants the `api` scope, and is" +
        ' NOT marked "Confidential" (PKCE requires a public client). Unset GITLAB_OAUTH_CLIENT_ID to' +
        " fall back to the bundled application.",
    )
  }
  return `${detail}\n\nLikely causes:\n- ${hints.join("\n- ")}`
}

function describeRefreshFailure(detail: string, clientID: string) {
  return (
    `${detail}\n\nThe GitLab refresh token was revoked, expired, or issued to a different OAuth` +
    ` application (${describeClient(clientID)}). Sign in to GitLab again.`
  )
}

function exchange(
  http: HttpClient.HttpClient,
  instanceUrl: string,
  clientID: string,
  body: Record<string, string>,
  describe: (detail: string, clientID: string) => string,
) {
  return Effect.gen(function* () {
    const response = yield* http
      .execute(
        HttpClientRequest.post(`${instanceUrl}/oauth/token`).pipe(
          HttpClientRequest.bodyUrlParams({ ...body, client_id: clientID }),
        ),
      )
      .pipe(Effect.mapError(() => new Error("GitLab token exchange request failed")))
    if (response.status < 200 || response.status >= 300) {
      const parsed = Option.getOrUndefined(decodeError(yield* response.text.pipe(Effect.orElseSucceed(() => ""))))
      const detail = parsed?.error_description || parsed?.error || `HTTP ${response.status}`
      const rejected = parsed?.error === "invalid_grant" || parsed?.error === "invalid_client"
      return yield* Effect.fail(new Error(rejected ? describe(detail, clientID) : detail))
    }
    return yield* HttpClientResponse.schemaBodyJson(Token)(response).pipe(
      Effect.mapError(() => new Error("Invalid GitLab token response")),
    )
  })
}

function credential(instanceUrl: string, clientID: string, tokens: typeof Token.Type) {
  return Effect.map(Clock.currentTimeMillis, (now) =>
    Credential.OAuth.make({
      type: "oauth",
      methodID,
      access: tokens.access_token,
      refresh: tokens.refresh_token,
      expires: now + (tokens.expires_in ?? 7200) * 1000,
      metadata: { instanceUrl, clientID },
    }),
  )
}
