import { Agent } from "@opencode/core/agent"
import { Credential } from "@opencode/core/credential"
import { Integration } from "@opencode/core/integration"
import { Plugin } from "@opencode/core/plugin"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { PluginHost } from "@opencode/core/plugin/host"
import { Model } from "@opencode/core/model"
import { OauthDPoP } from "@opencode/core/oauth/dpop"
import { ProviderPlugins } from "@opencode/core/plugin/provider"
import { Provider } from "@opencode/core/provider"
import { Session } from "@opencode/core/session"
import { GoogleAIPlanPlugin } from "@opencode/core/plugin/provider/google-ai-plan"
import { expect } from "bun:test"
import { Cause, Effect, Schedule } from "effect"
import { HttpClient, HttpClientRequest, HttpClientResponse } from "effect/http"
import { testEffect } from "../lib/effect"
import { PluginTestLayer } from "./fixture"

const it = testEffect(PluginTestLayer)
const integrationID = Integration.ID.make("google-ai-plan")
const methodID = Integration.MethodID.make("google")
const clientID = "680186431664-n77kagmc2shlutibutg718vdv027dpl1.apps.googleusercontent.com"
const quotaScope = "https://www.googleapis.com/auth/generative-language.peruserquota"

const fixture = Effect.gen(function* () {
  const requests: Request[] = []
  const replies: Response[] = []
  const http = HttpClient.make((request) =>
    Effect.gen(function* () {
      requests.push(yield* HttpClientRequest.toWeb(request).pipe(Effect.orDie))
      const response = replies.shift()
      if (!response) throw new Error(`Unexpected request: ${request.url}`)
      return HttpClientResponse.fromWeb(request, response)
    }),
  )
  const integrations = yield* Integration.Service
  const credentials = yield* Credential.Service
  const plugin = yield* Plugin.Service
  const host = yield* PluginHost.make(plugin, "test")
  yield* GoogleAIPlanPlugin.effect(host).pipe(Effect.provideService(HttpClient.HttpClient, http))
  const status = (attemptID: Integration.AttemptID) =>
    integrations.oauth.status({ integrationID, attemptID }).pipe(
      Effect.repeat({
        until: (value) => value.status !== "pending",
        schedule: Schedule.spaced("1 millis"),
        times: 200,
      }),
    )
  return { requests, replies, integrations, credentials, status }
})

const idToken = (claims: Record<string, unknown>) =>
  `header.${Buffer.from(JSON.stringify(claims)).toString("base64url")}.signature`

// Checks a DPoP proof's signature against the public key in its own header and returns its claims.
const verify = async (proof: string | null) => {
  const [header, payload, signature] = (proof ?? "").split(".")
  const decoded = JSON.parse(Buffer.from(header ?? "", "base64url").toString())
  expect(decoded).toMatchObject({ typ: "dpop+jwt", alg: "ES256" })
  expect(Object.keys(decoded.jwk).toSorted()).toEqual(["crv", "kty", "x", "y"])
  const key = await crypto.subtle.importKey("jwk", decoded.jwk, { name: "ECDSA", namedCurve: "P-256" }, false, [
    "verify",
  ])
  const valid = await crypto.subtle.verify(
    { name: "ECDSA", hash: "SHA-256" },
    key,
    Buffer.from(signature ?? "", "base64url"),
    new TextEncoder().encode(`${header}.${payload}`),
  )
  expect(valid).toBe(true)
  return { jwk: decoded.jwk, claims: JSON.parse(Buffer.from(payload ?? "", "base64url").toString()) }
}

it.effect("registers Sign in with Google (AI Ultra)", () =>
  Effect.gen(function* () {
    const test = yield* fixture
    expect(ProviderPlugins).toContain(GoogleAIPlanPlugin)
    const integration = yield* test.integrations.get(integrationID)
    expect(integration?.name).toBe("Google AI Ultra plan")
    expect(integration?.methods).toContainEqual({
      id: methodID,
      type: "oauth",
      label: "Sign in with Google (AI Ultra)",
    })
  }),
)

