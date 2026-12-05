import type { Context } from "@opencode/plugin/effect/plugin"
import { define } from "@opencode/plugin/effect/plugin"
import { Model } from "@opencode/schema/model"
import { Clock, Deferred, Effect, Exit, Option, Schema } from "effect"
import { HttpClient, HttpClientRequest } from "effect/http"
import type { ServerResponse } from "node:http"
import { Credential } from "../../credential.js"
import { Flag } from "../../flag.js"
import { Integration } from "../../integration.js"
import { OauthDPoP } from "../../oauth/dpop.js"
import { OauthLoopback } from "../../oauth/loopback.js"
import { OauthCallbackPage } from "../../oauth/page.js"
import { OauthRedirect } from "../../oauth/redirect.js"
import { Provider } from "../../provider.js"
import { Variant } from "../../variant.js"
import type { PluginInternal } from "../internal.js"
import { ProviderRefresh } from "./refresh.js"
import { SubscriptionModels } from "./subscription-models.js"

// Google AI plan sign-in ("Connect with Gemini" to Google; never shown to users). The IDs are plan-neutral so a new
// eligible plan only changes the display strings below.
const providerID = Provider.ID.make("google-ai-plan")
const integrationID = Integration.ID.make("google-ai-plan")
const methodID = Integration.MethodID.make("google")
const plan = "Google AI Ultra"
const name = `${plan} plan`
const label = "Sign in with Google (AI Ultra)"
const plansURL = "https://one.google.com/ai"
// Google's allowlisted Desktop app client. Desktop client secrets are not confidential (RFC 8252), but /token needs it.
const clientID = "680186431664-n77kagmc2shlutibutg718vdv027dpl1.apps.googleusercontent.com"
const clientSecret = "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"
const tokenURL = "https://oauth2.googleapis.com/token"
const revokeURL = "https://oauth2.googleapis.com/revoke"
const quotaScope = "https://www.googleapis.com/auth/generative-language.peruserquota"
const baseURL = "https://generativelanguage.googleapis.com/v1beta"
const modelPackage = "@opencode/ai/providers/google/interactions"
// Google sends a refresh token only with fresh consent, so a sign-in that got none asks for consent next time.
const reconsentKey = "google-ai-plan-reconsent"
// The release models with Google's official names, Google's default first. models.dev's `google-ai-plan` list decides
// which models show, since other IDs fail on the per-user quota endpoint; this table is the fallback when the catalog has
// none.
const models: Record<string, string> = {
  "gemini-4-hydrogen": "Gemini 4 Hydrogen",
  "gemini-4-neon": "Gemini 4 Neon",
  "gemini-4-carbon": "Gemini 4 Carbon",
  "gemini-3.5-flash-lite": "Gemini 3.5 Flash-Lite",
  "gemini-flash-lite-latest": "Gemini Flash-Lite Latest",
}

const Tokens = Schema.Struct({
  access_token: Schema.String,
  refresh_token: Schema.optional(Schema.String),
  expires_in: Schema.Number,
  id_token: Schema.optional(Schema.String),
  scope: Schema.optional(Schema.String),
})
const decodeTokens = Schema.decodeUnknownOption(Schema.fromJsonString(Tokens))
const decodeError = Schema.decodeUnknownOption(
  Schema.fromJsonString(
    Schema.Struct({
      error: Schema.Union([Schema.String, Schema.Struct({ message: Schema.optional(Schema.String) })]),
    }),
  ),
)
const decodeClaims = Schema.decodeUnknownOption(
  Schema.fromJsonString(
    Schema.Struct({
      iss: Schema.String,
      aud: Schema.String,
      exp: Schema.Number,
      sub: Schema.String,
      email: Schema.optional(Schema.String),
      nonce: Schema.optional(Schema.String),
    }),
  ),
)
const Metadata = Schema.Struct({
  email: Schema.optional(Schema.String),
  sub: Schema.String,
  dpopKey: OauthDPoP.Key,
  dpopNonce: Schema.optional(Schema.String),
})
const decodeMetadata = Schema.decodeUnknownOption(Metadata)

