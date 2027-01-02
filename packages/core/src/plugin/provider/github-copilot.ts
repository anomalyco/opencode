import type { IntegrationOAuthMethodRegistration } from "@opencode/plugin/effect/integration"
import type { SessionRequestKind, SessionTitle } from "@opencode/plugin/effect/session"
import { isRecord } from "@opencode/util/record"
import { Clock, Effect, Option, Schema } from "effect"
import { FetchHttpClient, HttpClient, HttpClientRequest, HttpClientResponse } from "effect/http"
import { IntegrationConnection } from "../../integration/connection.js"
import { Credential } from "../../credential.js"
import { CopilotModels } from "../../github-copilot/models.js"
import { App } from "../../app.js"
import { Integration } from "../../integration.js"
import { Model } from "../../model.js"
import { Agent } from "../../agent.js"
import { define } from "@opencode/plugin/effect/plugin"
import { Provider } from "../../provider.js"
import { SessionAffinity } from "../../session/affinity.js"
import type { Session } from "@opencode/schema/session"
import { SharedCache } from "../../shared-cache.js"
import { activeCredential, credentialSettings } from "./credential-settings.js"
import { ProviderRefresh } from "./refresh.js"
import type { PluginInternal } from "../internal.js"

const clientID = "Ov23li8tweQw6odWQebz"
const apiVersion = "2026-08-01"
const userApiVersion = "2025-04-01"
const pollingSafetyMargin = 3000
const methodID = Integration.MethodID.make("device")

const Device = Schema.Struct({
  verification_uri: Schema.String,
  user_code: Schema.String,
  device_code: Schema.String,
  interval: Schema.Number,
})
const Token = Schema.Struct({
  access_token: Schema.optional(Schema.String),
  error: Schema.optional(Schema.String),
  interval: Schema.optional(Schema.Number),
})
const User = Schema.Struct({
  chat_enabled: Schema.optional(Schema.Boolean),
  can_signup_for_limited: Schema.optional(Schema.Boolean),
  endpoints: Schema.optional(
    Schema.Struct({
      api: Schema.optional(Schema.String),
    }),
  ),
})
const decodeUser = Schema.decodeUnknownOption(User)
const AutoRoute = Schema.Struct({
  session_token: Schema.String,
  expires_at: Schema.Number,
  selected_model: Schema.Struct({ id: Schema.String }),
})
// `reroute` asks for a new pick on the next request while keeping this one if routing fails.
type SessionRoute = { model: string; account: string; tier?: string; token?: string; until: number; reroute?: boolean }
const JsonBody = Schema.fromJsonString(Schema.Unknown)
const decodeBody = Schema.decodeUnknownOption(JsonBody)