it.live("shows Google's Unpaid Services Terms while signing in", () =>
  Effect.gen(function* () {
    const test = yield* fixture
    const attempt = yield* test.integrations.oauth.connect({ integrationID, methodID, label: "Google" })
    expect(attempt.instructions).toBe("Complete Google sign-in in your browser.")
    expect(attempt.notice).toContain("Google's Unpaid Services Terms")
    expect(attempt.notice).toContain("human review")
    expect(attempt.notice).toContain("https://ai.google.dev/gemini-api/terms#unpaid-services")
    yield* test.integrations.oauth.cancel({ integrationID, attemptID: attempt.attemptID })
  }),
)

it.live("signs in with a DPoP-bound code exchange and an immediate refresh that retries once with Google's nonce", () =>
  Effect.gen(function* () {
    const test = yield* fixture
    const attempt = yield* test.integrations.oauth.connect({ integrationID, methodID, label: "Google" })
    const url = new URL(attempt.url)
    expect(url.origin + url.pathname).toBe("https://accounts.google.com/o/oauth2/v2/auth")
    expect(url.searchParams.get("scope")).toBe(`openid email profile ${quotaScope}`)
    expect(url.searchParams.get("code_challenge_method")).toBe("S256")
    expect(url.searchParams.has("prompt")).toBe(false)
    const callback = new URL(url.searchParams.get("redirect_uri") ?? "")
    expect(callback.hostname).toBe("127.0.0.1")
    callback.searchParams.set("state", url.searchParams.get("state") ?? "")
    callback.searchParams.set("code", "auth-code")

    test.replies.push(
      Response.json({
        access_token: "first-access",
        refresh_token: "refresh-token",
        expires_in: 3599,
        scope: `openid ${quotaScope}`,
        id_token: idToken({
          iss: "https://accounts.google.com",
          aud: clientID,
          exp: Math.floor(Date.now() / 1000) + 3600,
          sub: "1234",
          email: "dev@example.com",
          nonce: url.searchParams.get("nonce"),
        }),
      }),
      Response.json({ error: "use_dpop_nonce" }, { status: 400, headers: { "DPoP-Nonce": "nonce-1" } }),
      Response.json(
        { access_token: "refreshed-access", expires_in: 3599, scope: quotaScope },
        { headers: { "DPoP-Nonce": "nonce-2" } },
      ),
    )
    expect((yield* Effect.promise(() => fetch(callback, { headers: { Connection: "close" } }))).status).toBe(200)
    expect((yield* test.status(attempt.attemptID)).status).toBe("complete")

    const [exchange, firstRefresh, retry] = test.requests
    const form = new URLSearchParams(yield* Effect.promise(() => exchange!.text()))
    expect(Object.fromEntries(form)).toMatchObject({
      grant_type: "authorization_code",
      code: "auth-code",
      client_id: clientID,
    })
    const exchanged = yield* Effect.promise(() => verify(exchange!.headers.get("dpop")))
    expect(exchanged.claims).toMatchObject({ htm: "POST", htu: "https://oauth2.googleapis.com/token" })
    expect(exchanged.claims.jti).toBe(
      Buffer.from(
        yield* Effect.promise(() => crypto.subtle.digest("SHA-256", new TextEncoder().encode("auth-code"))),
      ).toString("base64url"),
    )
    expect(exchanged.claims.nonce).toBeUndefined()
    const refreshed = yield* Effect.promise(() => verify(firstRefresh!.headers.get("dpop")))
    const retried = yield* Effect.promise(() => verify(retry!.headers.get("dpop")))
    // One device key signs every proof.
    expect(refreshed.jwk).toEqual(exchanged.jwk)
    expect(retried.jwk).toEqual(exchanged.jwk)
    expect(retried.claims.nonce).toBe("nonce-1")
    expect(retried.claims.jti).not.toBe(refreshed.claims.jti)

    const saved = (yield* test.credentials.list(integrationID))[0]?.value
    if (saved?.type !== "oauth") throw new Error("Expected OAuth credential")
    expect(saved.access).toBe("refreshed-access")
    expect(saved.refresh).toBe("refresh-token")
    expect(saved.metadata).toMatchObject({ email: "dev@example.com", sub: "1234", dpopNonce: "nonce-2" })
  }),
)