export const GoogleAIPlanPlugin = define({
  id: "opencode.provider.google-ai-plan",
  effect: Effect.fn(function* (ctx) {
    if (!(yield* Flag.enabled("google_ai_plan"))) return
    const http = yield* HttpClient.HttpClient
    const integrations = yield* Integration.Service
    const credentials = yield* Credential.Service
    yield* ctx.integration.transform((editor) => {
      editor.update(integrationID, (integration) => {
        integration.name = name
      })
      editor.method.update({
        integrationID,
        method: { id: methodID, type: "oauth", label },
        label: (value) => Option.getOrUndefined(decodeMetadata(value.metadata))?.email,
        refresh: (value) => refresh(http, value),
        authorize: () => authorize(http, ctx.storage),
        revoke: (value) => revoke(http, value),
      })
      // Google's naming: the API-key option is "Gemini API key", kept apart from plan sign-in.
      const google = Integration.ID.make("google")
      if (editor.get(google))
        editor.update(google, (integration) => {
          integration.name = "Gemini API key"
        })
      const key = editor.method
        .list(google)
        .find((method): method is Extract<typeof method, { type: "key" }> => method.type === "key")
      if (key) editor.method.update({ integrationID: google, method: { ...key, label: "Gemini API key" } })
    })
    // Temporary: the plan's list from models.dev, see subscription-models.ts.
    const listed = yield* SubscriptionModels.track("google-ai-plan", ctx.provider.reload())
    yield* ctx.provider.transform((editor) => {
      const google = editor.get(Provider.ID.make("google"))
      if (!google) return
      // Listed models missing from `models` follow its entries, under the catalog's name.
      const ids = [...new Set([...Object.keys(models), ...(listed.current ?? [])])].filter(
        (id) => listed.current?.has(id) ?? true,
      )
      editor.add({
        info: {
          ...Provider.Info.empty(providerID),
          name,
          integrationID,
          package: modelPackage,
          // Google requires clients to allow requests on this endpoint up to 60 minutes.
          settings: { baseURL, headerTimeout: 3_600_000, chunkTimeout: 3_600_000 },
        },
        // In the order of `models`, so Hydrogen, Google's recommended default, is the first choice after sign-in.
        models: ids.flatMap((id) => {
          const model = google.models.get(Model.ID.make(id))
          if (!model) return []
          return [
            {
              ...model,
              providerID,
              name: models[id] ?? model.name,
              package: modelPackage,
              // The catalog may have spelled the efforts for generateContent; respell them for Interactions.
              variants: Variant.resolve({ ...model, package: modelPackage }, [
                { type: "effort", values: model.variants.map((variant) => variant.id) },
              ]),
              // Show thinking with Google's default thinking level too, not only with a named effort.
              settings: { ...model.settings, thinkingSummaries: "auto" },
              // Usage counts against the plan.
              cost: [],
            },
          ]
        }),
      })
    })
    // Google's recommended default for new sessions, unless the user configured one.
    yield* ctx.model.transform((editor) => {
      if (editor.default.get() || !editor.get(providerID, "gemini-4-hydrogen")) return
      editor.default.set(providerID, "gemini-4-hydrogen")
    })
    // The provider appears once a sign-in connects it, so reload when the active account changes.
    yield* ProviderRefresh.onSwitch(integrationID, ctx.provider.reload())
    yield* ctx.session.hook(
      "http.request",
      (event) =>
        Effect.sync(() => {
          // The Google package sends the token as an API key; this endpoint takes it as a bearer token and rejects keys.
          const token = event.request.headers.get("x-goog-api-key")
          const url = new URL(event.request.url)
          url.pathname = url.pathname.replace(/\/interactions$/, "/interactions:createPerUserQuota")
          const request = new Request(url.toString(), event.request)
          request.headers.delete("x-goog-api-key")
          if (token) request.headers.set("authorization", `Bearer ${token}`)
          // Google attributes traffic by a plain <harness>/<semver> User-Agent, not App.useragent's longer form.
          request.headers.set(
            "user-agent",
            `opencode/${/^\d+\.\d+\.\d+/.test(ctx.app.version) ? ctx.app.version : "0.0.0"}`,
          )
          event.request = request
        }),
      { providerID },
    )
    yield* ctx.session.hook(
      "http.response",
      Effect.fn(function* (event) {
        const status = event.response.status
        if (status !== 400 && status !== 402 && status !== 403 && status !== 429) return
        const text = yield* Effect.promise(() => event.response.clone().text())
        const error = Option.getOrUndefined(decodeError(text))?.error
        if (!error) return
        const message = typeof error === "string" ? error : (error.message ?? "")
        const wait = retryAfter(event.response.headers.get("retry-after")) || retryIn(message)
        const unavailable = unsupported(status, message, wait)
        const copy = unavailable ?? describe(status, message, text, wait)
        if (!copy) return
        yield* Effect.promise(() => event.response.body?.cancel() ?? Promise.resolve())
        // 402 and a "usage limit" 429 are quota errors, which OpenCode shows once and doesn't retry. Any other 429 is
        // a per-minute limit and keeps its headers, so OpenCode waits Retry-After and retries.
        const keep = status === 429 && !unavailable
        const headers = keep ? new Headers(event.response.headers) : undefined
        // Google's guidance: without a Retry-After, wait 15 seconds (or the time the message gives).
        if (headers && !headers.has("retry-after")) headers.set("retry-after", String(Math.ceil(wait) || 15))
        event.response = Response.json({ error: { message: copy } }, { status: keep ? 429 : 402, headers })
      }),
      { providerID },
    )
    // Admitted requests are charged even when they fail, so transient errors get Google's two retries, 2s then 4s.
    // `attempt` is the attempt about to run: 2 is the first retry.
    yield* ctx.session.hook(
      "retry",
      (event) =>
        Effect.sync(() => {
          if (!event.decision.retry || (event.error.status !== 503 && event.error.status !== 504)) return
          event.decision =
            event.attempt > 3 ? { retry: false } : { retry: true, delay: 2000 * 2 ** (event.attempt - 2) }
        }),
      { providerID },
    )
    // Google's guidance: on a 401, refresh the access token and replay the request once.
    yield* ctx.session.hook(
      "retry",
      Effect.fn(function* (event) {
        if (event.error.status !== 401 || event.attempt !== 2) return
        const connection = yield* integrations.connection.active(integrationID)
        if (connection?.type !== "credential") return
        const current = yield* credentials.get(connection.id)
        if (current?.value.type !== "oauth" || current.value.methodID !== methodID) return
        const rejected = current.value.access
        const refreshed = yield* credentials
          .refresh(current.id, {
            stale: (value) => value.access === rejected,
            refresh: (value) => refresh(http, value),
          })
          .pipe(Effect.orElseSucceed(() => undefined))
        if (refreshed) event.decision = { retry: true, delay: 0 }
      }),
      { providerID },
    )
  }),
} satisfies PluginInternal.InternalPlugin)

