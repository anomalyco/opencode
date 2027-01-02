import { Money } from "@opencode/schema/money"
import { Agent } from "@opencode/schema/agent"
import { Session } from "@opencode/core/session"
import { ai, AIError, HttpContext, Message } from "@opencode/ai/effect"
import { compileRequest } from "../../../ai/test/lib/testing"
import { describe, expect } from "bun:test"
// import { DateTime, Deferred, Effect, Schedule } from "effect"
import { Deferred, Effect } from "effect"
import { HttpClient, HttpClientResponse } from "effect/http"
import { TestClock } from "effect/testing"
import { exportJWK, generateKeyPair, SignJWT } from "jose"
import { App } from "@opencode/core/app"
import { Credential } from "@opencode/core/credential"
import { Integration } from "@opencode/core/integration"
import { KV } from "@opencode/core/kv"
import { Location } from "@opencode/core/location"
import { Model } from "@opencode/core/model"
import { ModelsDev } from "@opencode/core/models-dev"
import { ModelResolver } from "@opencode/core/model-resolver"
import { Plugin } from "@opencode/core/plugin"
import { PluginHost } from "@opencode/core/plugin/host"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { ChatGPTPlugin, refresh, revoke, TokenURL, verifyIDToken } from "@opencode/core/plugin/provider/chatgpt"
import { OpenAIPlugin } from "@opencode/core/plugin/provider/openai"
import { Provider } from "@opencode/core/provider"
import { SessionRunnerRetry } from "@opencode/core/session/runner/retry"
import { toSessionError } from "@opencode/core/session/to-session-error"
import { drain } from "../lib/clock"
import { testEffect } from "../lib/effect"
import { PluginTestLayer } from "./fixture"

const it = testEffect(PluginTestLayer)

// The account's live model list is unavailable, so the models.dev list decides.
const unavailableModels = HttpClient.make((request) =>
  Effect.succeed(HttpClientResponse.fromWeb(request, Response.json({}, { status: 404 }))),
)

const addPlugin = Effect.fn(function* (http = unavailableModels) {
  const plugin = yield* Plugin.Service
  const host = yield* PluginHost.make(plugin, ChatGPTPlugin.id)
  yield* ChatGPTPlugin.effect(host).pipe(Effect.provideService(HttpClient.HttpClient, http))
})

// A catalog whose OpenAI entry carries the given subscription model lists; `lists.current` can be swapped before a refresh.
const subscriptionCatalog = (lists: { current: ModelsDev.Snapshot["subscriptions"] }) =>
  ModelsDev.Service.of({
    get: () =>
      Effect.sync(() => [
        {
          info: {
            id: Provider.ID.openai,
            name: "OpenAI",
            activation: "auto",
            package: "@opencode/ai/providers/openai",
          },
          models: [],
          environment: [],
          subscriptions: lists.current,
        },
      ]),
    refresh: () => Effect.void,
  })

const addLegacyPlugin = Effect.fn(function* () {
  const plugin = yield* Plugin.Service
  const host = yield* PluginHost.make(plugin, OpenAIPlugin.id)
  yield* OpenAIPlugin.effect(host)
})

function required<T>(value: T | undefined): T {
  if (value === undefined) throw new Error("Expected value")
  return value
}

const authorize = Effect.fn(function* () {
  const integrations = yield* Integration.Service
  const integrationID = Integration.ID.make("openai")
  const attempt = yield* integrations.oauth.connect({
    integrationID,
    methodID: Integration.MethodID.make("chatgpt-token-sharing"),
  })
  yield* integrations.oauth.cancel({ integrationID, attemptID: attempt.attemptID })
  return new URL(attempt.url)
})

const request = Effect.fn(function* (
  providerID: Provider.ID,
  baseURL: string,
  sessionID = Session.ID.make("ses_test"),
) {
  const hooks = yield* PluginHooks.Service
  const event = yield* hooks.trigger("session", "model.request", {
    sessionID,
    agent: Agent.ID.make("build"),
    model: Model.Ref.make({ providerID, id: Model.ID.make("gpt-5.5") }),
    kind: "primary",
    baseURL,
    headers: {},
  })
  return {
    baseURL: event.baseURL,
    headers: event.headers,
    hasHttpHooks:
      (yield* hooks.has("session", "http.request", providerID)) ||
      (yield* hooks.has("session", "http.response", providerID)),
  }
})