it.effect("revokes the refresh token at Google on removal, and removes it locally when that fails", () =>
  Effect.gen(function* () {
    const test = yield* fixture
    const create = (refresh: string) =>
      test.credentials.create({
        integrationID,
        value: Credential.OAuth.make({ type: "oauth", methodID, access: "access", refresh, expires: 1 }),
      })
    const revoked = yield* create("refresh-1")
    const failed = yield* create("refresh-2")
    test.replies.push(new Response(null, { status: 200 }), new Response(null, { status: 503 }))

    yield* test.integrations.connection.remove(revoked.id)
    yield* test.integrations.connection.remove(failed.id)

    const forms = yield* Effect.forEach(test.requests, (request) =>
      Effect.promise(async () => ({
        url: request.url,
        dpop: request.headers.get("dpop"),
        form: Object.fromEntries(new URLSearchParams(await request.text())),
      })),
    )
    expect(forms).toEqual([
      { url: "https://oauth2.googleapis.com/revoke", dpop: null, form: { token: "refresh-1" } },
      { url: "https://oauth2.googleapis.com/revoke", dpop: null, form: { token: "refresh-2" } },
    ])
    expect(yield* test.credentials.list(integrationID)).toHaveLength(0)
  }),
)

it.live("rejects a sign-in that didn't grant the plan scope", () =>
  Effect.gen(function* () {
    const test = yield* fixture
    const attempt = yield* test.integrations.oauth.connect({ integrationID, methodID, label: "Google" })
    const url = new URL(attempt.url)
    const callback = new URL(url.searchParams.get("redirect_uri") ?? "")
    callback.searchParams.set("state", url.searchParams.get("state") ?? "")
    callback.searchParams.set("code", "auth-code")
    test.replies.push(
      Response.json({
        access_token: "a",
        refresh_token: "r",
        expires_in: 3599,
        scope: "openid",
        id_token: idToken({}),
      }),
    )
    expect((yield* Effect.promise(() => fetch(callback, { headers: { Connection: "close" } }))).status).toBe(400)
    expect(yield* test.status(attempt.attemptID)).toMatchObject({ status: "failed" })
    expect(yield* test.credentials.list(integrationID)).toHaveLength(0)
  }),
)

const context = {
  sessionID: Session.ID.make("ses_google"),
  agent: Agent.ID.make("build"),
  model: Model.Ref.make({ providerID: Provider.ID.make("google-ai-plan"), id: Model.ID.make("gemini-4-hydrogen") }),
  kind: "primary" as const,
}

it.effect("sends model calls to the per-user quota endpoint with a bearer token", () =>
  Effect.gen(function* () {
    yield* fixture
    const hooks = yield* PluginHooks.Service
    const event = yield* hooks.trigger("session", "http.request", {
      ...context,
      request: new Request("https://generativelanguage.googleapis.com/v1beta/interactions", {
        method: "POST",
        headers: { "x-goog-api-key": "access-token", "content-type": "application/json" },
        body: "{}",
      }),
    })
    expect(event.request.url).toBe("https://generativelanguage.googleapis.com/v1beta/interactions:createPerUserQuota")
    expect(event.request.headers.get("authorization")).toBe("Bearer access-token")
    expect(event.request.headers.has("x-goog-api-key")).toBe(false)
    expect(event.request.headers.get("user-agent")).toMatch(/^opencode\/\S+$/)
    expect(yield* Effect.promise(() => event.request.text())).toBe("{}")
  }),
)

