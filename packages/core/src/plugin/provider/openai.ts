import { Message } from "@opencode/ai/effect"
import type { IntegrationOAuthMethodRegistration } from "@opencode/plugin/effect/integration"
import { define } from "@opencode/plugin/effect/plugin"
import type { SessionRequest } from "@opencode/plugin/effect/session"
import { Clock, Context, Deferred, Effect, Exit, Option, Schema, Semaphore, Stream } from "effect"
import { HttpClient } from "effect/http"
import type { Server } from "node:http"
import { App } from "../../app.js"
import { Credential } from "../../credential.js"
import { Integration } from "../../integration.js"
import { Model } from "../../model.js"
import { OauthLoopback } from "../../oauth/loopback.js"
import { OauthCallbackPage } from "../../oauth/page.js"
import { OauthRedirect } from "../../oauth/redirect.js"
import { Provider } from "../../provider.js"
import { Session } from "../../session.js"
import { SessionAffinity } from "../../session/affinity.js"
import { SessionMessage } from "../../session/message.js"
import { UsageAccounts } from "../../usage-accounts.js"
import type { PluginInternal } from "../internal.js"
import { configuredSettings } from "./configured.js"
import { activeCredential, storedCredential } from "./credential-settings.js"
import { OpenAISubscriptionModels } from "./openai-subscription-models.js"
import { OpenAIUsage } from "./openai-usage.js"
import { ProviderRefresh } from "./refresh.js"

const clientID = "app_EMoamEEZ73f0CkXaXp7hrann"
const issuer = "https://auth.openai.com"
const callbackPort = 1455
const callbackFallbackPort = 1457
const callbackBindAttempts = 10
const callbackBindRetryDelay = 200

export const CallbackBindRetryDelay = Context.Reference<number>("@opencode/OpenAI/CallbackBindRetryDelay", {
  defaultValue: () => callbackBindRetryDelay,
})
const pollingSafetyMargin = 3000
const codexBaseURL = "https://chatgpt.com/backend-api/codex"
const browserMethodID = Integration.MethodID.make("chatgpt-browser")
const headlessMethodID = Integration.MethodID.make("chatgpt-headless")
// Used when the catalog has no Codex list: Codex rejects gpt-5.5 and older models, including gpt-5.3-codex-spark,
// for ChatGPT accounts.
const codexDisallowed = new Set(["gpt-5.6"])
// The image models the Codex client generates and edits with on the Codex login.
const codexImageModels = new Set(["gpt-image-2"])

type TokenResponse = {
  id_token: string
  access_token: string
  refresh_token: string
  expires_in?: number
}

const Claims = Schema.fromJsonString(
  Schema.Struct({
    chatgpt_account_id: Schema.optional(Schema.String),
    organizations: Schema.optional(Schema.Array(Schema.Struct({ id: Schema.String }))),
    "https://api.openai.com/auth": Schema.optional(
      Schema.Struct({ chatgpt_account_id: Schema.optional(Schema.String) }),
    ),
  }),
)
const decodeClaims = Schema.decodeUnknownOption(Claims)

const browser = (app: App.Info) =>
  ({
    integrationID: Integration.ID.make("openai"),
    method: {
      id: browserMethodID,
      type: "oauth",
      label: "Codex browser (legacy)",
    },
    authorize: () =>
      Effect.gen(function* () {
        const pkce = yield* OauthLoopback.pkce()
        const state = OauthLoopback.random()
        const code = yield* Deferred.make<string, Error>()
        // Lazy so runtimes without a loopback listener (workerd) never evaluate node:http.
        const { createServer } = yield* Effect.promise(() => import("node:http"))
        const server = createServer((request, response) => {
          const url = new URL(request.url ?? "/", "http://localhost")
          if (url.pathname !== "/auth/callback") {
            response.writeHead(404).end("Not found")
            return
          }
          const error = url.searchParams.get("error_description") ?? url.searchParams.get("error")
          const value = url.searchParams.get("code")
          if (error) {
            Deferred.doneUnsafe(code, Exit.fail(new Error(error)))
            response
              .writeHead(400, { "Content-Type": "text/html" })
              .end(
                url.searchParams.get("state") === state && url.searchParams.get("error") === "access_denied"
                  ? OauthCallbackPage.cancelled({ provider: "ChatGPT" })
                  : OauthCallbackPage.error(error, { provider: "ChatGPT" }),
              )
            return
          }
          if (!value || url.searchParams.get("state") !== state) {
            const message = value ? "Invalid OAuth state" : "Missing authorization code"
            Deferred.doneUnsafe(code, Exit.fail(new Error(message)))
            response
              .writeHead(400, { "Content-Type": "text/html" })
              .end(OauthCallbackPage.error(message, { provider: "ChatGPT" }))
            return
          }
          Deferred.doneUnsafe(code, Exit.succeed(value))
          response
            .writeHead(200, { "Content-Type": "text/html" })
            .end(OauthCallbackPage.success({ provider: "ChatGPT" }))
        })
        const port = yield* listen(server)
        yield* Effect.addFinalizer(() => Effect.sync(() => server.close()))
        const redirect = `http://localhost:${port}/auth/callback`
        return {
          mode: "auto" as const,
          url: authorizeURL(redirect, pkce, state),
          instructions: "Complete authorization in your browser. This window will close automatically.",
          callback: Deferred.await(code).pipe(
            Effect.flatMap((value) => exchange(value, redirect, pkce, app)),
            Effect.map((tokens) => credential(browserMethodID, tokens)),
          ),
          submit: OauthRedirect.submit({ state, callback: code, received: (value) => value }),
        }
      }),
    refresh: (value) => refresh(browserMethodID, value, app),
  }) satisfies IntegrationOAuthMethodRegistration