const oauth = (app: App.Info) =>
  ({
    integrationID: Integration.ID.make("github-copilot"),
    method: {
      id: methodID,
      type: "oauth",
      label: "Login with GitHub Copilot",
      form: [
        {
          type: "string",
          key: "deploymentType",
          title: "Select GitHub deployment type",
          required: true,
          options: [
            { label: "GitHub.com", value: "github.com", description: "Public" },
            { label: "GitHub Enterprise", value: "enterprise", description: "Data residency or self-hosted" },
          ],
        },
        {
          type: "string",
          key: "enterpriseUrl",
          title: "Enter your GitHub Enterprise URL or domain",
          placeholder: "company.ghe.com or https://company.ghe.com",
          required: true,
          when: [{ key: "deploymentType", op: "eq", value: "enterprise" }],
        },
      ],
    },
    authorize: (answer) =>
      Effect.gen(function* () {
        const enterprise = answer.deploymentType === "enterprise"
        const enterpriseUrl = typeof answer.enterpriseUrl === "string" ? answer.enterpriseUrl : undefined
        if (enterprise && !enterpriseUrl) return yield* Effect.fail(new Error("Enterprise URL is required"))
        const domain = enterprise ? normalizeDomain(enterpriseUrl ?? "") : "github.com"
        const urls = oauthURLs(domain)
        const device = yield* request(urls.device, {
          method: "POST",
          headers: headers(app),
          body: JSON.stringify({ client_id: clientID, scope: "read:user" }),
        }).pipe(Effect.map(Schema.decodeUnknownSync(Device)))
        const interval = Math.max(device.interval, 1) * 1000

        const poll = (wait: number): Effect.Effect<Credential.OAuth, unknown> =>
          request(urls.token, {
            method: "POST",
            headers: headers(app),
            body: JSON.stringify({
              client_id: clientID,
              device_code: device.device_code,
              grant_type: "urn:ietf:params:oauth:grant-type:device_code",
            }),
          }).pipe(
            Effect.map(Schema.decodeUnknownSync(Token)),
            Effect.flatMap((token) => {
              if (token.access_token) {
                const access = token.access_token
                return request(userURL(enterprise ? domain : undefined), {
                  headers: {
                    Accept: "application/json",
                    Authorization: `Bearer ${access}`,
                    "User-Agent": App.useragent(app),
                    "X-GitHub-Api-Version": userApiVersion,
                  },
                }).pipe(
                  Effect.map((user) => Option.getOrUndefined(decodeUser(user))),
                  // Only an explicit entitlement answer blocks login; a failed
                  // or malformed lookup must not turn a GitHub hiccup into a denial.
                  Effect.orElseSucceed(() => undefined),
                  Effect.flatMap((user) => {
                    const apiEndpoint = user?.endpoints?.api?.replace(/\/+$/, "")
                    const credential = Credential.OAuth.make({
                      type: "oauth",
                      methodID,
                      refresh: access,
                      access,
                      expires: 0,
                      ...((enterprise || apiEndpoint) && {
                        metadata: {
                          ...(enterprise ? { enterpriseUrl: domain } : {}),
                          ...(apiEndpoint ? { apiEndpoint } : {}),
                        },
                      }),
                    })
                    const denied = user && copilotEntitlementError(user)
                    if (!denied) return Effect.succeed(credential)
                    // An org-assigned seat can report chat_enabled: false to this
                    // OAuth app while the same token serves /models (#71212), so
                    // only keep the denial when the probe also fails.
                    return copilotModelsAccessible({
                      baseURL: apiEndpoint ?? baseURL(enterprise ? domain : undefined),
                      token: access,
                      app,
                    }).pipe(
                      Effect.flatMap((accessible) =>
                        accessible ? Effect.succeed(credential) : Effect.fail(new Error(denied)),
                      ),
                    )
                  }),
                )
              }
              if (token.error === "authorization_pending")
                return Effect.sleep(wait + pollingSafetyMargin).pipe(Effect.andThen(poll(wait)))
              if (token.error === "slow_down") {
                const next = token.interval && token.interval > 0 ? token.interval * 1000 : wait + 5000
                return Effect.sleep(next + pollingSafetyMargin).pipe(Effect.andThen(poll(next)))
              }
              return Effect.fail(new Error(`Device authorization failed${token.error ? `: ${token.error}` : ""}`))
            }),
          )

        return {
          mode: "auto" as const,
          url: device.verification_uri,
          instructions: `Enter code: ${device.user_code}`,
          callback: poll(interval),
        }
      }),
  }) satisfies IntegrationOAuthMethodRegistration