it.effect("rewrites plan errors and allowances into Google's copy, and keeps per-minute limits retryable", () =>
  Effect.gen(function* () {
    yield* fixture
    const hooks = yield* PluginHooks.Service
    const respond = (response: Response) =>
      hooks
        .trigger("session", "http.response", { ...context, request: new Request("https://example.com"), response })
        .pipe(
          Effect.flatMap((event) =>
            Effect.promise(async () => ({
              status: event.response.status,
              retryAfter: event.response.headers.get("retry-after"),
              body: await event.response.text(),
            })),
          ),
        )

    const plan = yield* respond(
      Response.json(
        {
          error: { message: "Using your Google AI plan requires an active subscription: https://one.google.com/ai" },
        },
        { status: 403 },
      ),
    )
    expect(plan.status).toBe(402)
    expect(plan.body).toContain("Upgrade to Google AI Ultra at https://ai.dev/ultra")

    // The monthly allowance is shared by every model: no retry, no model switch, no upgrade link.
    const monthly = yield* respond(
      Response.json(
        {
          error: {
            code: "too_many_requests",
            message:
              "You've reached your monthly Google AI Ultra allowance in third-party apps. Switch to a Gemini API key (https://aistudio.google.com/apikey) or wait for it to reset.",
          },
        },
        { status: 429, headers: { "Retry-After": "277200" } },
      ),
    )
    expect(monthly.status).toBe(402)
    expect(monthly.body).toContain("monthly Google AI Ultra allowance")
    expect(monthly.body).toContain("It resets in 3d 5h.")
    expect(monthly.body).toContain("Gemini API key")
    expect(monthly.body).toContain("Learn more: https://ai.dev/connect")
    expect(monthly.body).not.toContain("antigravity")
    expect(monthly.body).not.toContain("Switch to another Gemini model")
    expect(monthly.body).not.toContain("ai.dev/ultra")
    // A short default Retry-After isn't a reset time.
    const unknownReset = yield* respond(
      Response.json(
        { error: { message: "You've reached your monthly Google AI Ultra allowance in third-party apps." } },
        { status: 429, headers: { "Retry-After": "30" } },
      ),
    )
    expect(unknownReset.status).toBe(402)
    expect(unknownReset.body).not.toContain("It resets in")
    // A long Retry-After alone, or a non-minute quota, also means the allowance.
    const longWait = yield* respond(
      Response.json({ error: { message: "Resource exhausted." } }, { status: 429, headers: { "Retry-After": "3600" } }),
    )
    expect(longWait.status).toBe(402)
    expect(longWait.body).toContain("It resets in 1h 0m.")
    const quota = yield* respond(
      Response.json(
        {
          error: {
            message: "Resource exhausted.",
            details: [
              {
                "@type": "type.googleapis.com/google.rpc.QuotaFailure",
                violations: [{ quotaId: "TokensPer30DaysPerUser", quotaValue: "1000" }],
              },
              { "@type": "type.googleapis.com/google.rpc.RetryInfo", retryDelay: "19104s" },
            ],
          },
        },
        { status: 429 },
      ),
    )
    expect(quota.status).toBe(402)
    expect(quota.body).toContain("It resets in 5h 18m.")

    // "Quota exceeded" would otherwise read as a quota error, which OpenCode never retries.
    const burst = yield* respond(
      Response.json(
        { error: { message: "Quota exceeded for requests per minute." } },
        { status: 429, headers: { "Retry-After": "15" } },
      ),
    )
    expect(burst).toMatchObject({ status: 429, retryAfter: "15" })
    expect(burst.body).not.toContain("Quota exceeded")
    const unspecified = yield* respond(
      Response.json({ error: { message: "Quota exceeded for requests per minute." } }, { status: 429 }),
    )
    expect(unspecified).toMatchObject({ status: 429, retryAfter: "15" })

    // A sanitized allowance message names a tier upgrade too, but with a retry time.
    const sanitized = yield* respond(
      Response.json(
        {
          error: {
            message:
              "Rate limit exceeded for model gemini-4-hydrogen (tokens per month). Please retry in 5h18m24s or upgrade your tier at https://ai.dev/rate-limit.",
          },
        },
        { status: 429 },
      ),
    )
    expect(sanitized.status).toBe(402)
    expect(sanitized.body).toContain("monthly Google AI Ultra allowance")
    expect(sanitized.body).toContain("It resets in 5h 18m.")

    // A model or feature the plan doesn't include is never retried and never reads as a missing plan.
    const unsupportedModel = yield* respond(
      Response.json(
        {
          error: {
            message:
              "Rate limit exceeded for model gemini-2.5-pro (limit: 0 tokens per day). Please upgrade your tier.",
          },
        },
        { status: 429 },
      ),
    )
    const unsupportedFeature = yield* respond(
      Response.json(
        { error: { message: "google_search is not supported for per-user quota requests." } },
        { status: 400 },
      ),
    )
    const zeroQuota = yield* respond(
      Response.json(
        {
          error: {
            message: "Resource exhausted.",
            details: [
              {
                "@type": "type.googleapis.com/google.rpc.QuotaFailure",
                violations: [{ quotaId: "GenerateRequestsPerMinutePerUser", quotaValue: "0" }],
              },
            ],
          },
        },
        { status: 429 },
      ),
    )
    const upgradeOnly = yield* respond(
      Response.json(
        { error: { message: "This feature needs more quota. Please upgrade your tier." } },
        { status: 429 },
      ),
    )
    for (const unsupported of [unsupportedModel, unsupportedFeature, zeroQuota, upgradeOnly]) {
      expect(unsupported.status).toBe(402)
      expect(unsupported.body).toContain("isn't available on the Google AI Ultra plan")
      expect(unsupported.body).not.toContain("ai.dev/ultra")
    }
    const region = yield* respond(
      Response.json({ error: { message: "User location is not supported for the API use." } }, { status: 400 }),
    )
    expect(region.status).toBe(402)
    expect(region.body).toContain("isn't available in your region")

    const otherBadRequest = yield* respond(
      Response.json({ error: { message: "Invalid JSON payload." } }, { status: 400 }),
    )
    expect(otherBadRequest).toMatchObject({ status: 400 })
    expect(otherBadRequest.body).toContain("Invalid JSON payload.")

    const disabled = yield* respond(
      Response.json(
        { error: { message: "Permission denied.", details: [{ reason: "SERVICE_DISABLED" }] } },
        { status: 403 },
      ),
    )
    expect(disabled).toMatchObject({ status: 403 })
  }),
)