function listen(server: Server) {
  return Effect.flatMap(CallbackBindRetryDelay, (retryDelay) =>
    bind(server, callbackPort).pipe(
      Effect.as(callbackPort),
      Effect.catchIf(addressInUse, () =>
        cancel(callbackPort).pipe(
          Effect.ignore,
          Effect.andThen(Effect.sleep(retryDelay)),
          Effect.andThen(bindWithRetry(server, callbackPort, callbackBindAttempts - 1, retryDelay)),
          Effect.as(callbackPort),
          Effect.catchIf(addressInUse, () =>
            bindWithRetry(server, callbackFallbackPort, callbackBindAttempts, retryDelay).pipe(
              Effect.as(callbackFallbackPort),
              Effect.catchIf(addressInUse, () =>
                Effect.fail(
                  new Error(
                    `OpenAI browser login needs local port ${callbackPort} or ${callbackFallbackPort}, but both are already in use. Stop the processes using those ports or choose Codex device code (legacy), then try again.`,
                  ),
                ),
              ),
            ),
          ),
        ),
      ),
    ),
  )
}

function bindWithRetry(server: Server, port: number, attempts: number, retryDelay: number): Effect.Effect<void, Error> {
  return bind(server, port).pipe(
    Effect.catchIf(
      (error) => addressInUse(error) && attempts > 1,
      () => Effect.sleep(retryDelay).pipe(Effect.andThen(bindWithRetry(server, port, attempts - 1, retryDelay))),
    ),
  )
}

function bind(server: Server, port: number) {
  return Effect.callback<void, Error>((resume) => {
    const onError = (error: Error) => resume(Effect.fail(error))
    server.once("error", onError)
    server.listen(port, "localhost", () => {
      server.off("error", onError)
      resume(Effect.void)
    })
  })
}

function cancel(port: number) {
  return Effect.tryPromise({
    try: (signal) =>
      fetch(`http://localhost:${port}/cancel`, {
        signal: AbortSignal.any([signal, AbortSignal.timeout(2000)]),
      }),
    catch: (cause) => cause,
  })
}

function addressInUse(error: Error) {
  return "code" in error && error.code === "EADDRINUSE"
}

const headless = (app: App.Info) =>
  ({
    integrationID: Integration.ID.make("openai"),
    method: {
      id: headlessMethodID,
      type: "oauth",
      label: "Codex device code (legacy)",
    },
    authorize: () =>
      Effect.gen(function* () {
        const device = yield* request<{ device_auth_id: string; user_code: string; interval: string }>(
          `${issuer}/api/accounts/deviceauth/usercode`,
          {
            method: "POST",
            headers: headers("application/json", app),
            body: JSON.stringify({ client_id: clientID }),
          },
        )
        const interval = Math.max(Number.parseInt(device.interval) || 5, 1) * 1000
        return {
          mode: "auto" as const,
          url: `${issuer}/codex/device`,
          instructions: `Enter code: ${device.user_code}`,
          callback: Effect.gen(function* () {
            while (true) {
              const response = yield* Effect.tryPromise({
                try: (signal) =>
                  fetch(`${issuer}/api/accounts/deviceauth/token`, {
                    method: "POST",
                    headers: headers("application/json", app),
                    body: JSON.stringify({ device_auth_id: device.device_auth_id, user_code: device.user_code }),
                    signal,
                  }),
                catch: (cause) => cause,
              })
              if (response.ok) {
                const data = (yield* Effect.promise(() => response.json())) as {
                  authorization_code: string
                  code_verifier: string
                }
                return credential(
                  headlessMethodID,
                  yield* exchange(
                    data.authorization_code,
                    `${issuer}/deviceauth/callback`,
                    { verifier: data.code_verifier, challenge: "" },
                    app,
                  ),
                )
              }
              if (response.status !== 403 && response.status !== 404) {
                return yield* Effect.fail(new Error(`Device authorization failed: ${response.status}`))
              }
              yield* Effect.sleep(interval + pollingSafetyMargin)
            }
          }),
        }
      }),
    refresh: (value) => refresh(headlessMethodID, value, app),
  }) satisfies IntegrationOAuthMethodRegistration