describe("ChatGPTPlugin", () => {
  it.live("revokes the refresh token with the issued client ID", () =>
    Effect.gen(function* () {
      const forms = new Array<Record<string, string>>()
      const statuses = [200, 503]
      const server = yield* Effect.acquireRelease(
        Effect.sync(() =>
          Bun.serve({
            port: 0,
            fetch: async (request) => {
              expect(request.method).toBe("POST")
              expect(request.headers.get("content-type")).toBe("application/x-www-form-urlencoded")
              forms.push(Object.fromEntries(new URLSearchParams(await request.text())))
              return new Response(null, { status: statuses.shift() })
            },
          }),
        ),
        (server) => Effect.sync(() => server.stop()),
      )
      const url = `http://localhost:${server.port}/oauth/revoke`
      const value = Credential.OAuth.make({
        type: "oauth",
        methodID: Integration.MethodID.make("chatgpt-token-sharing"),
        access: "access",
        refresh: "refresh-token",
        expires: 1,
        metadata: { clientID: "oaiapp_issued" },
      })

      yield* revoke(value, App.make(), url)
      const form = { token: "refresh-token", token_type_hint: "refresh_token", client_id: "oaiapp_issued" }
      expect(forms).toEqual([form])

      expect(yield* Effect.flip(revoke(value, App.make(), url))).toBeInstanceOf(Error)
      expect(forms).toHaveLength(2)
    }),
  )

  it.live("asks to connect again only when OpenAI rejects the refresh token", () =>
    Effect.gen(function* () {
      const server = yield* Effect.acquireRelease(
        Effect.sync(() =>
          Bun.serve({
            port: 0,
            routes: {
              "/expired": Response.json({ error: "invalid_grant" }, { status: 400 }),
              "/invalid": Response.json({ error: "invalid_request" }, { status: 400 }),
              "/error": new Response("unavailable", { status: 500 }),
            },
            fetch: () => new Response(null, { status: 404 }),
          }),
        ),
        (server) => Effect.sync(() => server.stop()),
      )
      const baseURL = `http://localhost:${server.port}`
      const value = Credential.OAuth.make({
        type: "oauth",
        methodID: Integration.MethodID.make("chatgpt-token-sharing"),
        access: "access",
        refresh: "refresh-token",
        expires: 1,
        metadata: { clientID: "oaiapp_issued" },
      })

      expect(yield* Effect.flip(refresh(value, App.make(), `${baseURL}/expired`))).toHaveProperty(
        "message",
        "This ChatGPT sign-in has expired or was revoked. Connect again.",
      )
      expect(yield* Effect.flip(refresh(value, App.make(), `${baseURL}/invalid`))).toHaveProperty(
        "message",
        "Request failed: 400",
      )
      expect(yield* Effect.flip(refresh(value, App.make(), `${baseURL}/error`))).toHaveProperty(
        "message",
        "Request failed: 500",
      )
    }),
  )

  it.live("verifies a signed ID token against OpenAI's issuer, client ID, expiry, and sign-in nonce", () =>
    Effect.gen(function* () {
      const keys = yield* Effect.promise(() => generateKeyPair("RS256"))
      const publicKey = yield* Effect.promise(() => exportJWK(keys.publicKey))
      const server = yield* Effect.acquireRelease(
        Effect.sync(() =>
          Bun.serve({
            port: 0,
            fetch: () => Response.json({ keys: [{ ...publicKey, kid: "sign-in", alg: "RS256", use: "sig" }] }),
          }),
        ),
        (server) => Effect.sync(() => server.stop()),
      )
      const jwksURL = new URL(`http://localhost:${server.port}/jwks`)
      const sign = (nonce: string, audience: string, expires: number, key = keys.privateKey) =>
        new SignJWT({ nonce })
          .setProtectedHeader({ alg: "RS256", kid: "sign-in" })
          .setIssuer("https://auth.openai.com")
          .setAudience(audience)
          .setSubject("user_123")
          .setExpirationTime(expires)
          .sign(key)
      const expires = Math.floor(Date.now() / 1000) + 60
      const valid = yield* Effect.promise(() => sign("expected", "oaiapp_issued", expires))
      yield* verifyIDToken(valid, "oaiapp_issued", "expected", jwksURL)
      const missingSubject = yield* Effect.promise(() =>
        new SignJWT({ nonce: "expected" })
          .setProtectedHeader({ alg: "RS256", kid: "sign-in" })
          .setIssuer("https://auth.openai.com")
          .setAudience("oaiapp_issued")
          .setExpirationTime(expires)
          .sign(keys.privateKey),
      )
      expect(yield* Effect.flip(verifyIDToken(missingSubject, "oaiapp_issued", "expected", jwksURL))).toBeInstanceOf(
        Error,
      )
      const blankSubject = yield* Effect.promise(() =>
        new SignJWT({ nonce: "expected" })
          .setProtectedHeader({ alg: "RS256", kid: "sign-in" })
          .setIssuer("https://auth.openai.com")
          .setAudience("oaiapp_issued")
          .setSubject(" ")
          .setExpirationTime(expires)
          .sign(keys.privateKey),
      )
      expect(yield* Effect.flip(verifyIDToken(blankSubject, "oaiapp_issued", "expected", jwksURL))).toBeInstanceOf(
        Error,
      )
      expect(yield* Effect.flip(verifyIDToken(valid, "oaiapp_issued", "wrong", jwksURL))).toBeInstanceOf(Error)
      expect(yield* Effect.flip(verifyIDToken(valid, "wrong-client", "expected", jwksURL))).toBeInstanceOf(Error)
      const wrongIssuer = yield* Effect.promise(() =>
        new SignJWT({ nonce: "expected" })
          .setProtectedHeader({ alg: "RS256", kid: "sign-in" })
          .setIssuer("https://someone-else.example")
          .setAudience("oaiapp_issued")
          .setSubject("user_123")
          .setExpirationTime(expires)
          .sign(keys.privateKey),
      )
      expect(yield* Effect.flip(verifyIDToken(wrongIssuer, "oaiapp_issued", "expected", jwksURL))).toBeInstanceOf(Error)
      const noExpiry = yield* Effect.promise(() =>
        new SignJWT({ nonce: "expected" })
          .setProtectedHeader({ alg: "RS256", kid: "sign-in" })
          .setIssuer("https://auth.openai.com")
          .setAudience("oaiapp_issued")
          .setSubject("user_123")
          .sign(keys.privateKey),
      )
      expect(yield* Effect.flip(verifyIDToken(noExpiry, "oaiapp_issued", "expected", jwksURL))).toBeInstanceOf(Error)
      const expired = yield* Effect.promise(() => sign("expected", "oaiapp_issued", expires - 120))
      expect(yield* Effect.flip(verifyIDToken(expired, "oaiapp_issued", "expected", jwksURL))).toBeInstanceOf(Error)
      const other = yield* Effect.promise(() => generateKeyPair("RS256"))
      const forged = yield* Effect.promise(() => sign("expected", "oaiapp_issued", expires, other.privateKey))
      expect(yield* Effect.flip(verifyIDToken(forged, "oaiapp_issued", "expected", jwksURL))).toBeInstanceOf(Error)
    }),
  )

  it.effect("registers the ChatGPT OAuth method", () =>
    Effect.gen(function* () {
      yield* addPlugin()
      const integrations = yield* Integration.Service
      expect((yield* integrations.get(Integration.ID.make("openai")))?.methods).toEqual([
        {
          id: Integration.MethodID.make("chatgpt-token-sharing"),
          type: "oauth",
          label: "Sign in with ChatGPT",
        },
      ])
    }),
  )

  it.effect("lists the Codex browser and headless methods ahead of token sharing", () =>
    Effect.gen(function* () {
      yield* addLegacyPlugin()
      yield* addPlugin()
      const integrations = yield* Integration.Service
      expect(
        (yield* integrations.get(Integration.ID.make("openai")))?.methods.map(
          (method) => method.type === "oauth" && method.id,
        ),
      ).toEqual([
        Integration.MethodID.make("chatgpt-browser"),
        Integration.MethodID.make("chatgpt-headless"),
        Integration.MethodID.make("chatgpt-token-sharing"),
      ])
    }),
  )

  for (const [source, code] of [
    ["http", "subscription_sharing_usage_limit_exceeded"],
    ["stream", "subscription_sharing_usage_limit_exceeded"],
    ["http", "subscription_sharing_workplace_individual_usage_limit_exceeded"],
  ] as const) {
    it.effect(`stops retries for ${code} from ${source} failures`, () =>
      Effect.gen(function* () {
        const credentials = yield* Credential.Service
        yield* credentials.create({
          integrationID: Integration.ID.make("openai"),
          value: Credential.OAuth.make({
            type: "oauth",
            methodID: Integration.MethodID.make("chatgpt-token-sharing"),
            access: "chatgpt-token",
            refresh: "refresh",
            expires: Date.now() + 60 * 60_000,
            metadata: { clientID: "oaiapp_issued" },
          }),
        })
        yield* addPlugin()
        const hooks = yield* PluginHooks.Service
        const body =
          source === "http"
            ? JSON.stringify({ error: { code } })
            : JSON.stringify({
                type: "response.failed",
                response: { error: { code } },
              })
        const cause = new AIError({
          reason: new AIError.RateLimit({
            message: "Rate limit exceeded",
            body,
            ...(source === "http"
              ? { http: new HttpContext({ url: "https://api.openai.com/v1/responses", status: 429, headers: {} }) }
              : {}),
          }),
        })
        const decide = yield* SessionRunnerRetry.policy(Session.ID.make("ses_usage_limit"))
        const input = {
          cause,
          error: toSessionError(cause),
          agent: Agent.ID.make("build"),
          model: Model.Ref.make({ providerID: Provider.ID.openai, id: Model.ID.make("gpt-5.5") }),
          hook: (event: PluginHooks.Domains["session"]["retry"]) =>
            hooks.trigger("session", "retry", event).pipe(Effect.asVoid),
          retry: cause.isRetryable,
        }
        expect(input.error.response?.body).toBe(body)
        expect(input.retry).toBe(true)
        expect(yield* decide(input)).toEqual({ retry: false })

        const other = new AIError({ reason: new AIError.RateLimit({ message: "Rate limit exceeded", body: "{}" }) })
        expect(yield* decide({ ...input, cause: other, error: toSessionError(other) })).toMatchObject({ retry: true })
      }),
    )
  }

  it.effect("leaves API-key OpenAI retries alone", () =>
    Effect.gen(function* () {
      const credentials = yield* Credential.Service
      yield* credentials.create({
        integrationID: Integration.ID.make("openai"),
        value: Credential.Key.make({ type: "key", key: "sk-test" }),
      })
      yield* addPlugin()
      const hooks = yield* PluginHooks.Service
      const event = yield* hooks.trigger("session", "retry", {
        sessionID: Session.ID.make("ses_api_key_retry"),
        agent: Agent.ID.make("build"),
        model: Model.Ref.make({ providerID: Provider.ID.openai, id: Model.ID.make("gpt-5.5") }),
        error: {
          type: "provider.rate-limit",
          message: "Rate limit exceeded",
          status: 429,
          response: { body: '{"error":{"code":"subscription_sharing_usage_limit_exceeded"}}' },
        },
        attempt: 2,
        decision: { retry: true, delay: 1000 },
      })
      expect(event.decision).toEqual({ retry: true, delay: 1000 })
    }),
  )

  describe("after OpenAI rejects an access token before its stored expiry", () => {
    // A token endpoint that answers each refresh with the next reply and records the refresh tokens it was sent.
    const tokenServer = (replies: Response[]) =>
      Effect.acquireRelease(
        Effect.sync(() => {
          const refreshes: string[] = []
          const server = Bun.serve({
            port: 0,
            fetch: async (request) => {
              refreshes.push(new URLSearchParams(await request.text()).get("refresh_token") ?? "")
              return replies.shift() ?? new Response(null, { status: 500 })
            },
          })
          return { server, refreshes, url: `http://localhost:${server.port}/token` }
        }),
        ({ server }) => Effect.sync(() => server.stop()),
      )

    const signedIn = Effect.fn(function* (url: string) {
      const credentials = yield* Credential.Service
      const created = yield* credentials.create({
        integrationID: Integration.ID.make("openai"),
        value: Credential.OAuth.make({
          type: "oauth",
          methodID: Integration.MethodID.make("chatgpt-token-sharing"),
          access: "revoked-access",
          refresh: "refresh-token",
          expires: Date.now() + 60 * 60_000,
          metadata: { clientID: "oaiapp_issued" },
        }),
      })
      const plugin = yield* Plugin.Service
      const host = yield* PluginHost.make(plugin, ChatGPTPlugin.id)
      yield* ChatGPTPlugin.effect(host).pipe(
        Effect.provideService(HttpClient.HttpClient, unavailableModels),
        Effect.provideService(TokenURL, url),
      )
      const hooks = yield* PluginHooks.Service
      const decide = (attempt = 2) =>
        hooks
          .trigger("session", "retry", {
            sessionID: Session.ID.make("ses_revoked_token"),
            agent: Agent.ID.make("build"),
            model: Model.Ref.make({ providerID: Provider.ID.openai, id: Model.ID.make("gpt-5.5") }),
            error: { type: "provider.auth", message: "Provided authentication token is expired.", status: 401 },
            attempt,
            decision: { retry: false },
          })
          .pipe(Effect.map((event) => event.decision))
      const saved = credentials.get(created.id).pipe(Effect.map((credential) => credential?.value))
      return { decide, saved }
    })

    it.live("refreshes the sign-in once and replays the request", () =>
      Effect.gen(function* () {
        const tokens = yield* tokenServer([
          Response.json({ access_token: "new-access", refresh_token: "new-refresh", expires_in: 3600 }),
        ])
        const test = yield* signedIn(tokens.url)
        expect(yield* test.decide()).toEqual({ retry: true, delay: 0 })
        expect(tokens.refreshes).toEqual(["refresh-token"])
        expect(yield* test.saved).toMatchObject({ access: "new-access", refresh: "new-refresh" })

        // A 401 for the token the refresh just issued, or a later attempt of the same request, refreshes nothing.
        expect(yield* test.decide()).toEqual({ retry: false })
        expect(yield* test.decide(3)).toEqual({ retry: false })
        expect(tokens.refreshes).toEqual(["refresh-token"])
      }),
    )

    it.live("stops and asks to connect again when OpenAI refuses the refresh token", () =>
      Effect.gen(function* () {
        const tokens = yield* tokenServer([Response.json({ error: "invalid_grant" }, { status: 400 })])
        const test = yield* signedIn(tokens.url)
        expect(yield* test.decide()).toEqual({ retry: false })
        const saved = required(yield* test.saved)
        expect(Credential.isInvalidated(saved)).toBe(true)
        expect(saved).toMatchObject({ access: "", refresh: "" })
        // The refused client is remembered, so signing in again reconnects it instead of registering a new one.
        expect((yield* authorize()).searchParams.get("client_id")).toBe("oaiapp_issued")

        expect(yield* test.decide()).toEqual({ retry: false })
        expect(tokens.refreshes).toEqual(["refresh-token"])
      }),
    )

    it.live("keeps the usual decision when the token endpoint is unavailable", () =>
      Effect.gen(function* () {
        const tokens = yield* tokenServer([new Response("unavailable", { status: 503 })])
        const test = yield* signedIn(tokens.url)
        expect(yield* test.decide()).toEqual({ retry: false })
        expect(yield* test.saved).toMatchObject({ access: "revoked-access", refresh: "refresh-token" })
      }),
    )
  })

  it.effect("stops deterministic ChatGPT stream failures while retrying temporary unavailability", () =>
    Effect.gen(function* () {
      const credentials = yield* Credential.Service
      yield* credentials.create({
        integrationID: Integration.ID.make("openai"),
        value: Credential.OAuth.make({
          type: "oauth",
          methodID: Integration.MethodID.make("chatgpt-token-sharing"),
          access: "chatgpt-token",
          refresh: "refresh",
          expires: Date.now() + 60 * 60_000,
          metadata: { clientID: "oaiapp_issued" },
        }),
      })
      yield* addPlugin()
      const hooks = yield* PluginHooks.Service
      const decide = yield* SessionRunnerRetry.policy(Session.ID.make("ses_sharing_errors"))
      const cases = [
        ["subscription_sharing_user_not_eligible", false],
        ["subscription_sharing_unsupported_capability", false],
        ["subscription_sharing_route_not_supported", false],
        ["subscription_sharing_invalid_user", false],
        ["chatpass_v2_scope_not_authorized", false],
        ["chatpass_v2_invalid_authorization_context", false],
        ["subscription_sharing_usage_unavailable", true],
        ["subscription_sharing_user_unavailable", true],
      ] as const
      for (const [code, retry] of cases) {
        // The AI package classifies `*_unavailable` codes as provider failures and leaves the rest unknown.
        const cause = new AIError({
          reason: new AIError.Provider({
            problem: code.endsWith("_unavailable") ? "internal" : "unknown",
            message: "Request failed",
            body: JSON.stringify({ type: "response.failed", response: { error: { code } } }),
          }),
        })
        expect(cause.isRetryable).toBe(true)
        const decision = yield* decide({
          cause,
          error: toSessionError(cause),
          agent: Agent.ID.make("build"),
          model: Model.Ref.make({ providerID: Provider.ID.openai, id: Model.ID.make("gpt-5.5") }),
          hook: (event) => hooks.trigger("session", "retry", event).pipe(Effect.asVoid),
          retry: true,
        })
        expect(decision.retry).toBe(retry)
      }
    }),
  )

  it.effect("registers a new ChatGPT agent on first sign-in with a loopback callback", () =>
    Effect.gen(function* () {
      yield* addPlugin()
      const url = yield* authorize()
      const redirect = new URL(url.searchParams.get("redirect_uri") ?? "")
      expect(`${url.origin}${url.pathname}`).toBe("https://auth.openai.com/api/accounts/authorize")
      expect(Object.fromEntries(url.searchParams)).toMatchObject({
        client_id: "dynamic_agent_client",
        agent_name_hint: "OpenCode",
        response_type: "code",
        scope: "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct",
        resource: "https://api.openai.com/v1",
        code_challenge_method: "S256",
      })
      expect(url.searchParams.get("state")).toBeTruthy()
      expect(url.searchParams.get("nonce")).toBeTruthy()
      expect(url.searchParams.get("code_challenge")).toBeTruthy()
      const hostID = url.searchParams.get("ext_agent_host_id")
      expect(hostID).toMatch(/^urn:uuid:[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/)
      const kv = yield* KV.Service
      const storage = PluginHost.storage(kv, ChatGPTPlugin.id)
      expect(yield* storage.get("chatgpt-agent-host-id")).toBe(hostID)
      expect((yield* authorize()).searchParams.get("ext_agent_host_id")).toBe(hostID)
      expect(redirect.hostname).toBe("127.0.0.1")
      expect(redirect.pathname).toBe("/auth/callback")
      expect(Number(redirect.port)).toBeGreaterThan(0)
    }),
  )

  it.live("waits to show browser success until the sign-in callback succeeds", () =>
    Effect.gen(function* () {
      yield* addPlugin()
      const integrations = yield* Integration.Service
      const attempt = yield* integrations.oauth.connect({
        integrationID: Integration.ID.make("openai"),
        methodID: Integration.MethodID.make("chatgpt-token-sharing"),
      })
      const authorization = new URL(attempt.url)
      const callback = new URL(authorization.searchParams.get("redirect_uri") ?? "")
      callback.searchParams.set("code", "test-code")
      callback.searchParams.set("state", authorization.searchParams.get("state") ?? "")
      const response = yield* Effect.promise(() => fetch(callback))
      expect(response.status).toBe(400)
      expect(yield* Effect.promise(() => response.text())).toContain("did not return a client ID")
    }),
  )

  it.effect("registers a new client to add an account, and reuses an expired connection's client to reconnect it", () =>
    Effect.gen(function* () {
      const credentials = yield* Credential.Service
      const kv = yield* KV.Service
      const storage = PluginHost.storage(kv, ChatGPTPlugin.id)
      const hostID = "urn:uuid:00000000-0000-4000-8000-000000000000"
      yield* storage.set("chatgpt-agent-host-id", hostID)
      yield* credentials.create({
        integrationID: Integration.ID.make("openai"),
        value: Credential.OAuth.make({
          type: "oauth",
          methodID: Integration.MethodID.make("chatgpt-token-sharing"),
          access: "chatgpt-token",
          refresh: "refresh",
          expires: Date.now() + 60 * 60_000,
          metadata: { clientID: "oaiapp_issued", email: "a@example.com" },
        }),
      })
      yield* addPlugin()
      const adding = yield* authorize()
      expect(adding.searchParams.get("client_id")).toBe("dynamic_agent_client")
      expect(adding.searchParams.get("agent_name_hint")).toBe("OpenCode")
      expect(adding.searchParams.get("ext_agent_host_id")).toBe(hostID)
      expect(adding.searchParams.has("login_hint")).toBe(false)

      yield* storage.set("chatgpt-expired-clients", ["oaiapp_issued"])
      const url = yield* authorize()
      expect(url.searchParams.get("client_id")).toBe("oaiapp_issued")
      expect(url.searchParams.has("agent_name_hint")).toBe(false)
      expect(url.searchParams.has("id_token_hint")).toBe(false)
      expect(url.searchParams.get("login_hint")).toBe("a@example.com")
      expect(url.searchParams.get("ext_agent_host_id")).toBe(hostID)
      expect(new URL(url.searchParams.get("redirect_uri") ?? "").hostname).toBe("127.0.0.1")
    }),
  )

  it.live("rejects a reauthorization callback that returns a different client ID", () =>
    Effect.gen(function* () {
      const credentials = yield* Credential.Service
      const kv = yield* KV.Service
      yield* PluginHost.storage(kv, ChatGPTPlugin.id).set("chatgpt-expired-clients", ["oaiapp_issued"])
      yield* credentials.create({
        integrationID: Integration.ID.make("openai"),
        value: Credential.OAuth.make({
          type: "oauth",
          methodID: Integration.MethodID.make("chatgpt-token-sharing"),
          access: "chatgpt-token",
          refresh: "refresh",
          expires: Date.now() + 60 * 60_000,
          metadata: { clientID: "oaiapp_issued" },
        }),
      })
      yield* addPlugin()
      const integrations = yield* Integration.Service
      const attempt = yield* integrations.oauth.connect({
        integrationID: Integration.ID.make("openai"),
        methodID: Integration.MethodID.make("chatgpt-token-sharing"),
      })
      const authorization = new URL(attempt.url)
      expect(authorization.searchParams.get("client_id")).toBe("oaiapp_issued")
      const callback = new URL(authorization.searchParams.get("redirect_uri") ?? "")
      callback.searchParams.set("code", "test-code")
      callback.searchParams.set("state", authorization.searchParams.get("state") ?? "")
      callback.searchParams.set("client_id", "oaiapp_other")
      const response = yield* Effect.promise(() => fetch(callback))
      expect(response.status).toBe(400)
      expect(yield* Effect.promise(() => response.text())).toContain("different client")
      expect(yield* credentials.list(Integration.ID.make("openai"))).toHaveLength(1)
    }),
  )

  it.effect("moves only token-sharing credentials to the new method ID and caches their saved models", () =>
    Effect.gen(function* () {
      const credentials = yield* Credential.Service
      const kv = yield* KV.Service
      const legacy = yield* credentials.create({
        integrationID: Integration.ID.make("openai"),
        value: Credential.OAuth.make({
          type: "oauth",
          methodID: Integration.MethodID.make("chatgpt-browser"),
          access: "codex-token",
          refresh: "codex-refresh",
          expires: Date.now() + 60 * 60_000,
          metadata: { accountID: "acct_123" },
        }),
      })
      const snapshot = [
        {
          slug: "gpt-5.5",
          display_name: "GPT-5.5",
          visibility: "list",
          supported_in_api: true,
          context_window: 272_000,
          input_modalities: ["text"],
        },
      ]
      const sharing = yield* credentials.create({
        integrationID: Integration.ID.make("openai"),
        value: Credential.OAuth.make({
          type: "oauth",
          methodID: Integration.MethodID.make("chatgpt-browser"),
          access: "sharing-token",
          refresh: "sharing-refresh",
          expires: Date.now() + 60 * 60_000,
          metadata: { clientID: "oaiapp_issued", models: snapshot },
        }),
      })

      yield* addPlugin()
      expect((yield* credentials.get(legacy.id))?.value).toMatchObject({ methodID: "chatgpt-browser" })
      expect((yield* credentials.get(sharing.id))?.value).toMatchObject({
        methodID: "chatgpt-token-sharing",
        access: "sharing-token",
        metadata: { clientID: "oaiapp_issued" },
      })
      expect(yield* PluginHost.storage(kv, ChatGPTPlugin.id).get("models:oaiapp_issued")).toEqual(snapshot)
    }),
  )

  // it.effect("merges account models with catalog metadata and leaves input budgeting to compaction", () =>
  //   Effect.gen(function* () {
  //     const catalog = yield* Provider.Service
  //     const models = yield* Model.Service
  //     const credentials = yield* Credential.Service
  //     const kv = yield* KV.Service
  //     yield* catalog.transform((editor) => {
  //       editor.update(Provider.ID.openai, (provider) => {
  //         provider.package = "@opencode/ai/providers/openai"
  //       })
  //       editor.models.update(Provider.ID.openai, Model.ID.make("gpt-5.6-sol"), (model) => {
  //         model.limit = { context: 1_050_000, input: 922_000, output: 128_000 }
  //         model.capabilities = { tools: true, input: ["text", "image", "pdf"], output: ["text"] }
  //         model.variants = [
  //           { id: Model.VariantID.make("low"), settings: { reasoningEffort: "low" } },
  //           { id: Model.VariantID.make("high"), settings: { reasoningEffort: "high" } },
  //         ]
  //       })
  //       editor.models.update(Provider.ID.openai, Model.ID.make("gpt-5.5"), () => {})
  //     })
  //     yield* PluginHost.storage(kv, ChatGPTPlugin.id).set("models:oaiapp_issued", [
  //       {
  //         slug: "gpt-5.6-sol",
  //         display_name: "GPT-5.6-Sol",
  //         visibility: "list",
  //         supported_in_api: true,
  //         context_window: 272_000,
  //         input_modalities: ["text", "image"],
  //         supported_reasoning_levels: [{ effort: "low" }, { effort: "ultra" }],
  //       },
  //       {
  //         slug: "gpt-6-future",
  //         display_name: "GPT-6-Future",
  //         visibility: "list",
  //         supported_in_api: true,
  //         context_window: 272_000,
  //         input_modalities: ["text"],
  //         supported_reasoning_levels: [],
  //       },
  //     ])
  //     yield* credentials.create({
  //       integrationID: Integration.ID.make("openai"),
  //       value: Credential.OAuth.make({
  //         type: "oauth",
  //         methodID: Integration.MethodID.make("chatgpt-token-sharing"),
  //         access: "chatgpt-token",
  //         refresh: "refresh",
  //         expires: Date.now() + 60 * 60_000,
  //         metadata: { clientID: "oaiapp_issued" },
  //       }),
  //     })
  //     yield* addPlugin()
  //
  //     const available = (yield* models.available()).filter((model) => model.providerID === Provider.ID.openai)
  //     expect(available.map((model) => model.id).sort()).toEqual([
  //       Model.ID.make("gpt-5.6-sol"),
  //       Model.ID.make("gpt-6-future"),
  //     ])
  //     const sol = required(available.find((model) => model.id === "gpt-5.6-sol"))
  //     expect(sol.name).toBe("GPT-5.6-Sol")
  //     expect(sol.capabilities.input).toEqual(["text", "image"])
  //     expect(sol.variants.map((variant) => variant.id)).toEqual([
  //       Model.VariantID.make("low"),
  //       Model.VariantID.make("ultra"),
  //     ])
  //     expect(sol.limit).toEqual({ context: 272_000, output: 128_000 })
  //     expect(sol.cost).toEqual([])
  //     expect(sol.settings?.compaction).toEqual({ type: "summary" })
  //     const future = required(available.find((model) => model.id === "gpt-6-future"))
  //     expect(future.name).toBe("GPT-6-Future")
  //     expect(future.package).toBe("@opencode/ai/providers/openai")
  //     expect(future.limit).toEqual({ context: 272_000, output: 32_000 })
  //   }),
  // )
  //
  // it.live("shows catalog models while account models refresh in the background and saves them to KV", () =>
  //   Effect.gen(function* () {
  //     const catalog = yield* Provider.Service
  //     const models = yield* Model.Service
  //     const credentials = yield* Credential.Service
  //     const kv = yield* KV.Service
  //     yield* catalog.transform((editor) => {
  //       editor.update(Provider.ID.openai, (provider) => {
  //         provider.package = "@opencode/ai/providers/openai"
  //       })
  //       for (const id of ["gpt-5.5", "gpt-6-astra", "gpt-6-sol"])
  //         editor.models.update(Provider.ID.openai, Model.ID.make(id), () => {})
  //     })
  //     const requested = yield* Deferred.make<void>()
  //     const release = yield* Deferred.make<void>()
  //     const remote = [
  //       {
  //         slug: "gpt-6-future",
  //         display_name: "GPT-6-Future",
  //         visibility: "list",
  //         supported_in_api: true,
  //         context_window: 272_000,
  //         input_modalities: ["text"],
  //       },
  //     ]
  //     const http = HttpClient.make((request) =>
  //       Effect.gen(function* () {
  //         expect(request.url).toBe("https://api.openai.com/v1/models")
  //         expect(request.headers.authorization).toBe("Bearer chatgpt-token")
  //         yield* Deferred.succeed(requested, undefined)
  //         yield* Deferred.await(release)
  //         return HttpClientResponse.fromWeb(request, Response.json({ models: remote }))
  //       }),
  //     )
  //     yield* addPlugin(http)
  //     yield* credentials.create({
  //       integrationID: Integration.ID.make("openai"),
  //       value: Credential.OAuth.make({
  //         type: "oauth",
  //         methodID: Integration.MethodID.make("chatgpt-token-sharing"),
  //         access: "chatgpt-token",
  //         refresh: "refresh",
  //         expires: Date.now() + 60 * 60_000,
  //         metadata: { clientID: "oaiapp_issued" },
  //       }),
  //     })
  //     yield* Deferred.await(requested).pipe(Effect.timeout("2 seconds"))
  //     expect((yield* models.available()).filter((model) => model.providerID === Provider.ID.openai).map((model) => model.id)).toEqual([
  //       Model.ID.make("gpt-5.5"),
  //       Model.ID.make("gpt-6-astra"),
  //     ])
  //     const storage = PluginHost.storage(kv, ChatGPTPlugin.id)
  //     expect(yield* storage.get("models:oaiapp_issued")).toBeUndefined()
  //
  //     yield* Deferred.succeed(release, undefined)
  //     const available = yield* models.available().pipe(
  //       Effect.repeat({
  //         until: (current) => current.some((model) => model.providerID === Provider.ID.openai && model.id === "gpt-6-future"),
  //         schedule: Schedule.spaced("10 millis"),
  //       }),
  //       Effect.timeout("2 seconds"),
  //     )
  //     expect(available.filter((model) => model.providerID === Provider.ID.openai).map((model) => model.id)).toEqual([
  //       Model.ID.make("gpt-6-future"),
  //     ])
  //     expect(yield* storage.get("models:oaiapp_issued")).toEqual(remote)
  //   }),
  // )

  it.effect("routes ChatGPT over HTTP with only the listed catalog fallback models", () =>
    Effect.gen(function* () {
      const catalog = yield* Provider.Service
      const models = yield* Model.Service
      const credentials = yield* Credential.Service
      yield* catalog.transform((catalog) => {
        catalog.update(Provider.ID.openai, (draft) => {
          draft.package = "@opencode/ai/providers/openai"
          draft.settings = { transport: "websocket" }
        })
        catalog.models.update(Provider.ID.openai, Model.ID.make("gpt-6.2-sol"), (model) => {
          model.limit = { context: 1_050_000, input: 922_000, output: 128_000 }
          model.cost = [
            {
              input: Money.USDPerMillionTokens.make(1),
              output: Money.USDPerMillionTokens.make(2),
              cache: {
                read: Money.USDPerMillionTokens.make(0.1),
                write: Money.USDPerMillionTokens.zero,
              },
            },
          ]
        })
        catalog.models.update(Provider.ID.openai, Model.ID.make("gpt-5.5-pro"), () => {})
        catalog.models.update(Provider.ID.openai, Model.ID.make("gpt-5.4"), (model) => {
          model.limit = { context: 1_050_000, input: 922_000, output: 64_000 }
        })
        catalog.models.update(Provider.ID.openai, Model.ID.make("gpt-5.4-pro"), (model) => {
          model.modelID = Model.ID.make("gpt-5.4")
          model.body = { reasoning: { mode: "pro" } }
        })
        catalog.models.update(Provider.ID.openai, Model.ID.make("gpt-5.6"), () => {})
        catalog.models.update(Provider.ID.openai, Model.ID.make("gpt-5.6-sol"), (model) => {
          model.limit = { context: 1_050_000, input: 922_000, output: 128_000 }
        })
        catalog.models.update(Provider.ID.openai, Model.ID.make("gpt-4.1"), () => {})
        catalog.models.update(Provider.ID.openai, Model.ID.make("gpt-6-astra"), (model) => {
          model.limit = { context: 1_050_000, input: 922_000, output: 128_000 }
        })
        catalog.models.update(Provider.ID.openai, Model.ID.make("gpt-5.10"), (model) => {
          model.limit = { context: 1_050_000, input: 922_000, output: 128_000 }
        })
        catalog.models.update(Provider.ID.openai, Model.ID.make("gpt-5"), () => {})
        catalog.models.update(Provider.ID.openai, Model.ID.make("gpt-5.04-astra"), () => {})
        catalog.models.update(Provider.ID.openai, Model.ID.make("gpt-4.99"), () => {})
        for (const id of [
          "gpt-5.5",
          "gpt-5.5-fast",
          "gpt-5.6-luna",
          "gpt-5.6-luna-fast",
          "gpt-5.6-sol-fast",
          "gpt-5.6-terra",
          "gpt-5.6-terra-fast",
          "gpt-6-astra-fast",
          "gpt-6-luna",
          "gpt-6-luna-fast",
          "gpt-6-sol",
          "gpt-6-sol-fast",
          "gpt-6.1-sol",
          "gpt-6.1-sol-fast",
          "gpt-6.1-terra",
          "gpt-6.1-terra-fast",
        ])
          catalog.models.update(Provider.ID.openai, Model.ID.make(id), () => {})
      })
      yield* credentials.create({
        integrationID: Integration.ID.make("openai"),
        value: Credential.OAuth.make({
          type: "oauth",
          methodID: Integration.MethodID.make("chatgpt-token-sharing"),
          access: "chatgpt-token",
          refresh: "refresh",
          expires: Date.now() + 60_000,
        }),
      })
      yield* addPlugin()

      const direct = yield* request(Provider.ID.openai, "https://api.openai.com/v1")

      const provider = required(yield* catalog.get(Provider.ID.openai))
      expect(provider.package).toBe("@opencode/ai/providers/openai")
      expect(provider.settings?.transport).toBe("http")
      expect(provider.settings?.baseURL).toBe("https://api.openai.com/v1")
      expect(provider.headers).not.toHaveProperty("x-openai-chatpass-test")
      expect(direct.baseURL).toBe("https://api.openai.com/v1")
      expect(direct.headers).toEqual({
        "session-id": "ses_test",
        "thread-id": "ses_test",
        "x-client-request-id": "ses_test",
      })
      expect(direct.hasHttpHooks).toBe(false)
      const sessions = yield* Session.Service
      const location = yield* Location.Service
      const parent = yield* sessions.create({ location: { directory: location.directory } })
      const child = yield* sessions.create({ parentID: parent.id })
      expect((yield* request(Provider.ID.openai, "https://api.openai.com/v1", child.id)).headers).toEqual({
        "session-id": parent.id,
        "thread-id": child.id,
        "x-client-request-id": child.id,
      })
      const eligible = required(yield* models.get(Provider.ID.openai, Model.ID.make("gpt-6.2-sol")))
      expect(eligible.package).toBe("@opencode/ai/providers/openai")
      expect(eligible.headers).not.toHaveProperty("x-openai-chatpass-test")
      expect(eligible.cost).toEqual([])
      expect(eligible.limit).toEqual({ context: 1_050_000, input: 922_000, output: 128_000 })
      expect(eligible.enabled).toBe(true)
      expect(yield* models.get(Provider.ID.openai, Model.ID.make("gpt-5.6-sol"))).toBeUndefined()
      expect(required(yield* models.get(Provider.ID.openai, Model.ID.make("gpt-6-astra"))).enabled).toBe(true)
      for (const id of [
        "gpt-5.5",
        "gpt-5.5-fast",
        "gpt-5.5-pro",
        "gpt-5.4-pro",
        "gpt-5.4",
        "gpt-5.6",
        "gpt-4.1",
        "gpt-5.10",
        "gpt-5",
        "gpt-5.04-astra",
        "gpt-4.99",
      ])
        expect(yield* models.get(Provider.ID.openai, Model.ID.make(id))).toBeUndefined()
      expect(
        (yield* models.available())
          .filter((model) => model.providerID === Provider.ID.openai)
          .map((model) => model.id)
          .sort(),
      ).toEqual(
        [
          "gpt-5.6-luna",
          "gpt-5.6-luna-fast",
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
          "gpt-6.2-sol",
        ].map((id) => Model.ID.make(id)),
      )
    }),
  )

  it.effect("offers the catalog's Sign in with ChatGPT list instead of the built-in one", () =>
    Effect.gen(function* () {
      const catalog = yield* Provider.Service
      const models = yield* Model.Service
      const credentials = yield* Credential.Service
      yield* catalog.transform((catalog) => {
        catalog.update(Provider.ID.openai, (draft) => {
          draft.package = "@opencode/ai/providers/openai"
        })
        for (const id of ["gpt-5.5", "gpt-6-sol", "gpt-7"])
          catalog.models.update(Provider.ID.openai, Model.ID.make(id), () => {})
      })
      yield* credentials.create({
        integrationID: Integration.ID.make("openai"),
        value: Credential.OAuth.make({
          type: "oauth",
          methodID: Integration.MethodID.make("chatgpt-token-sharing"),
          access: "chatgpt-token",
          refresh: "refresh",
          expires: Date.now() + 60_000,
        }),
      })
      yield* addPlugin().pipe(
        Effect.provideService(
          ModelsDev.Service,
          subscriptionCatalog({ current: { "openai-chatgpt": [{ id: "gpt-6-sol" }, { id: "gpt-7" }] } }),
        ),
      )
      expect(
        (yield* models.available())
          .filter((model) => model.providerID === Provider.ID.openai)
          .map((model) => model.id)
          .sort(),
      ).toEqual([Model.ID.make("gpt-6-sol"), Model.ID.make("gpt-7")])
    }),
  )

  it.effect("lets the account's own list replace the models.dev list once it loads", () =>
    Effect.gen(function* () {
      const catalog = yield* Provider.Service
      const models = yield* Model.Service
      const credentials = yield* Credential.Service
      yield* catalog.transform((catalog) => {
        catalog.update(Provider.ID.openai, (draft) => {
          draft.package = "@opencode/ai/providers/openai"
        })
        for (const id of ["gpt-6-sol", "gpt-6.2-sol"])
          catalog.models.update(Provider.ID.openai, Model.ID.make(id), () => {})
        catalog.models.update(Provider.ID.openai, Model.ID.make("gpt-6.2-sol-fast"), (model) => {
          model.modelID = Model.ID.make("gpt-6.2-sol")
        })
      })
      yield* credentials.create({
        integrationID: Integration.ID.make("openai"),
        value: Credential.OAuth.make({
          type: "oauth",
          methodID: Integration.MethodID.make("chatgpt-token-sharing"),
          access: "chatgpt-token",
          refresh: "refresh",
          expires: Date.now() + 60 * 60_000,
          metadata: { clientID: "oaiapp_issued" },
        }),
      })
      const requests: string[] = []
      yield* addPlugin(
        HttpClient.make((request) => {
          requests.push(`${request.url} ${request.headers.authorization}`)
          return Effect.succeed(
            HttpClientResponse.fromWeb(
              request,
              Response.json({
                models: [
                  {
                    slug: "gpt-6.2-sol",
                    visibility: "list",
                    supported_in_api: true,
                    service_tiers: [{ id: "priority" }],
                  },
                ],
              }),
            ),
          )
        }),
      ).pipe(
        Effect.provideService(
          ModelsDev.Service,
          subscriptionCatalog({
            current: {
              "openai-chatgpt": [
                { id: "gpt-6-sol" },
                { id: "gpt-6.2-sol", modalities: { input: ["text", "pdf"], output: ["text"] } },
              ],
            },
          }),
        ),
      )
      const available = models.available().pipe(
        Effect.map((all) =>
          all
            .filter((model) => model.providerID === Provider.ID.openai)
            .map((model) => String(model.id))
            .sort()
            .join(),
        ),
      )
      const deadline = performance.now() + 15_000
      while ((yield* available) !== "gpt-6.2-sol,gpt-6.2-sol-fast") {
        if (performance.now() > deadline) throw new Error(`still ${yield* available}`)
        yield* TestClock.withLive(Effect.sleep("1 millis"))
      }
      expect(requests[0]).toBe("https://api.openai.com/v1/models Bearer chatgpt-token")
      for (const id of ["gpt-6.2-sol", "gpt-6.2-sol-fast"]) {
        const model = required(yield* models.get(Provider.ID.openai, Model.ID.make(id)))
        expect(model.capabilities.input).toEqual(["text", "pdf"])
      }
    }),
  )

  it.effect("falls back to the plan list while a switched-to account's list loads", () =>
    Effect.gen(function* () {
      const catalog = yield* Provider.Service
      const models = yield* Model.Service
      const credentials = yield* Credential.Service
      yield* catalog.transform((catalog) => {
        catalog.update(Provider.ID.openai, (draft) => {
          draft.package = "@opencode/ai/providers/openai"
        })
        for (const id of ["gpt-6-sol", "gpt-6.2-sol"])
          catalog.models.update(Provider.ID.openai, Model.ID.make(id), () => {})
        catalog.models.update(Provider.ID.openai, Model.ID.make("gpt-6.2-sol-fast"), (model) => {
          model.modelID = Model.ID.make("gpt-6.2-sol")
        })
      })
      const sharing = (access: string, clientID: string) =>
        credentials.create({
          integrationID: Integration.ID.make("openai"),
          value: Credential.OAuth.make({
            type: "oauth",
            methodID: Integration.MethodID.make("chatgpt-token-sharing"),
            access,
            refresh: "refresh",
            expires: Date.now() + 60 * 60_000,
            metadata: { clientID },
          }),
        })
      const listed = (slug: string, tiers: string[]) =>
        Response.json({
          models: [{ slug, visibility: "list", supported_in_api: true, service_tiers: tiers.map((id) => ({ id })) }],
        })
      yield* sharing("token-a", "oaiapp_a")
      const release = yield* Deferred.make<void>()
      yield* addPlugin(
        HttpClient.make((request) =>
          request.headers.authorization === "Bearer token-b"
            ? Deferred.await(release).pipe(Effect.as(HttpClientResponse.fromWeb(request, listed("gpt-6-sol", []))))
            : Effect.succeed(HttpClientResponse.fromWeb(request, listed("gpt-6.2-sol", ["priority"]))),
        ),
      ).pipe(
        Effect.provideService(
          ModelsDev.Service,
          subscriptionCatalog({ current: { "openai-chatgpt": [{ id: "gpt-6-sol" }, { id: "gpt-6.2-sol" }] } }),
        ),
      )
      const available = models.available().pipe(
        Effect.map((all) =>
          all
            .filter((model) => model.providerID === Provider.ID.openai)
            .map((model) => String(model.id))
            .sort()
            .join(),
        ),
      )
      const until = Effect.fn(function* (expected: string) {
        const deadline = performance.now() + 15_000
        while ((yield* available) !== expected) {
          if (performance.now() > deadline) throw new Error(`still ${yield* available}`)
          yield* TestClock.withLive(Effect.sleep("1 millis"))
        }
      })
      yield* until("gpt-6.2-sol,gpt-6.2-sol-fast")

      yield* credentials.activate((yield* sharing("token-b", "oaiapp_b")).id)
      yield* drain
      expect(yield* available).toBe("gpt-6-sol,gpt-6.2-sol")

      yield* Deferred.succeed(release, undefined)
      yield* until("gpt-6-sol")
    }),
  )

  it.effect("keeps the token-sharing safeguards when the token cannot be refreshed at load", () =>
    Effect.gen(function* () {
      const catalog = yield* Provider.Service
      const models = yield* Model.Service
      const credentials = yield* Credential.Service
      yield* catalog.transform((catalog) => {
        catalog.update(Provider.ID.openai, (draft) => {
          draft.package = "@opencode/ai/providers/openai"
        })
        catalog.models.update(Provider.ID.openai, Model.ID.make("gpt-6-astra"), () => {})
      })
      // An expired token without a registered client ID cannot be refreshed.
      yield* credentials.create({
        integrationID: Integration.ID.make("openai"),
        value: Credential.OAuth.make({
          type: "oauth",
          methodID: Integration.MethodID.make("chatgpt-token-sharing"),
          access: "stale-token",
          refresh: "refresh",
          expires: 1,
        }),
      })
      yield* addLegacyPlugin()
      yield* addPlugin()

      const provider = required(yield* catalog.get(Provider.ID.openai))
      expect(provider.settings?.transport).toBe("http")
      expect(provider.settings?.compaction).toEqual({ type: "summary" })
      const model = required(yield* models.get(Provider.ID.openai, Model.ID.make("gpt-6-astra")))
      expect(model.compatibility?.supportsEffortUpdates).toBe(false)
      expect(model.settings?.compaction).toEqual({ type: "summary" })
    }),
  )

  it.effect("keeps the full OpenAI catalog under an API key connection", () =>
    Effect.gen(function* () {
      const catalog = yield* Provider.Service
      const models = yield* Model.Service
      const credentials = yield* Credential.Service
      yield* catalog.transform((catalog) => {
        catalog.update(Provider.ID.openai, (draft) => {
          draft.package = "@opencode/ai/providers/openai"
        })
        catalog.models.update(Provider.ID.openai, Model.ID.make("gpt-5.5"), (model) => {
          model.limit = { context: 1_050_000, input: 922_000, output: 128_000 }
        })
        catalog.models.update(Provider.ID.openai, Model.ID.make("gpt-4.1"), () => {})
      })
      yield* credentials.create({
        integrationID: Integration.ID.make("openai"),
        value: Credential.Key.make({ type: "key", key: "sk-test" }),
      })
      yield* addPlugin()
      yield* addLegacyPlugin()

      const direct = yield* request(Provider.ID.openai, "https://api.openai.com/v1")

      const provider = required(yield* catalog.get(Provider.ID.openai))
      const model = required(yield* models.get(Provider.ID.openai, Model.ID.make("gpt-5.5")))
      expect(model.package).toBe("@opencode/ai/providers/openai")
      expect(model.enabled).toBe(true)
      expect(model.limit).toEqual({ context: 1_050_000, input: 922_000, output: 128_000 })
      expect(provider.settings?.transport).toBe("websocket")
      expect(model.settings?.transport).toBeUndefined()
      expect(direct.baseURL).toBe("https://api.openai.com/v1")
      expect(direct.headers).toEqual({})
      expect(direct.hasHttpHooks).toBe(false)
      expect(provider.headers).not.toHaveProperty("x-openai-chatpass-test")
      expect(required(yield* models.get(Provider.ID.openai, Model.ID.make("gpt-4.1"))).enabled).toBe(true)
    }),
  )

  it.effect("keeps routes and modalities in sync when switching between ChatGPT, Codex and an API key", () =>
    Effect.gen(function* () {
      const catalog = yield* Provider.Service
      const credentials = yield* Credential.Service
      const resolver = yield* ModelResolver.Service
      const astra = Model.Ref.parse("openai/gpt-6.3-astra")
      const inputs = resolver.resolve(astra).pipe(Effect.map((model) => model?.capabilities.input))
      const kv = yield* KV.Service
      yield* catalog.transform((editor) => {
        editor.update(Provider.ID.openai, (provider) => {
          provider.package = "@opencode/ai/providers/openai"
        })
        editor.models.update(astra.providerID, astra.id, (model) => {
          model.capabilities.input = ["text", "image", "pdf", "audio"]
        })
      })
      const legacy = yield* credentials.create({
        integrationID: Integration.ID.make("openai"),
        value: Credential.OAuth.make({
          type: "oauth",
          methodID: Integration.MethodID.make("chatgpt-browser"),
          access: "codex-token",
          refresh: "codex-refresh",
          expires: Date.now() + 60 * 60_000,
          metadata: { accountID: "acct_123" },
        }),
      })
      yield* PluginHost.storage(kv, ChatGPTPlugin.id).set("models:oaiapp_issued", [
        {
          slug: astra.id,
          display_name: "GPT-6.3 Astra",
          visibility: "list",
          supported_in_api: true,
          context_window: 272_000,
          input_modalities: ["text"],
        },
      ])
      const sharing = yield* credentials.create({
        integrationID: Integration.ID.make("openai"),
        value: Credential.OAuth.make({
          type: "oauth",
          methodID: Integration.MethodID.make("chatgpt-token-sharing"),
          access: "sharing-token",
          refresh: "sharing-refresh",
          expires: Date.now() + 60 * 60_000,
          metadata: { clientID: "oaiapp_issued" },
        }),
      })
      const subscription = subscriptionCatalog({
        current: {
          "openai-chatgpt": [{ id: astra.id, modalities: { input: ["text", "image", "pdf"], output: ["text"] } }],
          "openai-codex": [{ id: astra.id, modalities: { input: ["text", "audio"], output: ["text"] } }],
        },
      })
      yield* addPlugin().pipe(Effect.provideService(ModelsDev.Service, subscription))
      yield* addLegacyPlugin().pipe(Effect.provideService(ModelsDev.Service, subscription))
      expect((yield* catalog.get(Provider.ID.openai))?.settings?.baseURL).toBe("https://api.openai.com/v1")
      expect(yield* inputs).toEqual(["text", "image", "pdf"])

      yield* credentials.activate(legacy.id)
      yield* drain
      const codex = yield* catalog.get(Provider.ID.openai)
      expect(codex?.settings?.baseURL).toBe("https://chatgpt.com/backend-api/codex")
      expect(codex?.headers?.["chatgpt-account-id"]).toBe("acct_123")
      expect(yield* inputs).toEqual(["text", "audio"])

      yield* credentials.activate(sharing.id)
      yield* drain
      const direct = yield* catalog.get(Provider.ID.openai)
      expect(direct?.settings?.baseURL).toBe("https://api.openai.com/v1")
      expect(direct?.settings?.transport).toBe("http")
      expect(direct?.headers?.["chatgpt-account-id"]).toBeUndefined()
      expect(yield* inputs).toEqual(["text", "image", "pdf"])

      yield* credentials.create({
        integrationID: Integration.ID.make("openai"),
        value: Credential.Key.make({ type: "key", key: "sk-test" }),
      })
      yield* drain
      expect(yield* inputs).toEqual(["text", "image", "pdf", "audio"])
    }).pipe(Effect.provide(ModelResolver.layer)),
  )

  for (const connection of ["chatgpt", "key"] as const) {
    it.effect(`${connection} compaction uses plugin defaults but allows later model and variant overrides`, () =>
      Effect.gen(function* () {
        const catalog = yield* Provider.Service
        const models = yield* Model.Service
        const credentials = yield* Credential.Service
        const providerID = Provider.ID.openai
        const baseID = Model.ID.make("gpt-6-sol")
        const modelID = Model.ID.make("gpt-6.1-sol")
        const variantID = Model.ID.make("gpt-6-astra")
        // const kv = yield* KV.Service
        yield* catalog.transform((editor) => {
          editor.update(providerID, (provider) => {
            provider.package = "@opencode/ai/providers/openai/responses"
          })
          for (const id of [baseID, modelID, variantID])
            editor.models.update(providerID, id, (model) => {
              model.modelID = baseID
            })
          editor.models.update(providerID, modelID, (model) => {
            model.settings = { compaction: { type: "native" } }
          })
        })
        yield* credentials.create({
          integrationID: Integration.ID.make("openai"),
          value:
            connection === "chatgpt"
              ? Credential.OAuth.make({
                  type: "oauth",
                  methodID: Integration.MethodID.make("chatgpt-token-sharing"),
                  access: "chatgpt-token",
                  refresh: "refresh",
                  expires: Date.now() + 60_000,
                  metadata: { clientID: "oaiapp_issued" },
                })
              : Credential.Key.make({ type: "key", key: "sk-test" }),
        })
        // if (connection === "chatgpt")
        //   yield* PluginHost.storage(kv, ChatGPTPlugin.id).set("models:oaiapp_issued", [
        //     {
        //       slug: "gpt-5.5",
        //       display_name: "GPT-5.5",
        //       visibility: "list",
        //       supported_in_api: true,
        //       context_window: 272_000,
        //       input_modalities: ["text"],
        //     },
        //   ])
        yield* addPlugin()
        yield* addLegacyPlugin()
        const resolver = yield* ModelResolver.Service
        const resolve = (id: Model.ID, variant?: Model.VariantID) =>
          models.get(providerID, id).pipe(
            Effect.flatMap((model) => resolver.resolveModel(required(model), variant)),
            Effect.map((result) => result.compaction),
          )

        expect(yield* resolve(baseID)).toEqual(connection === "chatgpt" ? { type: "summary" } : undefined)
        expect(yield* resolve(modelID)).toEqual({ type: connection === "chatgpt" ? "summary" : "native" })

        // A later provider default does not override the ChatGPT model policy.
        yield* catalog.transform((editor) => {
          editor.update(providerID, (provider) => {
            provider.settings = { compaction: { type: "native" } }
          })
        })
        expect(yield* resolve(baseID)).toEqual({ type: connection === "chatgpt" ? "summary" : "native" })

        yield* catalog.transform((editor) => {
          editor.update(providerID, (provider) => {
            provider.settings = { compaction: { type: "summary" } }
          })
        })
        yield* models.transform((editor) => {
          editor.update(providerID, modelID, (model) => {
            model.settings = { compaction: { type: "native" } }
          })
          editor.update(providerID, variantID, (model) => {
            model.settings = { compaction: { type: "summary" } }
            model.variants = [{ id: Model.VariantID.make("high"), settings: { compaction: { type: "native" } } }]
          })
        })
        expect(yield* resolve(baseID)).toEqual({ type: "summary" })
        expect(yield* resolve(modelID)).toEqual({ type: "native" })
        expect(yield* resolve(variantID, Model.VariantID.make("high"))).toEqual({ type: "native" })
      }).pipe(Effect.provide(ModelResolver.layer)),
    )
  }

  for (const connection of ["chatgpt", "key"] as const) {
    it.effect(`${connection} sends mid-session reasoning effort switches in a form its backend accepts`, () =>
      Effect.gen(function* () {
        const catalog = yield* Provider.Service
        const models = yield* Model.Service
        const credentials = yield* Credential.Service
        const modelID = Model.ID.make("gpt-6.1-sol")
        yield* catalog.transform((editor) => {
          editor.update(Provider.ID.openai, (provider) => {
            provider.package = "@opencode/ai/providers/openai"
          })
          editor.models.update(Provider.ID.openai, modelID, (model) => {
            model.variants = ["high", "max"].map((effort) => ({
              id: Model.VariantID.make(effort),
              settings: { reasoningEffort: effort },
            }))
          })
        })
        yield* credentials.create({
          integrationID: Integration.ID.make("openai"),
          value:
            connection === "chatgpt"
              ? Credential.OAuth.make({
                  type: "oauth",
                  methodID: Integration.MethodID.make("chatgpt-token-sharing"),
                  access: "chatgpt-token",
                  refresh: "refresh",
                  expires: Date.now() + 60_000,
                  metadata: { clientID: "oaiapp_issued" },
                })
              : Credential.Key.make({ type: "key", key: "sk-test" }),
        })
        yield* addPlugin()
        yield* addLegacyPlugin()
        const resolver = yield* ModelResolver.Service
        const model = required(yield* models.get(Provider.ID.openai, modelID))
        const body = (variant: string, messages: ReadonlyArray<Message>) =>
          resolver.resolveModel(model, Model.VariantID.make(variant)).pipe(
            Effect.flatMap((resolved) => compileRequest(ai.request({ model: resolved.model, messages }))),
            Effect.map((compiled) => compiled.body),
          )
        const switched = [
          Message.user("a"),
          Message.assistant("b"),
          Message.effort({ effort: "max", previous: "high" }),
          Message.user("c"),
        ]
        const switchedBack = [
          ...switched,
          Message.assistant("d"),
          Message.effort({ effort: "high", previous: "max" }),
          Message.user("e"),
        ]
        const user = (text: string) => ({ role: "user", content: [{ type: "input_text", text }] })
        const assistant = (text: string) => ({ role: "assistant", content: [{ type: "output_text", text }] })
        const update = (effort: string) => ({ type: "configuration_update", reasoning: { effort } })

        expect([yield* body("max", switched), yield* body("high", switchedBack)]).toMatchObject(
          {
            chatgpt: [
              { reasoning: { effort: "max" }, input: [user("a"), assistant("b"), user("c")] },
              {
                reasoning: { effort: "high" },
                input: [user("a"), assistant("b"), user("c"), assistant("d"), user("e")],
              },
            ],
            key: [
              { reasoning: { effort: "high" }, input: [user("a"), assistant("b"), update("max"), user("c")] },
              {
                reasoning: { effort: "high" },
                input: [user("a"), assistant("b"), update("max"), user("c"), assistant("d"), update("high"), user("e")],
              },
            ],
          }[connection],
        )
      }).pipe(Effect.provide(ModelResolver.layer)),
    )
  }
})
