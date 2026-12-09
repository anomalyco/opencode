import { describe, expect } from "bun:test"
import { Cause, Effect, Exit, Layer, Stream } from "effect"
import { HttpClient, HttpClientRequest, HttpClientResponse } from "effect/http"
import { AI, ai } from "@opencode/ai/effect"
import { Credential } from "@opencode/core/credential"
import { Flag } from "@opencode/core/flag"
import { Integration } from "@opencode/core/integration"
import { Model } from "@opencode/core/model"
import { ModelResolver } from "@opencode/core/model-resolver"
import { Plugin } from "@opencode/core/plugin"
import { PluginHost } from "@opencode/core/plugin/host"
import { ProviderPlugins } from "@opencode/core/plugin/provider"
import { VercelPlugin } from "@opencode/core/plugin/provider/vercel"
import { Provider } from "@opencode/core/provider"
import { withEnv } from "../fixture/env"
import { testEffect } from "../lib/effect"
import { eventually } from "../lib/eventually"
import { PluginTestLayer } from "./fixture"

const it = testEffect(PluginTestLayer)
const integrationID = Integration.ID.make("vercel")
const providerID = Provider.ID.make("vercel")
const methodID = Integration.MethodID.make("gateway-oauth")
const clientID = "test-opencode-app"
const tokenEndpoint = "https://api.vercel.com/login/oauth/token"
const introspectEndpoint = "https://api.vercel.com/login/oauth/token/introspect"
const revokeEndpoint = "https://api.vercel.com/login/oauth/token/revoke"
const team = { id: "team_work", slug: "work", name: "Work" }
const token = { access_token: "test-access", refresh_token: "test-refresh", expires_in: 3600 }

type Reply = { status: number; body: unknown }

function backend() {
  const requests: { method: string; url: string; body: string; authorization: string | null; team: string | null }[] =
    []
  const replies = {
    tokens: [{ status: 200, body: token }] as Reply[],
    introspect: [{ status: 200, body: { active: true, team } }] as Reply[],
  }
  const reply = (queue: Reply[]) => {
    const next = queue.shift()
    return next ? Response.json(next.body, { status: next.status }) : new Response(null, { status: 500 })
  }
  const client = HttpClient.make((request) =>
    Effect.gen(function* () {
      const web = yield* HttpClientRequest.toWeb(request).pipe(Effect.orDie)
      requests.push({
        method: web.method,
        url: web.url,
        body: yield* Effect.promise(() => web.text()),
        authorization: web.headers.get("authorization"),
        team: web.headers.get("x-vercel-ai-gateway-team"),
      })
      const response = (() => {
        if (web.url === tokenEndpoint) return reply(replies.tokens)
        if (web.url === introspectEndpoint) return reply(replies.introspect)
        if (web.url === revokeEndpoint) return new Response(null, { status: 200 })
        if (web.url === "https://ai-gateway.vercel.sh/v1/responses") {
          return new Response('data: {"type":"response.completed","response":{"id":"resp_fixture"}}\n\n', {
            headers: { "content-type": "text/event-stream" },
          })
        }
        return new Response(null, { status: 404 })
      })()
      return HttpClientResponse.fromWeb(request, response)
    }),
  )
  return { requests, replies, client }
}

const form = (server: ReturnType<typeof backend>, url: string) =>
  server.requests
    .filter((request) => request.url === url)
    .map((request) => Object.fromEntries(new URLSearchParams(request.body)))

const register = Effect.fn(function* (
  client: HttpClient.HttpClient,
  flags = "vercel_signin",
  id: string | null = clientID,
) {
  const plugin = yield* Plugin.Service
  const host = yield* PluginHost.make(plugin, VercelPlugin.id)
  yield* withEnv({ OPENCODE_VERCEL_CLIENT_ID: id ?? undefined }, () =>
    VercelPlugin.effect(host).pipe(
      Effect.provideService(HttpClient.HttpClient, client),
      Effect.provide(Flag.testLayer([], { overrides: flags })),
    ),
  )
  return yield* Integration.Service
})

// Signs in through the loopback callback and waits until the attempt settles.
const login = Effect.fn(function* (integrations: Integration.Interface) {
  const attempt = yield* integrations.oauth.connect({ integrationID, methodID })
  const authorization = new URL(attempt.url)
  const callback = new URL(authorization.searchParams.get("redirect_uri") ?? "")
  callback.searchParams.set("state", authorization.searchParams.get("state") ?? "")
  callback.searchParams.set("code", "test-code")
  yield* Effect.promise(() => fetch(callback, { headers: { Connection: "close" } }))
  const status = yield* eventually(
    integrations.oauth.status({ integrationID, attemptID: attempt.attemptID }),
    (value) => value.status !== "pending",
  )
  return { authorization, status }
})