export const GithubCopilotPlugin = define({
  id: "opencode.provider.github.copilot",
  effect: Effect.fn(function* (ctx) {
    const providers = yield* Provider.Service
    const cache = yield* SharedCache.Service
    const http = yield* HttpClient.HttpClient
    const outbound = yield* FetchHttpClient.Fetch
    // Each Session keeps the model Copilot's Auto router picked until its token nears expiry, the Session is compacted,
    // its Auto tier changes or the account changes. The token unlocks the pick and its Auto discount; Copilot rejects it
    // for any other model.
    const routes = new Map<Session.ID, SessionRoute>()
    // The endpoint saved at login serves requests until the first refresh reads the account's current one, so an
    // Enterprise login doesn't send its token to the public host while that refresh is still running.
    const login = yield* credentialSettings(ctx, "github-copilot", (value) =>
      value.type === "oauth" ? { baseURL: copilotBaseURL(value.metadata) } : {},
    )
    yield* ctx.integration.transform((editor) => {
      editor.method.remove("github-copilot", { type: "key" })
      // models.dev lists GITHUB_TOKEN, which git and Actions usually set without Copilot access. GitHub's Copilot CLI
      // reads a dedicated token from COPILOT_GITHUB_TOKEN first.
      editor.method.update({
        integrationID: Provider.ID.githubCopilot,
        method: { type: "env", names: ["COPILOT_GITHUB_TOKEN"] },
      })
      editor.method.update(oauth(ctx.app))
    })
    const connected = yield* ctx.integration.connection.active("github-copilot")
    const discovered = yield* ProviderRefresh.start({
      integrationID: "github-copilot",
      initial: (connected ? { pending: true } : {}) as {
        readonly baseURL?: string
        readonly token?: string
        readonly models?: CopilotModels.Snapshot
        readonly tiers?: readonly string[]
        readonly connection?: Effect.Success<ReturnType<typeof ctx.integration.connection.active>>
        readonly pending?: true
      },
      active: ctx.integration.connection.active("github-copilot"),
      reload: ctx.provider.reload(),
      load: Effect.fn("GithubCopilotPlugin.load")(function* (previous, options) {
        const { connection, credential } = yield* activeCredential(ctx, "github-copilot")
        const token = copilotToken(credential)
        if (!connection || !token) return { connection, value: {}, poll: false }
        const metadata = credential?.type === "oauth" ? credential.metadata : undefined
        // The account's API endpoint changes with its plan, so read it again on every refresh; the one stored at
        // login is the fallback.
        const endpoint = yield* cache
          .get({
            key: `github-copilot-endpoint:${IntegrationConnection.key(connection)}`,
            ...options,
            load: ctx.integration.connection.resolve(connection).pipe(
              Effect.flatMap((current) =>
                copilotToken(current)
                  ? HttpClient.filterStatusOk(http)
                      .execute(
                        HttpClientRequest.get(
                          userURL(
                            current?.type === "oauth" && typeof current.metadata?.enterpriseUrl === "string"
                              ? current.metadata.enterpriseUrl
                              : undefined,
                          ),
                        ).pipe(
                          HttpClientRequest.setHeaders({
                            Accept: "application/json",
                            Authorization: `Bearer ${copilotToken(current)}`,
                            "User-Agent": App.useragent(ctx.app),
                            "X-GitHub-Api-Version": userApiVersion,
                          }),
                        ),
                      )
                      .pipe(
                        Effect.flatMap(HttpClientResponse.schemaBodyJson(User)),
                        Effect.map((user) => user.endpoints?.api?.replace(/\/+$/, "")),
                        Effect.timeout("5 seconds"),
                      )
                  : Effect.fail(new Error("GitHub Copilot connection has no token")),
              ),
            ),
          })
          .pipe(Effect.orElseSucceed(() => undefined))
        const url = endpoint || copilotBaseURL(metadata)
        const headers = (yield* providers.get(Provider.ID.githubCopilot))?.headers ?? {}
        const key = modelsKey(connection, url, headers)
        const discovery = yield* Effect.all(
          {
            models: cache
              .get({
                key,
                ...options,
                load: ctx.integration.connection.resolve(connection).pipe(
                  Effect.map(copilotToken),
                  Effect.flatMap((current) =>
                    current
                      ? CopilotModels.load(http, url, {
                          ...headers,
                          Authorization: `Bearer ${current}`,
                          "User-Agent": App.useragent(ctx.app),
                          "X-GitHub-Api-Version": apiVersion,
                        })
                      : Effect.fail(new Error("GitHub Copilot connection has no token")),
                  ),
                ),
              })
              .pipe(Effect.orElseSucceed(() => undefined)),
            tiers: cache
              .get({
                key: `${key}:tiers`,
                ...options,
                load: ctx.integration.connection.resolve(connection).pipe(
                  Effect.map(copilotToken),
                  Effect.flatMap((current) =>
                    current
                      ? CopilotModels.loadTiers(http, url, {
                          ...headers,
                          Authorization: `Bearer ${current}`,
                          "User-Agent": App.useragent(ctx.app),
                          "X-GitHub-Api-Version": apiVersion,
                        })
                      : Effect.fail(new Error("GitHub Copilot connection has no token")),
                  ),
                  Effect.timeout("5 seconds"),
                ),
              })
              // Cap the wait across SharedCache retries so a stalled /meta cannot hold back /models.
              .pipe(
                Effect.timeout("5 seconds"),
                Effect.orElseSucceed(() =>
                  IntegrationConnection.key(previous.connection) === IntegrationConnection.key(connection)
                    ? previous.tiers
                    : undefined,
                ),
              ),
          },
          { concurrency: 2 },
        )
        return {
          connection,
          value: {
            baseURL: url,
            token,
            models: discovery.models,
            tiers: discovery.tiers,
            connection,
          },
        }
      }),
    })

    yield* ctx.provider.transform((evt) => {
      const item = evt.get(Provider.ID.githubCopilot)
      if (!item) return
      const loaded = discovered.current
      const url = loaded.baseURL ?? (typeof login.settings.baseURL === "string" ? login.settings.baseURL : baseURL())
      // Generate.image runs outside a session and skips the `http.request` hook, so image models carry the
      // same client and API-version headers directly; ModelResolver supplies the bearer token.
      const imageHeaders = {
        "User-Agent": App.useragent(ctx.app),
        "X-GitHub-Api-Version": apiVersion,
      }
      if (loaded.models) {
        // Until the account's tiers are known, offer the standard ones and let Copilot's router check them.
        const router = CopilotModels.autoModel(url, loaded.models, loaded.tiers ?? CopilotModels.standardTiers)
        const derived = Array.from(
          CopilotModels.derive(url, loaded.models, Array.from(item.models.values())).values(),
        ).map((model) =>
          model.type === "image" ? { ...model, headers: Provider.mergeHeaders(imageHeaders, model.headers) } : model,
        )
        evt.add({
          info: item.provider,
          models: [...derived, ...(router ? [router] : [])],
          sourceConnection: loaded.connection,
        })
        return
      }
      // Without the live model list, the models.dev type and package say which Copilot API serves
      // each model: image means Images, Anthropic means Messages, OpenAI means Responses, and anything else
      // falls back to the model ID.
      for (const id of item.models.keys()) {
        evt.models.update(item.provider.id, id, (model) => {
          const route = CopilotModels.routeFor(
            model.modelID ?? model.id,
            model.type === "image"
              ? "images"
              : model.package === "@opencode/ai/providers/anthropic"
                ? "messages"
                : model.package === "@opencode/ai/providers/openai"
                  ? "responses"
                  : undefined,
            url,
          )
          model.package = route.package
          model.settings = Provider.mergeOverlay(model.settings, { baseURL: route.baseURL })
          if (route.endpoint === "images") model.headers = Provider.mergeHeaders(imageHeaders, model.headers)
          // models.dev lists PDF input for Gemini, which Copilot serves only on /chat/completions, and that API
          // rejects PDF parts.
          if (route.endpoint === "chat")
            model.capabilities.input = model.capabilities.input.filter((item) => item !== "pdf")
        })
      }
      // Most accounts have Auto, so offer it until the first live list settles.
      if (loaded.pending)
        evt.models.update(item.provider.id, CopilotModels.auto, (model) =>
          Object.assign(model, CopilotModels.pendingAuto(url)),
        )
    })
    yield* ctx.model.transform((models) => {
      if (models.get(Provider.ID.githubCopilot, Model.ID.make("gpt-5-chat-latest"))) {
        models.update(Provider.ID.githubCopilot, Model.ID.make("gpt-5-chat-latest"), (model) => {
          // This chat-only alias conflicts with the Copilot GPT-5 Responses route,
          // so hide it only for Copilot rather than for every provider catalog.
          model.enabled = false
        })
      }
    })
    yield* ctx.session.hook(
      "model.request",
      (evt) =>
        Effect.gen(function* () {
          const session = yield* ctx.session
            .get({ sessionID: evt.sessionID })
            .pipe(Effect.orElseSucceed(() => undefined))
          const interaction = interactionType(evt.kind, session?.parentID !== undefined)
          evt.headers["X-Interaction-Type"] = interaction
          evt.headers["X-Interaction-Id"] = session ? SessionAffinity.get(session) : evt.sessionID
          if (interaction !== "conversation-agent") evt.headers["x-initiator"] = "agent"
          const route = routes.get(evt.sessionID)
          if (route?.token && route.model === evt.model.id) evt.headers["Copilot-Session-Token"] = route.token
        }),
      { providerID: Provider.ID.githubCopilot },
    )
    const route = Effect.fn("GithubCopilotPlugin.route")(function* (
      sessionID: Session.ID,
      tier: string | undefined,
      previous: SessionRoute | undefined,
    ) {
      const loaded = discovered.current
      if (!loaded.baseURL || !loaded.token || !loaded.models)
        return yield* Effect.die(new Error("Copilot Auto is unavailable: could not load the account's model list"))
      if (!CopilotModels.autoModel(loaded.baseURL, loaded.models))
        return yield* Effect.die(new Error("Copilot Auto is not available for this account"))
      const user = yield* ctx.session.context({ sessionID }).pipe(
        Effect.map((messages) => messages.findLast((message) => message.type === "user")),
        Effect.orElseSucceed(() => undefined),
      )
      const headers = (yield* providers.get(Provider.ID.githubCopilot))?.headers ?? {}
      const picked = yield* HttpClient.filterStatusOk(http)
        .execute(
          HttpClientRequest.post(`${loaded.baseURL}/auto`).pipe(
            HttpClientRequest.setHeaders({
              ...headers,
              Authorization: `Bearer ${loaded.token}`,
              "User-Agent": App.useragent(ctx.app),
              "X-GitHub-Api-Version": apiVersion,
            }),
            HttpClientRequest.bodyJsonUnsafe({
              prompt: user?.text ?? "",
              ...(user?.files?.some((file) => file.mime.startsWith("image/")) ? { has_image: true } : {}),
              ...(tier ? { tier } : {}),
            }),
          ),
        )
        .pipe(
          Effect.flatMap(HttpClientResponse.schemaBodyJson(AutoRoute)),
          Effect.timeout("5 seconds"),
          Effect.tapError((cause) => Effect.logWarning("Copilot Auto routing failed", { cause })),
          Effect.option,
        )
      const now = yield* Clock.currentTimeMillis
      const pickedModel = Option.isSome(picked) ? loaded.models.get(picked.value.selected_model.id) : undefined
      if (Option.isSome(picked) && pickedModel && CopilotModels.isChat(pickedModel))
        return {
          model: picked.value.selected_model.id,
          account: loaded.token,
          tier,
          token: picked.value.session_token,
          // Route again before the token can expire mid-request.
          until: picked.value.expires_at * 1000 - 5 * 60_000,
        }
      // Keep the last pick while its token is valid, like Copilot's own clients, and try routing again next request.
      if (previous) return previous
      if (tier)
        return yield* Effect.die(
          new Error(
            Option.isSome(picked)
              ? `Copilot Auto tier '${tier}' selected an unavailable model`
              : `Copilot Auto could not select tier '${tier}'`,
          ),
        )
      const models = Array.from(loaded.models.values()).filter(CopilotModels.isChat)
      const fallback =
        models.find((model) => model.is_chat_fallback) ?? models.find((model) => model.billing?.auto_discount)
      // An Auto-only model needs the session token from the router, not a direct request.
      if (!fallback) return yield* Effect.die(new Error("Copilot Auto could not select a model"))
      // Retry routing soon when the router fails or picks a model this client cannot serve.
      return { model: fallback.id, account: loaded.token, until: now + 5 * 60_000 }
    })
    yield* ctx.session.hook(
      "experimental.model.resolve",
      (evt) =>
        Effect.gen(function* () {
          if (evt.model.id !== CopilotModels.auto) return
          // Titles never route, but the title hook needs the list to find Copilot's utility model.
          if (!discovered.current.models) yield* discovered.settled.pipe(Effect.timeoutOption("10 seconds"))
          if (evt.kind === "title") return
          const tier = evt.model.variant === "default" ? undefined : evt.model.variant
          // An unknown tier list leaves the tier to Copilot's router, which routes tiers it doesn't know untiered.
          if (tier && discovered.current.tiers && !discovered.current.tiers.includes(tier))
            return yield* Effect.die(new Error(`Copilot Auto tier '${tier}' is not enabled for this account`))
          const now = yield* Clock.currentTimeMillis
          const cached = routes.get(evt.sessionID)
          const usable =
            cached && cached.until > now && cached.account === discovered.current.token && cached.tier === tier
              ? cached
              : undefined
          const current = usable && !usable.reroute ? usable : yield* route(evt.sessionID, tier, usable)
          for (const [id, route] of routes) if (route.until <= now) routes.delete(id)
          routes.set(evt.sessionID, current)
          evt.model = Model.Ref.make({ providerID: Provider.ID.githubCopilot, id: Model.ID.make(current.model) })
        }),
      { providerID: Provider.ID.githubCopilot },
    )
    // Compaction rewrites the prompt, so the request after it routes again, like Copilot's own clients. The compaction
    // request itself still carries the current pick's token.
    yield* ctx.session.hook(
      "compaction",
      (evt) =>
        Effect.sync(() => {
          const route = routes.get(evt.sessionID)
          if (route) route.reroute = true
        }),
      { providerID: Provider.ID.githubCopilot },
    )
    // GitHub's integration guide designates session naming as a utility scenario served by
    // free, rate-limited utility models. Any failure leaves the result unset so the normal
    // billable title path still runs.
    yield* ctx.session.hook(
      "title",
      (evt) =>
        Effect.gen(function* () {
          const loaded = discovered.current
          if (!loaded.baseURL || !loaded.token || !loaded.models) return
          const agent = yield* ctx.agent
            .get({ agentID: Agent.ID.make("title") })
            .pipe(Effect.orElseSucceed(() => undefined))
          if (agent?.data.model) return
          const model = utilityTitleModels.find((id) => {
            const candidate = loaded.models?.get(id)
            return candidate !== undefined && CopilotModels.isChat(candidate)
          })
          if (!model) return
          evt.result = yield* utilityTitle(
            { baseURL: loaded.baseURL, token: loaded.token, model, app: ctx.app, fetch: outbound },
            evt,
          ).pipe(
            Effect.tapError((cause) => Effect.logDebug("Copilot utility title failed", { model, cause })),
            Effect.orElseSucceed(() => undefined),
          )
        }),
      { providerID: Provider.ID.githubCopilot },
    )
    yield* ctx.session.hook(
      "http.request",
      (evt) =>
        Effect.gen(function* () {
          // The Messages route sends the token as `x-api-key`, the OpenAI routes as a bearer token.
          const token =
            evt.request.headers.get("x-api-key") ?? evt.request.headers.get("authorization")?.replace(/^Bearer\s+/i, "")
          if (!token) return
          const text = yield* Effect.promise(() => evt.request.clone().text())
          const body = Option.getOrUndefined(decodeBody(text))
          applyHeaders(evt.request.headers, token, ctx.app, requestMetadata(evt.request.url, body))
        }),
      { providerID: Provider.ID.githubCopilot },
    )
  }),
} satisfies PluginInternal.InternalPlugin)