it.effect("retries transient errors twice, 2s then 4s", () =>
  Effect.gen(function* () {
    yield* fixture
    const hooks = yield* PluginHooks.Service
    const decision = (attempt: number) =>
      hooks
        .trigger("session", "retry", {
          ...context,
          error: { type: "provider.unavailable", message: "Unavailable", status: 503 },
          attempt,
          decision: { retry: true, delay: 1000 },
        })
        .pipe(Effect.map((event) => event.decision))
    expect(yield* decision(2)).toEqual({ retry: true, delay: 2000 })
    expect(yield* decision(3)).toEqual({ retry: true, delay: 4000 })
    expect(yield* decision(4)).toEqual({ retry: false })
  }),
)

// A signed-in credential that is due for a refresh.
const signedIn = (test: Effect.Success<typeof fixture>) =>
  Effect.gen(function* () {
    yield* test.credentials.create({
      integrationID,
      value: Credential.OAuth.make({
        type: "oauth",
        methodID,
        access: "access",
        refresh: "refresh",
        expires: 1,
        metadata: { sub: "1234", dpopKey: yield* Effect.promise(OauthDPoP.key), dpopNonce: "nonce-0" },
      }),
    })
    const connection = yield* test.integrations.connection.active(integrationID)
    if (!connection) throw new Error("Expected a connection")
    return test.integrations.connection.resolve(connection).pipe(Effect.exit)
  })

const proofs = (test: Effect.Success<typeof fixture>) =>
  Effect.forEach(test.requests, (request) =>
    Effect.promise(() => verify(request.headers.get("dpop"))).pipe(Effect.map((proof) => proof.claims)),
  )