// Persistent mode is a session instruction, so turning it on or off reaches the model as a durable, in-order update.
const PERSISTENT_KEY = "openai.persistent-mode"
const PERSISTENT_INSTRUCTIONS = `<persistent_mode>
Persistent mode is active until a later update disables it. Follow the user's goals through to a verified result. Respect explicit time limits, scope, pauses and stop requests.
Before finishing, consider what you would do if the user said "keep going". If another in-scope step would materially improve or verify the result, do it now. Try another approach when blocked. Share progress on long tasks. Finish when the goal is met or you need the user's help; do not invent busywork.
</persistent_mode>`

// HACK: Persistent mode's deadline and clock are recorded as hidden synthetic messages, then rewritten to developer
// messages on the way out. A proper mechanism replaces this later this week; do not copy it.
const PERSISTENT_REMINDER = "openai.persistent-reminder"
// OpenAI's turn budget for gpt-6.3-astra, minus its pointer to a clock tool opencode doesn't have.
const PERSISTENT_BUDGET = `# Instructions

Be extremely persistent. Use your 24-hour time budget fully to produce the best answer you can. Keep improving and verifying your work before submitting your final answer.

Before ending your turn, ask yourself what you would do next if the user simply replied “keep going.” If that would meaningfully improve, complete, or verify the requested result and is within scope, do it now and reassess.

You will be given a deadline to complete your task. Make sure to be as thorough as possible within that time budget.`
const PERSISTENT_BUDGET_MS = 86_400_000
const PERSISTENT_RENEWAL_MS = 43_200_000
const PERSISTENT_CLOCK_MS = 1_000
const PersistentReminder = Schema.Struct({
  clock: Schema.Number,
  budget: Schema.optionalKey(Schema.Struct({ deadline: Schema.Number, renewed: Schema.Number })),
})
const decodeReminder = Schema.decodeUnknownOption(PersistentReminder)

const utc = (at: number) => `${new Date(at).toISOString().slice(0, 19).replace("T", " ")} UTC`

const isPersistent = (model: Model.Ref | undefined) =>
  model?.providerID === Provider.ID.openai && model.variant === "persistent"