const stored = (refresh: string) =>
  Effect.gen(function* () {
    const credentials = yield* Credential.Service
    return yield* credentials.create({
      integrationID,
      label: "Work",
      value: Credential.OAuth.make({
        type: "oauth",
        methodID,
        access: "expired-access",
        refresh,
        expires: 1,
        metadata: { teamID: team.id, teamName: team.name },
      }),
    })
  })

describe("Vercel OAuth", () => {
  it.effect("is a built-in provider plugin", () =>
    Effect.sync(() => {
      expect(ProviderPlugins).toContain(VercelPlugin)
    }),
  )

  it.effect("offers no sign-in while the vercel_signin flag is off", () =>
    Effect.gen(function* () {
      const integrations = yield* register(backend().client, "all,-vercel_signin")
      expect(yield* integrations.get(integrationID)).toBeUndefined()
    }),
  )

  it.effect("offers no sign-in without a client ID", () =>
    Effect.gen(function* () {
      const integrations = yield* register(backend().client, "vercel_signin", null)
      expect(yield* integrations.get(integrationID)).toBeUndefined()
    }),
  )

  it.live("signs in to the team chosen on Vercel and sends its token and team header to AI Gateway", () =>
    withEnv({ AI_GATEWAY_API_KEY: undefined }, () =>
      Effect.gen(function* () {
        const server = backend()
        const catalog = yield* Provider.Service
        const models = yield* Model.Service
        const modelID = Model.ID.make("openai/gpt-fixture")
        yield* catalog.transform((editor) => {
          editor.update(providerID, (provider) => {
            provider.package = "@opencode/ai/providers/vercel-ai-gateway"
          })
          editor.models.update(providerID, modelID, () => {})
        })
        const integrations = yield* register(server.client)
        const credentials = yield* Credential.Service
        const result = yield* login(integrations)
        expect(result.status.status).toBe("complete")
        expect(result.authorization.origin + result.authorization.pathname).toBe("https://vercel.com/oauth/authorize")
        expect(Object.fromEntries(result.authorization.searchParams)).toMatchObject({
          client_id: clientID,
          response_type: "code",
          code_challenge_method: "S256",
          scope: "openid offline_access",
          teamSelection: "single-team",
          prompt: "consent",
        })
        const redirect = new URL(result.authorization.searchParams.get("redirect_uri") ?? "")
        expect(redirect.hostname).toBe("127.0.0.1")
        expect(redirect.pathname).toBe("/oauth/callback")
        const exchange = form(server, tokenEndpoint)
        expect(exchange).toEqual([
          expect.objectContaining({
            grant_type: "authorization_code",
            client_id: clientID,
            code: "test-code",
            redirect_uri: redirect.href,
          }),
        ])
        expect(exchange[0]).not.toHaveProperty("client_secret")
        expect(form(server, introspectEndpoint)).toEqual([{ token: token.access_token }])

        const saved = (yield* credentials.list(integrationID))[0]
        expect(saved?.label).toBe(team.name)
        expect(saved?.value).toMatchObject({
          type: "oauth",
          methodID,
          access: token.access_token,
          refresh: token.refresh_token,
          metadata: { teamID: team.id, teamName: team.name },
        })

        const selected = yield* eventually(
          models.get(providerID, modelID),
          (model) => model?.headers?.["x-vercel-ai-gateway-team"] === team.id,
        )
        if (!selected) throw new Error("Expected the catalog model")
        const resolved = yield* ModelResolver.resolveModel(selected, undefined, saved?.value)
        yield* ai
          .stream(ai.request({ model: resolved, prompt: "Hello" }))
          .pipe(
            Stream.runDrain,
            Effect.provide(
              Layer.fresh(AI.layer.pipe(Layer.provide(Layer.succeed(HttpClient.HttpClient, server.client)))),
            ),
          )
        expect(server.requests.at(-1)).toMatchObject({
          authorization: `Bearer ${token.access_token}`,
          team: team.id,
        })
      }),
    ),
  )

  it.live("names a team the token can't read by its slug", () =>
    Effect.gen(function* () {
      const server = backend()
      server.replies.introspect = [{ status: 200, body: { active: true, team: { id: team.id, slug: team.slug } } }]
      const integrations = yield* register(server.client)
      const credentials = yield* Credential.Service
      expect((yield* login(integrations)).status.status).toBe("complete")
      const saved = (yield* credentials.list(integrationID))[0]
      expect(saved?.label).toBe(team.slug)
      expect(saved?.value).toMatchObject({ metadata: { teamID: team.id, teamName: team.slug } })
    }),
  )

  it.live("fails sign-in when introspection returns no team", () =>
    Effect.gen(function* () {
      const server = backend()
      server.replies.introspect = [{ status: 200, body: { active: true, team: null } }]
      const integrations = yield* register(server.client)
      const credentials = yield* Credential.Service
      expect((yield* login(integrations)).status).toMatchObject({
        status: "failed",
        message: expect.stringContaining("invalid OAuth response"),
      })
      expect(yield* credentials.list(integrationID)).toEqual([])
    }),
  )
  ;[429, 503].forEach((status) =>
    it.live(`explains a ${status} from the token endpoint`, () =>
      Effect.gen(function* () {
        const server = backend()
        server.replies.tokens = [{ status, body: {} }]
        const integrations = yield* register(server.client)
        expect((yield* login(integrations)).status).toMatchObject({
          status: "failed",
          message: `Vercel is unavailable (${status}). Try again in a moment.`,
        })
      }),
    ),
  )

  it.live("fails sign-in on an invalid token response without saving a credential", () =>
    Effect.gen(function* () {
      const server = backend()
      server.replies.tokens = [{ status: 200, body: { ...token, refresh_token: undefined } }]
      const integrations = yield* register(server.client)
      const credentials = yield* Credential.Service
      const status = (yield* login(integrations)).status
      expect(status).toMatchObject({ status: "failed", message: expect.stringContaining("invalid OAuth response") })
      expect(JSON.stringify(status)).not.toContain(token.access_token)
      expect(yield* credentials.list(integrationID)).toEqual([])
    }),
  )

  it.effect("rotates refresh tokens with the current client ID and keeps the team", () =>
    Effect.gen(function* () {
      const server = backend()
      const credentials = yield* Credential.Service
      const saved = yield* stored("single-use-refresh")
      const integrations = yield* register(server.client)
      const connection = yield* integrations.connection.active(integrationID)
      if (!connection) throw new Error("Expected stored connection")
      const value = yield* integrations.connection.resolve(connection)
      expect(form(server, tokenEndpoint)).toEqual([
        { client_id: clientID, grant_type: "refresh_token", refresh_token: "single-use-refresh" },
      ])
      expect(value).toMatchObject({ access: token.access_token, refresh: token.refresh_token })
      expect(yield* credentials.get(saved.id)).toMatchObject({
        id: saved.id,
        label: "Work",
        value: { ...value, metadata: { teamID: team.id, teamName: team.name } },
      })
    }),
  )

  it.effect("asks to sign in again when the refresh token was revoked", () =>
    Effect.gen(function* () {
      const server = backend()
      server.replies.tokens = [{ status: 400, body: { error: "invalid_grant" } }]
      const credentials = yield* Credential.Service
      const saved = yield* stored("saved-refresh")
      const integrations = yield* register(server.client)
      const connection = yield* integrations.connection.active(integrationID)
      if (!connection) throw new Error("Expected stored connection")
      const result = yield* integrations.connection.resolve(connection).pipe(Effect.exit)
      if (Exit.isSuccess(result)) throw new Error("Expected refresh to fail")
      expect(Cause.pretty(result.cause)).toContain("Vercel sign-in expired or was revoked. Sign in with Vercel again.")
      expect(yield* credentials.list(integrationID)).toEqual([saved])
    }),
  )

  it.effect("revokes the refresh token on sign-out", () =>
    Effect.gen(function* () {
      const server = backend()
      const saved = yield* stored("saved-refresh")
      const integrations = yield* register(server.client)
      yield* integrations.connection.remove(saved.id)
      expect(server.requests.map((request) => request.url)).toEqual([revokeEndpoint])
      expect(form(server, revokeEndpoint)).toEqual([{ client_id: clientID, token: "saved-refresh" }])
      const credentials = yield* Credential.Service
      expect(yield* credentials.list(integrationID)).toEqual([])
    }),
  )
})