const googleDate = "Tue, 01 Dec 2026 12:00:00 GMT"
const googleTime = Date.parse(googleDate) / 1000
const clockRejected = () =>
  Response.json({ error: "invalid_dpop_proof" }, { status: 400, headers: { Date: googleDate } })
const needsAuth = { status: "needs_auth", message: "The sign-in expired" }
const refreshed = () => Response.json({ access_token: "refreshed-access", expires_in: 3599, scope: quotaScope })

it.effect("retries a refresh rejected for clock skew once, with Google's time", () =>
  Effect.gen(function* () {
    const test = yield* fixture
    const resolve = yield* signedIn(test)
    test.replies.push(clockRejected(), refreshed())
    expect(yield* resolve).toMatchObject({ _tag: "Success", value: { access: "refreshed-access" } })
    const [first, retry] = yield* proofs(test)
    expect(first.iat).toBe(0)
    expect(retry).toMatchObject({ iat: googleTime, nonce: "nonce-0" })
    expect(retry.jti).not.toBe(first.jti)

    // A second rejection ends the refresh.
    test.requests.length = 0
    const again = yield* signedIn(test)
    test.replies.push(clockRejected(), clockRejected())
    expect((yield* again)._tag).toBe("Failure")
    expect(test.requests).toHaveLength(2)
  }),
)

it.effect("asks to sign in again from /connect when Google ends the sign-in", () =>
  Effect.gen(function* () {
    const test = yield* fixture
    const resolve = yield* signedIn(test)
    test.replies.push(Response.json({ error: "invalid_grant" }, { status: 400 }))
    const exit = yield* resolve
    expect(exit._tag).toBe("Failure")
    if (exit._tag === "Failure")
      expect(Cause.pretty(exit.cause)).toContain("Run /connect to sign in with Google again.")

    expect((yield* test.integrations.get(integrationID))?.connections).toMatchObject([{ status: needsAuth }])
    // The refused token is not sent again, and the error still says what to do.
    const again = yield* resolve
    expect(again._tag === "Failure" && Cause.pretty(again.cause)).toContain("Run /connect to sign in again.")
    expect(test.requests).toHaveLength(1)
  }),
)

it.effect("keeps the account signed in when a refresh fails for another reason", () =>
  Effect.gen(function* () {
    const test = yield* fixture
    const resolve = yield* signedIn(test)
    test.replies.push(new Response(null, { status: 503 }), refreshed())
    expect((yield* resolve)._tag).toBe("Failure")
    expect((yield* test.integrations.get(integrationID))?.connections[0]?.status).toBeUndefined()
    expect(yield* resolve).toMatchObject({ _tag: "Success", value: { access: "refreshed-access" } })
  }),
)

it.effect("asks to sign in again when Google refuses the refresh after a 401", () =>
  Effect.gen(function* () {
    const test = yield* fixture
    yield* signedIn(test)
    const hooks = yield* PluginHooks.Service
    test.replies.push(Response.json({ error: "invalid_grant" }, { status: 400 }))
    const event = yield* hooks.trigger("session", "retry", {
      ...context,
      error: { type: "provider.auth", message: "Unauthenticated", status: 401 },
      attempt: 2,
      decision: { retry: false },
    })
    expect(event.decision).toEqual({ retry: false })
    expect((yield* test.integrations.get(integrationID))?.connections).toMatchObject([{ status: needsAuth }])
  }),
)

it.effect("retries a refresh for a new nonce and for clock skew in one refresh", () =>
  Effect.gen(function* () {
    const test = yield* fixture
    const resolve = yield* signedIn(test)
    test.replies.push(
      Response.json({ error: "use_dpop_nonce" }, { status: 400, headers: { "DPoP-Nonce": "nonce-1" } }),
      clockRejected(),
      refreshed(),
    )
    expect(yield* resolve).toMatchObject({ _tag: "Success", value: { access: "refreshed-access" } })
    const [, , last] = yield* proofs(test)
    expect(last).toMatchObject({ iat: googleTime, nonce: "nonce-1" })
    const saved = (yield* test.credentials.list(integrationID))[0]?.value
    expect(saved?.type === "oauth" && saved.metadata).toMatchObject({ dpopNonce: "nonce-1" })
  }),
)