export const OpenAIPersistentRemindersPlugin = define({
  id: "opencode.provider.openai.persistent-reminders",
  effect: Effect.fn(function* (ctx) {
    // HACK: core's own session service, until plugins can read history (planned with this hack's replacement). Every
    // reminder carries the state after it, so the newest one survives compaction, restarts and reloads.
    const sessions = yield* Session.Service
    const reminderOf = (message: SessionMessage.Info) =>
      message.type === "synthetic" ? decodeReminder(message.metadata?.[PERSISTENT_REMINDER]) : Option.none()
    const lastReminder = Effect.fn("OpenAIPersistentReminders.last")(function* (sessionID: Session.ID, pages: number) {
      let cursor: SessionMessage.ID | undefined
      for (let page = 0; page < pages; page++) {
        const messages = yield* sessions.messages({
          sessionID,
          type: "synthetic",
          order: "desc",
          limit: 20,
          cursor: cursor === undefined ? undefined : { id: cursor, direction: "next" },
        })
        const found = Option.firstSomeOf(messages.map(reminderOf))
        if (Option.isSome(found) || messages.length < 20) return Option.getOrUndefined(found)
        cursor = messages.at(-1)?.id
      }
      return undefined
    })
    yield* ctx.session.hook("experimental.step", (event) =>
      Effect.gen(function* () {
        const remind = (texts: ReadonlyArray<string>, state: typeof PersistentReminder.Type) =>
          texts.forEach((text) => event.messages.push({ text, metadata: { [PERSISTENT_REMINDER]: state } }))
        const entries = yield* ctx.session.instructions.entry.list({ sessionID: event.sessionID })
        const active =
          entries.some((entry) => entry.key === PERSISTENT_KEY) &&
          !(yield* ctx.session.get({ sessionID: event.sessionID })).parentID
        if (!active) {
          // Persistent steps each leave a reminder, so a live budget is among the newest synthetic messages.
          const last = yield* lastReminder(event.sessionID, 1)
          if (last?.budget)
            remind(["The previous reasoning budget and deadline no longer apply."], { clock: last.clock })
          return
        }
        // The newest reminder in the window since the last compaction is the session's newest one.
        const window = yield* sessions.context(event.sessionID)
        const shown = Option.getOrUndefined(Option.firstSomeOf(window.toReversed().map(reminderOf)))
        const last = shown ?? (yield* lastReminder(event.sessionID, Number.POSITIVE_INFINITY))
        const now = yield* Clock.currentTimeMillis
        // Nothing happened since the last reminders, as when a control or a move takes over the boundary: no new turn.
        const idle = window.length > 0 && Option.isSome(reminderOf(window[window.length - 1]))
        const budget = event.first && !idle ? undefined : last?.budget
        const renew = budget === undefined || now - budget.renewed >= PERSISTENT_RENEWAL_MS
        const renewed = renew ? now : budget.renewed
        const deadline = renew ? now + PERSISTENT_BUDGET_MS : budget.deadline
        // A compacted window no longer shows the budget, even while its deadline carries on.
        const full = budget === undefined || shown?.budget === undefined
        const tick = full || shown === undefined || now - shown.clock >= PERSISTENT_CLOCK_MS
        remind(
          [
            ...(full
              ? [
                  `<developer_instructions>${PERSISTENT_BUDGET}</developer_instructions>\n\nThe task deadline is ${utc(deadline)}.`,
                ]
              : renew
                ? [
                    `<developer_instructions>The task deadline is ${utc(deadline)}. This replaces the previous task deadline.</developer_instructions>`,
                  ]
                : []),
            ...(tick ? [`<current_time_reminder>It is ${utc(now)}.</current_time_reminder>`] : []),
          ],
          { clock: tick ? now : (shown?.clock ?? now), budget: { deadline, renewed } },
        )
      }).pipe(
        Effect.catchCause((cause) =>
          Effect.logWarning("failed to remind Persistent mode", { sessionID: event.sessionID, cause }),
        ),
      ),
    )
    const asDeveloper = (event: SessionRequest) =>
      Effect.sync(() => {
        if (!event.messages.some((message) => message.metadata?.[PERSISTENT_REMINDER] !== undefined)) return
        event.messages = event.messages.map((message) =>
          message.metadata?.[PERSISTENT_REMINDER] === undefined
            ? message
            : Message.make({
                id: message.id,
                role: "system",
                content: message.content.flatMap((part) => (part.type === "text" ? [part] : [])),
              }),
        )
      })
    for (const name of ["context", "compaction", "generate"] as const) yield* ctx.session.hook(name, asDeveloper)
  }),
})
export const OpenAIPlugin = define({
  id: "opencode.provider.openai",
  effect: Effect.fn(function* (ctx) {
    const loading = Semaphore.makeUnsafe(1)
    let chatgpt: Credential.OAuth | undefined

    const load = Effect.fn("OpenAIPlugin.load")(function* () {
      const { credential } = yield* storedCredential(ctx, "openai")
      const previous = chatgpt
      chatgpt =
        credential?.type === "oauth" &&
        (credential.methodID === browserMethodID || credential.methodID === headlessMethodID)
          ? credential
          : undefined
      return (
        (previous === undefined) !== (chatgpt === undefined) ||
        previous?.metadata?.accountID !== chatgpt?.metadata?.accountID
      )
    })

    yield* ctx.integration.transform((editor) => {
      editor.method.update(browser(ctx.app))
      editor.method.update(headless(ctx.app))
    })
    yield* load()
    const client = yield* HttpClient.HttpClient
    yield* UsageAccounts.subscription(
      "openai",
      Effect.gen(function* () {
        if (!chatgpt) return []
        const { credential } = yield* activeCredential(ctx, "openai")
        if (
          credential?.type !== "oauth" ||
          (credential.methodID !== browserMethodID && credential.methodID !== headlessMethodID)
        )
          return []
        return yield* OpenAIUsage.read(client, credential)
      }),
    )
    // Temporary: the Codex list from models.dev, see openai-subscription-models.ts.
    const plan = yield* OpenAISubscriptionModels.track("openai-codex", ctx.provider.reload())
    // Config applies after provider plugins, so read it here: a custom baseURL may not decode zstd.
    const configured = yield* configuredSettings(Provider.ID.openai)
    yield* ctx.provider.transform((providers) => {
      const item = providers.get(Provider.ID.openai)
      if (!item) return
      const account = chatgpt?.metadata?.accountID
      providers.update(item.provider.id, (provider) => {
        provider.settings = Provider.mergeOverlay(provider.settings, {
          transport: provider.settings?.transport ?? "websocket",
          ...(chatgpt ? { baseURL: codexBaseURL } : {}),
          // The ChatGPT backend rejects uncompressed bodies over ~1 MiB and decodes zstd.
          ...(chatgpt && configured?.baseURL === undefined ? { encoding: provider.settings?.encoding ?? "zstd" } : {}),
        })
        if (!chatgpt) return
        provider.headers = Provider.mergeHeaders(provider.headers, {
          originator: "opencode",
          "x-codex-beta-features": "remote_compaction_v2",
          ...(typeof account === "string" ? { "chatgpt-account-id": account } : {}),
        })
      })
    })
    yield* ctx.model.transform((models) => {
      for (const model of models.list(Provider.ID.openai)) {
        // ChatGPT-plan tokens only authorize codex-eligible models, and the
        // subscription covers usage, so hide the rest and zero the cost.
        models.update(model.providerID, model.id, (draft) => {
          const apiID = draft.modelID ?? draft.id
          if (apiID === "gpt-6.3-astra" && !draft.variants.some((variant) => variant.id === "persistent")) {
            draft.variants = [
              ...draft.variants,
              {
                id: Model.VariantID.make("persistent"),
                settings: {
                  reasoningEffort: "disabled",
                  reasoningSummary: "auto",
                  include: ["reasoning.encrypted_content"],
                },
              },
            ]
          }
          if (!chatgpt) return
          if (plan.current) {
            if (!plan.current.has(draft.id)) {
              draft.enabled = false
              return
            }
            const modalities = plan.current.get(draft.id)
            if (modalities) draft.capabilities = Model.mergeCapabilities(modalities, draft.capabilities)
            draft.cost = []
            return
          }
          if (Schema.is(Schema.Struct({ mode: Schema.Literal("pro") }))(draft.body?.reasoning)) {
            draft.enabled = false
            return
          }
          if (draft.type === "image") {
            if (codexImageModels.has(apiID)) draft.cost = []
            else draft.enabled = false
            return
          }
          const match = apiID.match(/^gpt-(\d+)(?:\.(\d+))?/)
          const major = Number(match?.[1])
          const minor = Number(match?.[2] ?? 0)
          if (codexDisallowed.has(apiID) || !match || !(major > 5 || (major === 5 && minor > 5))) {
            draft.enabled = false
            return
          }
          draft.cost = []
        })
      }
    })
    yield* ctx.session.hook(
      "model.request",
      (evt) =>
        Effect.gen(function* () {
          if (!chatgpt) return
          if (evt.baseURL && URL.canParse(evt.baseURL) && new URL(evt.baseURL).origin === "https://api.openai.com")
            evt.baseURL = codexBaseURL
          const session = yield* ctx.session
            .get({ sessionID: evt.sessionID })
            .pipe(Effect.orElseSucceed(() => undefined))
          evt.headers.originator = "opencode"
          // ChatGPT routes its prompt cache on this header, so children share the parent's.
          evt.headers["session-id"] = session ? SessionAffinity.get(session) : evt.sessionID
        }),
      { providerID: Provider.ID.openai },
    )
    // A session without its own model runs its agent's, so the agent decides then.
    const syncPersistent = (sessionID: Session.ID) =>
      Effect.gen(function* () {
        const session = yield* ctx.session.get({ sessionID })
        // The default agent comes first.
        const agents = session.model ? [] : (yield* ctx.agent.list()).data
        const agent = session.agent === undefined ? agents[0] : agents.find((item) => item.id === session.agent)
        const active = isPersistent(session.model ?? agent?.model)
        const entries = yield* ctx.session.instructions.entry.list({ sessionID })
        const present = entries.some((entry) => entry.key === PERSISTENT_KEY)
        if (active && !present)
          yield* ctx.session.instructions.entry.put({ sessionID, key: PERSISTENT_KEY, value: PERSISTENT_INSTRUCTIONS })
        if (!active && present) yield* ctx.session.instructions.entry.remove({ sessionID, key: PERSISTENT_KEY })
      }).pipe(Effect.catchCause((cause) => Effect.logWarning("failed to sync Persistent mode", { sessionID, cause })))
    // A prompt is admitted before its step reads instructions, so the first Persistent step already sees them.
    yield* ctx.session.hook("prompt", (event) => syncPersistent(event.sessionID))
    // Switching mid-turn applies from the next step.
    yield* ctx.event.subscribe({ types: ["session.model.selected", "session.agent.selected"] }).pipe(
      Stream.runForEach((event) => syncPersistent(event.data.sessionID)),
      Effect.forkScoped({ startImmediately: true }),
    )
    // The ChatGPT backend rejects a requested output limit, and OpenAI counts one against rate limits.
    const omitOutputLimit = (evt: SessionRequest) =>
      Effect.sync(() => {
        delete evt.options.maxTokens
      })
    for (const name of ["context", "compaction"] as const)
      yield* ctx.session.hook(name, omitOutputLimit, { providerID: Provider.ID.openai })
    yield* ProviderRefresh.onSwitch(
      "openai",
      loading.withPermit(ProviderRefresh.reloadIfChanged(load(), ctx.provider.reload())),
    )
  }),
} satisfies PluginInternal.InternalPlugin)

