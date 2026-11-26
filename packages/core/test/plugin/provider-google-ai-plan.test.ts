import { Credential } from "@opencode/core/credential"
import { Flag } from "@opencode/core/flag"
import { Integration } from "@opencode/core/integration"
import { Plugin } from "@opencode/core/plugin"
import { PluginHost } from "@opencode/core/plugin/host"
import { ProviderPlugins } from "@opencode/core/plugin/provider"
import { GoogleAIPlanPlugin } from "@opencode/core/plugin/provider/google-ai-plan"
import { expect } from "bun:test"
import { Effect, Schedule } from "effect"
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
  yield* GoogleAIPlanPlugin.effect(host).pipe(
    Effect.provideService(HttpClient.HttpClient, http),
    Effect.provide(Flag.testLayer([], { overrides: "google_ai_plan" })),
  )
  const status = (attemptID: Integration.AttemptID) =>
    integrations.oauth
      .status({ integrationID, attemptID })
      .pipe(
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

it.effect("stays off unless its flag is on", () =>
  Effect.gen(function* () {
    const plugin = yield* Plugin.Service
    const integrations = yield* Integration.Service
    yield* GoogleAIPlanPlugin.effect(yield* PluginHost.make(plugin, "test")).pipe(
      Effect.provide(Flag.testLayer([], { overrides: "-google_ai_plan" })),
    )
    expect(yield* integrations.get(integrationID)).toBeUndefined()
  }),
)