it.effect("refreshes the token and replays the request once after a 401", () =>
  Effect.gen(function* () {
    const test = yield* fixture
    yield* signedIn(test)
    const hooks = yield* PluginHooks.Service
    const decision = (attempt: number) =>
      hooks
        .trigger("session", "retry", {
          ...context,
          error: { type: "provider.auth", message: "Unauthenticated", status: 401 },
          attempt,
          decision: { retry: false },
        })
        .pipe(Effect.map((event) => event.decision))
    test.replies.push(refreshed())
    expect(yield* decision(2)).toEqual({ retry: true, delay: 0 })
    expect(test.requests).toHaveLength(1)
    const saved = (yield* test.credentials.list(integrationID))[0]?.value
    expect(saved?.type === "oauth" && saved.access).toBe("refreshed-access")
    expect(yield* decision(3)).toEqual({ retry: false })
    expect(test.requests).toHaveLength(1)
  }),
)

it.live("ignores a stray callback and ends a pasted cancellation with a neutral message", () =>
  Effect.gen(function* () {
    const test = yield* fixture
    const attempt = yield* test.integrations.oauth.connect({ integrationID, methodID, label: "Google" })
    const url = new URL(attempt.url)
    const stray = new URL(url.searchParams.get("redirect_uri") ?? "")
    stray.searchParams.set("state", "stale-tab")
    stray.searchParams.set("code", "x")
    expect((yield* Effect.promise(() => fetch(stray, { headers: { Connection: "close" } }))).status).toBe(400)
    expect((yield* test.integrations.oauth.status({ integrationID, attemptID: attempt.attemptID })).status).toBe(
      "pending",
    )

    const cancelled = new URL(stray)
    cancelled.searchParams.set("state", url.searchParams.get("state") ?? "")
    cancelled.searchParams.delete("code")
    cancelled.searchParams.set("error", "access_denied")
    yield* test.integrations.oauth
      .complete({ integrationID, attemptID: attempt.attemptID, code: cancelled.href })
      .pipe(Effect.ignore)
    expect(JSON.stringify(yield* test.status(attempt.attemptID))).toContain("Google sign-in was cancelled.")
  }),
)

for (const denied of [
  { error: "access_denied", message: "Google sign-in was cancelled.", page: "Authorization cancelled" },
  { error: "server_error", message: "Google sign-in didn't finish. Try again.", page: "Authorization failed" },
]) {
  it.live(`answers a ${denied.error} callback with the ${denied.page} page`, () =>
    Effect.gen(function* () {
      const test = yield* fixture
      const attempt = yield* test.integrations.oauth.connect({ integrationID, methodID, label: "Google" })
      const url = new URL(attempt.url)
      const callback = new URL(url.searchParams.get("redirect_uri") ?? "")
      callback.searchParams.set("state", url.searchParams.get("state") ?? "")
      callback.searchParams.set("error", denied.error)
      const response = yield* Effect.promise(() => fetch(callback, { headers: { Connection: "close" } }))
      expect(response.status).toBe(400)
      const html = yield* Effect.promise(() => response.text())
      expect(html).toContain(denied.page)
      expect(html).not.toContain(
        denied.page === "Authorization cancelled" ? "Authorization failed" : "Authorization cancelled",
      )
      expect(yield* test.status(attempt.attemptID)).toMatchObject({ status: "failed", message: denied.message })
      expect(test.requests).toHaveLength(0)
    }),
  )
}