function headers(contentType: string, app: App.Info) {
  return { "Content-Type": contentType, "User-Agent": App.useragent(app) }
}

function exchange(code: string, redirect: string, pkce: OauthLoopback.Pkce, app: App.Info) {
  return request<TokenResponse>(`${issuer}/oauth/token`, {
    method: "POST",
    headers: headers("application/x-www-form-urlencoded", app),
    body: new URLSearchParams({
      grant_type: "authorization_code",
      code,
      redirect_uri: redirect,
      client_id: clientID,
      code_verifier: pkce.verifier,
    }).toString(),
  })
}

function refresh(methodID: Integration.MethodID, value: Pick<Credential.OAuth, "refresh" | "metadata">, app: App.Info) {
  return request<TokenResponse>(`${issuer}/oauth/token`, {
    method: "POST",
    headers: headers("application/x-www-form-urlencoded", app),
    body: new URLSearchParams({
      grant_type: "refresh_token",
      refresh_token: value.refresh,
      client_id: clientID,
    }).toString(),
  }).pipe(
    Effect.map((tokens) => {
      const next = credential(methodID, tokens)
      return Credential.OAuth.make({ ...next, metadata: next.metadata ?? value.metadata })
    }),
  )
}

function request<A>(url: string, init: RequestInit) {
  return Effect.tryPromise({
    try: async (signal) => {
      const response = await fetch(url, { ...init, signal })
      if (!response.ok) throw new Error(`Request failed: ${response.status}`)
      return response.json() as Promise<A>
    },
    catch: (cause) => cause,
  })
}