const authorize = (http: HttpClient.HttpClient, storage: Context["storage"]) =>
  Effect.gen(function* () {
    const reconsent = (yield* storage.get(reconsentKey)) === true
    const { verifier, challenge } = yield* OauthLoopback.pkce()
    const state = random()
    const nonce = random()
    const key = yield* Effect.promise(OauthDPoP.key)
    // `response` is the browser's pending callback request; a pasted redirect has none.
    const callback = yield* Deferred.make<{ code: string; response?: ServerResponse }, Error>()
    const { port } = yield* OauthLoopback.listenLoopback({
      port: 0,
      closeConnections: true,
      handler: (request, response) => {
        const url = new URL(request.url ?? "/", "http://127.0.0.1")
        if (request.method !== "GET" || url.pathname !== "/oauth2callback") {
          response.writeHead(404).end()
          return
        }
        // A stray request (a stale tab, a prefetch) must not end the sign-in, so only a matching state settles it.
        if (url.searchParams.get("state") !== state) {
          response.writeHead(400).end("Invalid OAuth state")
          return
        }
        const error = callbackError(url.searchParams)
        if (error) {
          response
            .writeHead(400, { "Content-Type": "text/html" })
            .end(
              url.searchParams.get("error") === "access_denied"
                ? OauthCallbackPage.cancelled({ provider: name })
                : OauthCallbackPage.error(error, { provider: name }),
            )
          Deferred.doneUnsafe(callback, Exit.fail(new Error(error)))
          return
        }
        if (!Deferred.doneUnsafe(callback, Exit.succeed({ code: url.searchParams.get("code") ?? "", response })))
          response.writeHead(409).end("OAuth callback already received")
      },
    })
    const redirect = `http://127.0.0.1:${port}/oauth2callback`
    return {
      mode: "auto" as const,
      url: `https://accounts.google.com/o/oauth2/v2/auth?${new URLSearchParams({
        client_id: clientID,
        redirect_uri: redirect,
        response_type: "code",
        scope: `openid email profile ${quotaScope}`,
        access_type: "offline",
        code_challenge: challenge,
        code_challenge_method: "S256",
        state,
        nonce,
        // Google's guidance: omit prompt, unless the last sign-in came back without a refresh token.
        ...(reconsent ? { prompt: "consent" } : {}),
      }).toString()}`,
      instructions: "Complete Google sign-in in your browser.",
      callback: Effect.gen(function* () {
        const request = yield* Deferred.await(callback)
        const respond = (error?: string) => OauthLoopback.answer(request.response, name, error)
        return yield* signIn(http, storage, { code: request.code, redirect, verifier, nonce, key }).pipe(
          Effect.tap(() => respond()),
          Effect.tapError((error) => respond(error.message)),
          // Bun's server.closeAllConnections() leaves an unanswered callback response pending.
          Effect.onInterrupt(() => Effect.sync(() => request.response?.destroy())),
        )
      }),
      // Not `OauthRedirect.submit`: a pasted cancellation gets the same neutral message as the browser's.
      submit: (pasted: string) =>
        OauthRedirect.pasted(pasted, state).pipe(
          Effect.flatMap((result) => {
            const error = callbackError(result.params)
            return error
              ? Deferred.fail(callback, new Error(error))
              : Deferred.succeed(callback, { code: result.params.get("code") ?? "" })
          }),
          Effect.asVoid,
        ),
    }
  })