it.live("asks for consent again after Google returns no refresh token", () =>
  Effect.gen(function* () {
    const test = yield* fixture
    const first = yield* test.integrations.oauth.connect({ integrationID, methodID, label: "Google" })
    const url = new URL(first.url)
    expect(url.searchParams.has("prompt")).toBe(false)
    const callback = new URL(url.searchParams.get("redirect_uri") ?? "")
    callback.searchParams.set("state", url.searchParams.get("state") ?? "")
    callback.searchParams.set("code", "auth-code")
    test.replies.push(Response.json({ access_token: "a", expires_in: 3599, scope: quotaScope, id_token: idToken({}) }))
    expect((yield* Effect.promise(() => fetch(callback, { headers: { Connection: "close" } }))).status).toBe(400)
    expect((yield* test.status(first.attemptID)).status).toBe("failed")

    const second = yield* test.integrations.oauth.connect({ integrationID, methodID, label: "Google" })
    expect(new URL(second.url).searchParams.get("prompt")).toBe("consent")
  }),
)

it.effect("lists the plan models with Helium first, whatever the catalog's order", () =>
  Effect.gen(function* () {
    const providers = yield* Provider.Service
    yield* providers.transform((editor) => {
      for (const id of ["gemini-4-neon", "gemini-helium", "gemini-2.5-pro", "gemini-4-hydrogen", "gemini-4-carbon"])
        editor.models.update(Provider.ID.make("google"), Model.ID.make(id), () => {})
      // OpenCode titles sessions with the provider's Flash-Lite model, picked by family (Model.small).
      editor.models.update(Provider.ID.make("google"), Model.ID.make("gemini-3.5-flash-lite"), (model) => {
        model.family = Model.Family.make("gemini-flash-lite")
      })
    })
    const plugin = yield* Plugin.Service
    yield* GoogleAIPlanPlugin.effect(yield* PluginHost.make(plugin, "test"))
    const plan = (yield* providers.snapshot()).records.get(Provider.ID.make("google-ai-plan"))
    expect(Array.from(plan?.models.keys() ?? [], String)).toEqual([
      "gemini-helium",
      "gemini-4-hydrogen",
      "gemini-4-neon",
      "gemini-4-carbon",
      "gemini-3.5-flash-lite",
    ])
    expect(plan?.models.get(Model.ID.make("gemini-3.5-flash-lite"))?.family).toBe(
      Model.Family.make("gemini-flash-lite"),
    )
  }),
)

const planModels = Effect.gen(function* () {
  const providers = yield* Provider.Service
  yield* providers.transform((editor) => {
    for (const id of ["gemini-4-neon", "gemini-4-hydrogen", "gemini-helium"])
      editor.models.update(Provider.ID.make("google"), Model.ID.make(id), (model) => {
        // Neon is newer, so release order alone would make it the default.
        model.time.released = id === "gemini-4-neon" ? 2 : 1
      })
  })
  const test = yield* fixture
  yield* test.credentials.create({
    integrationID,
    value: Credential.OAuth.make({ type: "oauth", methodID, access: "access", refresh: "refresh", expires: 1 }),
  })
  return yield* Model.Service
})

it.effect("defaults new sessions to Helium with thinking summaries", () =>
  Effect.gen(function* () {
    const models = yield* planModels
    const model = yield* models.default()
    expect(model).toMatchObject({ providerID: "google-ai-plan", id: "gemini-helium" })
    expect(model?.settings?.thinkingSummaries).toBe("auto")
    const neon = yield* models.get(Provider.ID.make("google-ai-plan"), Model.ID.make("gemini-4-neon"))
    expect(neon?.settings?.thinkingSummaries).toBe("auto")
  }),
)

it.effect("keeps a configured default model", () =>
  Effect.gen(function* () {
    const models = yield* planModels
    // Registered after provider plugins, like the config plugin's default.
    yield* models.transform((editor) =>
      editor.default.set(Provider.ID.make("google-ai-plan"), Model.ID.make("gemini-4-neon")),
    )
    expect(yield* models.default()).toMatchObject({ providerID: "google-ai-plan", id: "gemini-4-neon" })
  }),
)