function credential(methodID: Integration.MethodID, tokens: TokenResponse) {
  const accountID = extractAccountID(tokens)
  return Credential.OAuth.make({
    type: "oauth",
    methodID,
    refresh: tokens.refresh_token,
    access: tokens.access_token,
    expires: Date.now() + (tokens.expires_in ?? 3600) * 1000,
    metadata: accountID ? { accountID } : undefined,
  })
}

function authorizeURL(redirect: string, pkce: OauthLoopback.Pkce, state: string) {
  return `${issuer}/oauth/authorize?${new URLSearchParams({
    response_type: "code",
    client_id: clientID,
    redirect_uri: redirect,
    scope: "openid profile email offline_access",
    code_challenge: pkce.challenge,
    code_challenge_method: "S256",
    id_token_add_organizations: "true",
    codex_cli_simplified_flow: "true",
    state,
    originator: "opencode",
  })}`
}

function extractAccountID(tokens: TokenResponse) {
  return claim(tokens.id_token) ?? claim(tokens.access_token)
}

function claim(token: string) {
  const part = token.split(".")[1]
  if (!part) return
  const claims = Option.getOrUndefined(decodeClaims(Buffer.from(part, "base64url").toString()))
  if (!claims) return
  return (
    claims.chatgpt_account_id ??
    claims["https://api.openai.com/auth"]?.chatgpt_account_id ??
    claims.organizations?.[0]?.id
  )
}