const signIn = (
  http: HttpClient.HttpClient,
  storage: Context["storage"],
  input: { code: string; redirect: string; verifier: string; nonce: string; key: OauthDPoP.Key },
) =>
  Effect.gen(function* () {
    // The code-exchange proof's jti is the code's hash, and a code is single-use, so this is never retried.
    const result = yield* post(
      http,
      {
        grant_type: "authorization_code",
        code: input.code,
        code_verifier: input.verifier,
        redirect_uri: input.redirect,
      },
      { key: input.key, jti: yield* Effect.promise(() => sha256(input.code)) },
    )
    const tokens = result.tokens
    if (!tokens)
      return yield* Effect.fail(new Error(`Google sign-in failed: ${result.error ?? `HTTP ${result.status}`}`))
    if (!tokens.refresh_token) {
      yield* storage.set(reconsentKey, true)
      return yield* Effect.fail(new Error("Google didn't return a refresh token. Sign in again to approve access."))
    }
    if (!tokens.id_token)
      return yield* Effect.fail(new Error("Google didn't return the expected tokens. Sign in again."))
    if (!tokens.scope?.split(" ").includes(quotaScope))
      return yield* Effect.fail(new Error("Google didn't grant access to your plan. Sign in again and approve access."))
    const now = yield* Clock.currentTimeMillis
    const claims = Option.getOrUndefined(
      decodeClaims(Buffer.from(tokens.id_token.split(".")[1] ?? "", "base64url").toString()),
    )
    if (
      !claims ||
      !["https://accounts.google.com", "accounts.google.com"].includes(claims.iss) ||
      claims.aud !== clientID ||
      claims.nonce !== input.nonce ||
      claims.exp * 1000 < now - 60_000
    )
      return yield* Effect.fail(new Error("Google returned an unexpected identity. Sign in again."))
    // Google's guidance: refresh once right away, so a bad key or proof fails here instead of an hour later.
    const credential = yield* refresh(
      http,
      Credential.OAuth.make({
        type: "oauth",
        methodID,
        access: tokens.access_token,
        refresh: tokens.refresh_token,
        expires: now + tokens.expires_in * 1000,
        metadata: { email: claims.email, sub: claims.sub, dpopKey: input.key },
      }),
    )
    yield* storage.set(reconsentKey, false)
    return credential
  })