function modelsKey(
  connection: Parameters<typeof IntegrationConnection.key>[0],
  url: string,
  headers: Record<string, string>,
) {
  const fingerprint = SharedCache.fingerprint(JSON.stringify(Object.entries(headers).toSorted()))
  return `github-copilot:${IntegrationConnection.key(connection)}:${url}:${fingerprint}`
}

function normalizeDomain(input: string) {
  return input.replace(/^https?:\/\//, "").replace(/\/$/, "")
}

function oauthURLs(domain: string) {
  return {
    device: `https://${domain}/login/device/code`,
    token: `https://${domain}/login/oauth/access_token`,
  }
}

function userURL(enterprise?: string) {
  return `${enterprise ? `https://api.${normalizeDomain(enterprise)}` : "https://api.github.com"}/copilot_internal/user`
}

function baseURL(enterprise?: string) {
  return enterprise ? `https://copilot-api.${normalizeDomain(enterprise)}` : "https://api.githubcopilot.com"
}

// Positive proof the token can use Copilot: /models answers with a non-empty
// list. Any failure (status, malformed body, network) counts as no proof, so
// the caller keeps the entitlement denial instead of guessing.
export function copilotModelsAccessible(input: { baseURL: string; token: string; app: App.Info; fetch?: Fetch }) {
  const send = input.fetch ?? fetch
  return Effect.tryPromise({
    try: async (signal) => {
      const response = await send(`${input.baseURL.replace(/\/+$/, "")}/models`, {
        signal,
        headers: {
          Authorization: `Bearer ${input.token}`,
          "User-Agent": App.useragent(input.app),
          "X-GitHub-Api-Version": apiVersion,
        },
      })
      if (!response.ok) return false
      const body: unknown = await response.json().catch(() => undefined)
      return isRecord(body) && Array.isArray(body.data) && body.data.length > 0
    },
    catch: (cause) => cause,
  }).pipe(Effect.orElseSucceed(() => false))
}

// GitHub reports Copilot access on /copilot_internal/user; OAuth itself succeeds
// for any GitHub account, so this is the only signal that the account can chat.
export function copilotEntitlementError(user: { chat_enabled?: boolean; can_signup_for_limited?: boolean }) {
  if (user.chat_enabled !== false) return
  if (user.can_signup_for_limited)
    return "This GitHub account is not signed up for GitHub Copilot. Sign up for Copilot Free at https://github.com/features/copilot/plans and connect again."
  return "This GitHub account does not have GitHub Copilot access. It needs an active Copilot subscription or a seat assigned by an organization."
}

// A /connect login keeps its token as `refresh`; COPILOT_GITHUB_TOKEN arrives as a key.
function copilotToken(credential: Credential.Value | undefined) {
  if (credential?.type === "oauth") return credential.refresh
  if (credential?.type === "key") return credential.key
}

export function copilotBaseURL(metadata?: Readonly<Record<string, unknown>>) {
  const endpoint = metadata?.apiEndpoint
  if (typeof endpoint === "string" && endpoint) return endpoint
  const enterprise = metadata?.enterpriseUrl
  return baseURL(typeof enterprise === "string" ? enterprise : undefined)
}

function headers(app: App.Info) {
  return {
    Accept: "application/json",
    "Content-Type": "application/json",
    "User-Agent": App.useragent(app),
  }
}

function request(url: string, init: RequestInit) {
  return Effect.tryPromise({
    try: async (signal) => {
      const response = await fetch(url, { ...init, signal })
      if (!response.ok) throw new Error(`Request failed: ${response.status}`)
      return response.json()
    },
    catch: (cause) => cause,
  })
}

type Fetch = (input: Parameters<typeof fetch>[0], init?: RequestInit) => Promise<Response>

// Matches the Copilot client: gpt-4o-mini is the "small utility" model; when an account
// lacks it the request falls through to the regular title path instead of another guess.
const utilityTitleModels = ["gpt-4o-mini"]

const UtilityCompletion = Schema.Struct({
  choices: Schema.Array(Schema.Struct({ message: Schema.Struct({ content: Schema.NullOr(Schema.String) }) })),
})
const decodeUtilityCompletion = Schema.decodeUnknownEffect(Schema.fromJsonString(UtilityCompletion))

// This issues its own /chat/completions call instead of steering core's title request.
// The `session.title` hook exposes `model` read-only, so pointing core at another model
// would mean widening that contract and re-resolving inside SessionModelRequest; rewriting
// the body in `http.request` is worse still, since the endpoint (/responses for GPT-5,
// /v1/messages for Claude) is fixed before that hook runs and gpt-4o-mini only serves
// /chat/completions. Utility titles are Copilot-specific, stateless, non-streaming, and
// free, so a small request here costs less than a core seam. Trade-offs: no session
// usage record for the title step (the call bills nothing) and no `http.*` hook visibility.
export function utilityTitle(
  input: { baseURL: string; token: string; model: string; app: App.Info; fetch?: Fetch },
  request: Pick<SessionTitle, "sessionID" | "system" | "messages" | "options">,
) {
  const send = input.fetch ?? fetch
  const text = (parts: ReadonlyArray<{ type: string; text?: string | null }>) =>
    parts.flatMap((part) => (part.type === "text" && typeof part.text === "string" ? [part.text] : [])).join("\n")
  const messages = [
    ...(request.system.length ? [{ role: "system", content: text(request.system) }] : []),
    ...request.messages.map((message) => ({ role: message.role, content: text(message.content) })),
  ]
  return Effect.tryPromise({
    try: async (signal) => {
      const response = await send(`${input.baseURL}/chat/completions`, {
        method: "POST",
        signal,
        headers: {
          Authorization: `Bearer ${input.token}`,
          "Content-Type": "application/json",
          "User-Agent": App.useragent(input.app),
          "X-GitHub-Api-Version": apiVersion,
          "Openai-Intent": "conversation-edits",
          "X-Interaction-Type": "agent-session-name-generation",
          "X-Interaction-Id": request.sessionID,
          "x-initiator": "agent",
        },
        body: JSON.stringify({
          model: input.model,
          messages,
          stream: false,
          ...(typeof request.options.maxTokens === "number" ? { max_tokens: request.options.maxTokens } : {}),
        }),
      })
      if (!response.ok) throw new Error(`Utility title request failed: ${response.status}`)
      return response.text()
    },
    catch: (cause) => cause,
  }).pipe(
    Effect.timeout("20 seconds"),
    Effect.flatMap(decodeUtilityCompletion),
    Effect.flatMap((completion) => {
      const title = completion.choices[0]?.message.content?.trim()
      return title ? Effect.succeed(title) : Effect.fail(new Error("Utility title response was empty"))
    }),
  )
}

function applyHeaders(headers: Headers, token: string | undefined, app: App.Info, metadata: RequestMetadata) {
  if (token) {
    headers.delete("authorization")
    headers.delete("x-api-key")
    headers.set("Authorization", `Bearer ${token}`)
  }
  headers.set("User-Agent", App.useragent(app))
  headers.set("Openai-Intent", "conversation-edits")
  headers.set("X-GitHub-Api-Version", apiVersion)
  // The step may already have declared itself agent-initiated (subagent, title, compaction);
  // the body can only ever escalate to "agent", never back to "user".
  if (metadata.agent) headers.set("x-initiator", "agent")
  else if (!headers.has("x-initiator")) headers.set("x-initiator", "user")
  if (metadata.vision) headers.set("Copilot-Vision-Request", "true")
}

// Mirrors the Copilot client's X-Interaction-Type vocabulary: the agent loop is the default,
// nested sessions are subagents, and title/compaction are the two utility overrides.
function interactionType(kind: SessionRequestKind, child: boolean) {
  if (kind === "title") return "conversation-background"
  if (kind === "compaction") return "conversation-compaction"
  if (child) return "conversation-subagent"
  return "conversation-agent"
}

type RequestMetadata = ReturnType<typeof requestMetadata>

function requestMetadata(url: string, body: unknown) {
  if (!isRecord(body)) return { agent: false, vision: false }
  if (Array.isArray(body.input)) {
    const last = body.input.at(-1)
    return {
      agent: !isRecord(last) || last.role !== "user",
      // Tool results carry their images in `output`, user messages in `content`.
      vision: body.input.some(
        (item) =>
          isRecord(item) &&
          [item.content, item.output].some(
            (parts) => Array.isArray(parts) && parts.some((part) => isRecord(part) && part.type === "input_image"),
          ),
      ),
    }
  }
  if (!Array.isArray(body.messages)) return { agent: false, vision: false }
  const last = body.messages.at(-1)
  if (url.includes("completions")) {
    const previous = body.messages.at(-2)
    return {
      // Chat Completions moves tool-result images into a user message after the tool messages.
      agent: !isRecord(last) || last.role !== "user" || (isRecord(previous) && previous.role === "tool"),
      vision: body.messages.some(
        (message) =>
          isRecord(message) &&
          Array.isArray(message.content) &&
          message.content.some((part) => isRecord(part) && part.type === "image_url"),
      ),
    }
  }
  const content = isRecord(last) && Array.isArray(last.content) ? last.content : []
  return {
    agent:
      !isRecord(last) || last.role !== "user" || !content.some((part) => isRecord(part) && part.type !== "tool_result"),
    vision: body.messages.some(
      (message) =>
        isRecord(message) &&
        Array.isArray(message.content) &&
        message.content.some(
          (part) =>
            isRecord(part) &&
            (part.type === "image" ||
              (part.type === "tool_result" &&
                Array.isArray(part.content) &&
                part.content.some((nested) => isRecord(nested) && nested.type === "image"))),
        ),
    ),
  }
}