const refresh = (http: HttpClient.HttpClient, value: Credential.OAuth) =>
  Effect.gen(function* () {
    const metadata = Option.getOrUndefined(decodeMetadata(value.metadata))
    if (!metadata) return yield* Effect.fail(new Error(`Sign in again to keep using your ${name}.`))
    const form = { grant_type: "refresh_token", refresh_token: value.refresh }
    const proof: { key: OauthDPoP.Key; nonce?: string; iat?: number } = {
      key: metadata.dpopKey,
      nonce: metadata.dpopNonce,
    }
    let result = yield* post(http, form, { ...proof, jti: random(24) })
    // Two rejections are fixed by retrying once each, in either order. A stale nonce (and none at all after sign-in,
    // since sign-in and refresh use separate nonces) gets `use_dpop_nonce` with a fresh nonce. A clock more than 10s
    // ahead of Google's gets `invalid_dpop_proof`; the retry takes the proof time from the response's `Date` header.
    for (let retry = 0; retry < 2; retry++) {
      if (result.error === "use_dpop_nonce" && result.nonce && proof.nonce !== result.nonce) proof.nonce = result.nonce
      else if (result.error === "invalid_dpop_proof" && proof.iat === undefined && result.serverTime)
        proof.iat = result.serverTime
      else break
      result = yield* post(http, form, { ...proof, jti: random(24) })
    }
    if (result.error === "invalid_grant" || result.error === "unauthorized_client")
      return yield* Effect.fail(new Error(`Your ${name} sign-in expired. Sign in with Google again.`))
    const tokens = result.tokens
    if (!tokens)
      return yield* Effect.fail(new Error(`Google sign-in failed: ${result.error ?? `HTTP ${result.status}`}`))
    return Credential.OAuth.make({
      ...value,
      access: tokens.access_token,
      refresh: tokens.refresh_token ?? value.refresh,
      expires: (yield* Clock.currentTimeMillis) + tokens.expires_in * 1000,
      metadata: { ...metadata, dpopNonce: result.nonce ?? proof.nonce },
    })
  })

// Disconnect Google Account: Google's /revoke takes the refresh token without a DPoP proof. OpenCode deletes the local
// credential even when this fails.
const revoke = (http: HttpClient.HttpClient, value: Credential.OAuth) =>
  http.execute(HttpClientRequest.post(revokeURL).pipe(HttpClientRequest.bodyUrlParams({ token: value.refresh }))).pipe(
    Effect.flatMap((response) =>
      response.status === 200 ? Effect.void : Effect.fail(new Error(`Google revoke failed: HTTP ${response.status}`)),
    ),
    // Removal waits on this, so give up quickly.
    Effect.timeout("5 seconds"),
  )

const post = (
  http: HttpClient.HttpClient,
  form: Record<string, string>,
  proof: { key: OauthDPoP.Key; jti: string; nonce?: string; iat?: number },
) =>
  Effect.gen(function* () {
    const iat = proof.iat ?? Math.floor((yield* Clock.currentTimeMillis) / 1000)
    const dpop = yield* Effect.promise(() => OauthDPoP.proof({ ...proof, url: tokenURL, iat }))
    const response = yield* http
      .execute(
        HttpClientRequest.post(tokenURL).pipe(
          HttpClientRequest.setHeader("DPoP", dpop),
          HttpClientRequest.bodyUrlParams({ ...form, client_id: clientID, client_secret: clientSecret }),
        ),
      )
      .pipe(Effect.mapError(() => new Error("Couldn't reach Google. Check your connection and try again.")))
    const text = yield* response.text.pipe(Effect.orElseSucceed(() => ""))
    const error = Option.getOrUndefined(decodeError(text))?.error
    const serverTime = Date.parse(response.headers["date"] ?? "")
    return {
      status: response.status,
      tokens: response.status === 200 ? Option.getOrUndefined(decodeTokens(text)) : undefined,
      error: typeof error === "string" ? error : undefined,
      nonce: response.headers["dpop-nonce"],
      serverTime: Number.isNaN(serverTime) ? undefined : Math.floor(serverTime / 1000),
    }
  })

function callbackError(params: URLSearchParams) {
  if (params.get("error") === "access_denied") return "Google sign-in was cancelled."
  if (params.has("error")) return "Google sign-in didn't finish. Try again."
  return params.get("code")?.trim() ? undefined : "Missing authorization code"
}

// Copy from Google's partner guide: no upgrade link on daily limits, an upgrade link on plan errors.
// A model or feature the plan doesn't include: a 400 naming per-user quota, or a daily-limit 429 that asks to upgrade the
// tier with no retry time or a zero limit. Retrying never helps.
function unsupported(status: number, message: string, retryAfter: number) {
  const copy = `This model or feature isn't available on the ${name}. Switch to another Gemini model or use a Gemini API key.`
  if (status === 400)
    return /not supported for per-user quota|(?:isn't|aren't) supported for this request/i.test(message)
      ? copy
      : undefined
  if (status !== 429 || !/per day|today's .*limit|daily limit/i.test(message)) return
  if ((/please upgrade your tier/i.test(message) && retryAfter <= 0) || /limit: 0\b/i.test(message)) return copy
}

function describe(status: number, message: string, body: string, retryAfter: number) {
  if (status === 400)
    return /location is not supported|not available in your current location/i.test(message)
      ? "Gemini API access isn't available in your region. See https://ai.google.dev/gemini-api/docs/available-regions."
      : undefined
  if (status === 429) {
    // A neutral message, so wording such as "quota exceeded" can't make OpenCode treat it as a quota error.
    if (!/today's .*limit|per day|daily limit/i.test(message))
      return "Google is limiting requests right now. Retrying shortly."
    const reset = retryAfter > 0 ? ` It resets in ${duration(retryAfter)}.` : ""
    return `You've reached today's ${name} usage limit for this model.${reset} Switch to another Gemini model or use a Gemini API key.`
  }
  // Scope, disabled-API and client errors are configuration problems, not plan eligibility.
  // The reason can sit in error.details, so check the whole body.
  if (/scope|SERVICE_DISABLED|serviceusage|oauth client is not authorized/i.test(body)) return
  const link = /https:\/\/one\.google\.com\/\S+/.exec(message)?.[0].replace(/[.,)]+$/, "") ?? plansURL
  return `Your Google account doesn't have an eligible ${name}. Upgrade to ${plan} at ${link} or use a Gemini API key.`
}

// Retry-After is seconds or an HTTP date.
function retryAfter(value: string | null) {
  if (!value) return 0
  const seconds = Number(value)
  if (Number.isFinite(seconds)) return seconds
  const date = Date.parse(value)
  return Number.isNaN(date) ? 0 : Math.max(0, (date - Date.now()) / 1000)
}

// Google can put the reset time in the message instead ("Please retry in 5h18m24s").
function retryIn(message: string) {
  const match = /retry in ((?:\d+(?:\.\d+)?[hms])+)/i.exec(message)?.[1]
  if (!match) return 0
  const unit = { h: 3600, m: 60, s: 1 }
  return [...match.matchAll(/(\d+(?:\.\d+)?)([hms])/gi)].reduce(
    (sum, part) => sum + Number(part[1]) * unit[part[2]!.toLowerCase() as keyof typeof unit],
    0,
  )
}

function duration(seconds: number) {
  const total = Math.max(1, Math.round(seconds / 60))
  return total >= 60 ? `${Math.floor(total / 60)}h ${total % 60}m` : `${total}m`
}

function random(bytes = 32) {
  return Buffer.from(crypto.getRandomValues(new Uint8Array(bytes))).toString("base64url")
}

async function sha256(text: string) {
  return Buffer.from(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(text))).toString("base64url")
}
