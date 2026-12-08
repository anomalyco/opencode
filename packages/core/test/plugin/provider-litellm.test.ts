import { Bus } from "@opencode/core/bus"
import { Config } from "@opencode/core/config"
import { ConfigProviderPlugin } from "@opencode/core/config/plugin/provider"
import { Credential } from "@opencode/core/credential"
import { Integration } from "@opencode/core/integration"
import { Model } from "@opencode/core/model"
import { Plugin } from "@opencode/core/plugin"
import { PluginHost } from "@opencode/core/plugin/host"
import { ProviderPlugins } from "@opencode/core/plugin/provider"
import { LiteLLMPlugin } from "@opencode/core/plugin/provider/litellm"
import { Provider } from "@opencode/core/provider"
import { Document, Event, Info } from "@opencode/schema/config"
import { describe, expect } from "bun:test"
import { Clock, Effect, Schema } from "effect"
import { TestClock } from "effect/testing"
import captured from "../fixture/litellm.json"
import { withEnv } from "../fixture/env"
import { advance, drain } from "../lib/clock"
import { eventually } from "../lib/eventually"
import { testEffect } from "../lib/effect"
import { PluginTestLayer } from "./fixture"

const it = testEffect(PluginTestLayer)
const providerID = Provider.ID.make("litellm")
const integrationID = Integration.ID.make("litellm")
const decode = Schema.decodeUnknownSync(Info)
const unset = {
  LITELLM_API_KEY: undefined,
  LITELLM_PROXY_API_KEY: undefined,
  LITELLM_BASE_URL: undefined,
  LITELLM_PROXY_URL: undefined,
}

const unauthorized = {
  error: { message: "Authentication Error, No api key passed in.", type: "auth_error", param: null, code: "401" },
}

type Reply = { readonly status: number; readonly body: unknown }

const proxy = Effect.acquireRelease(
  Effect.sync(() => {
    const state = {
      info: { status: 200, body: captured.model_info } as Reply,
      models: { status: 200, body: captured.models } as Reply,
      requests: [] as { readonly path: string; readonly authorization: string | null }[],
      headers: [] as Headers[],
      // Like a proxy with a master key, which answers 401 without one of its key headers.
      requireKey: false,
    }
    const server = Bun.serve({
      port: 0,
      fetch: (request) => {
        const path = new URL(request.url).pathname
        state.requests.push({ path, authorization: request.headers.get("authorization") })
        state.headers.push(request.headers)
        if (state.requireKey && !request.headers.has("authorization") && !request.headers.has("x-litellm-api-key"))
          return Response.json(unauthorized, { status: 401 })
        const reply = path === "/v1/model/info" ? state.info : path === "/v1/models" ? state.models : undefined
        if (!reply) return new Response(null, { status: 404 })
        return Response.json(reply.body, { status: reply.status })
      },
    })
    return { state, server, origin: server.url.origin }
  }),
  ({ server }) => Effect.promise(() => server.stop(true)),
)

// The flag is off outside local and dev builds, so each test turns it on the way a user would.
const configure = Effect.fn(function* (providers?: unknown, flag = true) {
  const config = yield* Config.Test
  yield* config.setEntries([
    new Document({
      type: "document",
      info: decode({ experimental: { litellm: flag }, ...(providers ? { providers } : {}) }),
    }),
  ])
})

const install = Effect.fn(function* () {
  const plugin = yield* Plugin.Service
  yield* LiteLLMPlugin.effect(yield* PluginHost.make(plugin, "test"))
})

// Built-in provider plugins activate before config's, as they do in the app, so the first discovery can run before
// config has added its headers and env variables to the catalog.
const installWithConfig = Effect.fn(function* (requests: readonly unknown[]) {
  yield* install()
  yield* eventually(
    Effect.sync(() => requests.length),
    (count) => count > 0,
  )
  const plugin = yield* Plugin.Service
  yield* ConfigProviderPlugin.Plugin.effect(yield* PluginHost.make(plugin, "test"))
})

const connect = Effect.fn(function* (key: string, baseURL: string) {
  const credentials = yield* Credential.Service
  yield* credentials.create({
    integrationID,
    value: Credential.Key.make({ type: "key", key, metadata: { baseURL } }),
  })
})

const methodID = Integration.MethodID.make("browser")

// LiteLLM's browser sign-in as the proxy runs it once the user has signed in and approved the consent page.
const signInProxy = Effect.acquireRelease(
  Effect.sync(() => {
    const state = {
      discovery: true,
      teamInfo: true,
      expiresIn: 86_400,
      refusal: undefined as string | undefined,
      challenge: "",
      redirect: "",
      generation: 0,
      live: { access: "", refresh: "" },
      registrations: [] as unknown[],
      tokenRequests: [] as Record<string, string>[],
      refused: [] as string[],
      revoked: [] as Record<string, string>[],
      discoveries: [] as (string | null)[],
    }
    const issue = () => {
      state.generation++
      state.live = { access: `sk-cli-${state.generation}`, refresh: `llm_srefresh_${state.generation}` }
      return Response.json({
        access_token: state.live.access,
        token_type: "Bearer",
        expires_in: state.expiresIn,
        refresh_token: state.live.refresh,
        user_id: "alice@company.example",
        team_id: "team-payments",
      })
    }
    const invalid = (description: string) =>
      Response.json({ error: "invalid_grant", error_description: description }, { status: 400 })
    const server = Bun.serve({
      port: 0,
      fetch: async (request) => {
        const url = new URL(request.url)
        const origin = url.origin
        if (url.pathname === "/.well-known/litellm-cli-auth")
          return state.discovery
            ? Response.json({
                contract_version: 1,
                issuer: origin,
                authorization_endpoint: `${origin}/authorize`,
                token_endpoint: `${origin}/token`,
                registration_endpoint: `${origin}/register`,
                revocation_endpoint: `${origin}/revoke`,
                resource: origin,
                response_types_supported: ["code"],
                grant_types_supported: ["authorization_code", "refresh_token"],
                code_challenge_methods_supported: ["S256"],
                token_endpoint_auth_methods_supported: ["none"],
                revocation_endpoint_auth_methods_supported: ["none"],
              })
            : Response.json({ detail: "Not Found" }, { status: 404 })
        if (url.pathname === "/register") {
          const body = (await request.json()) as { readonly redirect_uris: readonly string[] }
          state.registrations.push(body)
          return Response.json(
            { client_id: "llm_dcrc_test", token_endpoint_auth_method: "none", redirect_uris: body.redirect_uris },
            { status: 201 },
          )
        }
        if (url.pathname === "/authorize") {
          state.challenge = url.searchParams.get("code_challenge") ?? ""
          state.redirect = url.searchParams.get("redirect_uri") ?? ""
          const back = new URL(state.redirect)
          back.searchParams.set("code", "llm_gcode_test")
          back.searchParams.set("state", url.searchParams.get("state") ?? "")
          return Response.redirect(back.toString(), 303)
        }
        if (url.pathname === "/token") {
          const form = Object.fromEntries(new URLSearchParams(await request.text()))
          state.tokenRequests.push(form)
          if (form.grant_type === "authorization_code") {
            const challenge = new Bun.CryptoHasher("sha256").update(form.code_verifier ?? "").digest("base64url")
            if (challenge !== state.challenge || form.redirect_uri !== state.redirect || form.resource !== origin)
              return invalid("PKCE verification failed")
            return issue()
          }
          if (state.refusal) return invalid(state.refusal)
          if (form.refresh_token !== state.live.refresh) {
            state.refused.push(form.refresh_token ?? "")
            return invalid("the refresh token was already used")
          }
          return issue()
        }
        if (url.pathname === "/revoke") {
          state.revoked.push(Object.fromEntries(new URLSearchParams(await request.text())))
          return Response.json({})
        }
        if (url.pathname === "/team/info") {
          if (!state.teamInfo || request.headers.get("authorization") !== `Bearer ${state.live.access}`)
            return Response.json({ error: { message: "Not allowed" } }, { status: 403 })
          return Response.json({
            team_id: url.searchParams.get("team_id"),
            team_info: { team_id: url.searchParams.get("team_id"), team_alias: "Payments" },
          })
        }
        if (url.pathname === "/v1/model/info") {
          const authorization = request.headers.get("authorization")
          state.discoveries.push(authorization)
          if (authorization !== `Bearer ${state.live.access}`) return Response.json(unauthorized, { status: 401 })
          return Response.json(captured.model_info)
        }
        return new Response(null, { status: 404 })
      },
    })
    return { state, server, origin: server.url.origin }
  }),
  ({ server }) => Effect.promise(() => server.stop(true)),
)

// The browser: it follows the proxy's redirect back to OpenCode's loopback callback.
const browserSignIn = Effect.fn(function* (answer?: Record<string, string>) {
  const integrations = yield* Integration.Service
  const attempt = yield* integrations.oauth.connect({ integrationID, methodID, ...(answer ? { answer } : {}) })
  const page = yield* Effect.promise(() => fetch(attempt.url, { headers: { Connection: "close" } }))
  return { attempt, page }
})

const attemptStatus = (attemptID: Integration.AttemptID) =>
  Effect.gen(function* () {
    const integrations = yield* Integration.Service
    return yield* eventually(
      integrations.oauth.status({ integrationID, attemptID }),
      (value) => value.status !== "pending",
    )
  })

// Moves the stored sign-in to within the five minutes before expiry in which OpenCode renews it.
const expireSoon = Effect.fn(function* () {
  const credentials = yield* Credential.Service
  const [stored] = yield* credentials.list(integrationID)
  if (stored?.value.type !== "oauth") throw new Error("Expected a sign-in")
  yield* credentials.update(stored.id, {
    value: Credential.OAuth.make({ ...stored.value, expires: (yield* Clock.currentTimeMillis) + 60_000 }),
  })
})

const modelIDs = Effect.gen(function* () {
  const models = yield* Model.Service
  return (yield* models.all())
    .filter((model) => model.providerID === providerID)
    .map((model): string => model.id)
    .toSorted()
})

const discoveredModel = (id: string) =>
  Effect.gen(function* () {
    const models = yield* Model.Service
    return yield* eventually(models.get(providerID, Model.ID.make(id)), (model) => model !== undefined)
  })

describe("LiteLLMPlugin", () => {
  it.effect("is registered", () =>
    Effect.sync(() => expect(ProviderPlugins.map((item) => item.id)).toContain("opencode.provider.litellm")),
  )

  it.effect("offers Sign in with LiteLLM first and asks for the proxy URL only when nothing sets it", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const litellm = yield* proxy
        const integrations = yield* Integration.Service
        const config = yield* Config.Test
        const bus = yield* Bus.Service
        const urlField = { type: "string", key: "baseURL", required: true }
        yield* configure()
        yield* install()

        expect(yield* integrations.get(integrationID)).toMatchObject({
          name: "LiteLLM",
          methods: [
            { id: "browser", type: "oauth", label: "Sign in with LiteLLM", form: [urlField] },
            { type: "key", label: "LiteLLM API key", form: [urlField] },
            { type: "env", names: ["LITELLM_API_KEY", "LITELLM_PROXY_API_KEY"] },
          ],
        })

        // Managed config that names the proxy leaves nothing to ask but the sign-in itself.
        yield* config.setEntries([
          new Document({
            type: "document",
            info: decode({
              experimental: { litellm: true },
              providers: { litellm: { settings: { baseURL: litellm.origin } } },
            }),
          }),
        ])
        yield* bus.publish(Event.Updated, {})
        const methods = yield* eventually(
          integrations.get(integrationID).pipe(Effect.map((integration) => integration?.methods ?? [])),
          (list) => list.every((method) => !("form" in method) || method.form === undefined),
        )
        expect(methods).toEqual([
          { id: methodID, type: "oauth", label: "Sign in with LiteLLM" },
          { type: "key", label: "LiteLLM API key" },
          { type: "env", names: ["LITELLM_API_KEY", "LITELLM_PROXY_API_KEY"] },
        ])
      }),
    ),
  )

  it.effect("discovers the connected key's chat models with their limits, capabilities and cost", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const litellm = yield* proxy
        const providers = yield* Provider.Service
        litellm.state.info = {
          status: 200,
          body: {
            data: [
              ...captured.model_info.data,
              { litellm_params: { model: "openai/nameless" } },
              { model_name: "bad-limit", model_info: { max_input_tokens: "lots" } },
            ],
          },
        }
        yield* configure()
        // Entered in /connect with `/v1` and a trailing slash, as LiteLLM's docs spell the OpenAI base URL.
        yield* connect("sk-virtual", `${litellm.origin}/v1/`)
        yield* install()

        const claude = yield* discoveredModel("claude-sonnet")
        expect(litellm.state.requests[0]).toEqual({ path: "/v1/model/info", authorization: "Bearer sk-virtual" })
        expect(yield* providers.get(providerID)).toMatchObject({
          name: "LiteLLM",
          integrationID,
          package: "@opencode/ai/providers/openai-compatible",
          activation: "enabled",
          settings: { baseURL: `${litellm.origin}/v1`, provider: "litellm" },
        })
        expect(claude).toMatchObject({
          modelID: "claude-sonnet",
          name: "claude-sonnet",
          capabilities: { tools: true, input: ["text", "image", "pdf"], output: ["text"] },
          limit: { context: 200_000, output: 64_000 },
          cost: [{ input: 3, output: 15, cache: { read: 0.3, write: 3.75 } }],
          compatibility: { cacheFormat: "anthropic" },
        })
        expect(claude?.variants.map((variant): string => variant.id)).toEqual(["low", "medium", "high"])
        // Two deployments share this name, so it gets the smaller of their limits.
        expect(yield* discoveredModel("stub-chat")).toMatchObject({
          capabilities: { tools: true, input: ["text"] },
          limit: { context: 32_768, output: 4_096 },
          // LiteLLM reports no cache prices here, so cached tokens are priced as input rather than as free.
          cost: [{ input: 1, output: 2, cache: { read: 1, write: 1 } }],
          variants: [],
        })
        expect(yield* discoveredModel("bare-custom")).toMatchObject({
          capabilities: { tools: false, input: ["text"], output: ["text"] },
          limit: { context: 200_000, output: 32_000 },
          cost: [],
        })
        expect(yield* modelIDs).toEqual(["bare-custom", "claude-sonnet", "stub-chat"])
      }),
    ),
  )

  it.effect("falls back to /v1/models when the key may not read model info", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const litellm = yield* proxy
        litellm.state.info = { status: 403, body: captured.forbidden }
        litellm.state.models = {
          status: 200,
          body: { ...captured.models, data: [...captured.models.data, { id: "text-embedding", mode: "embedding" }] },
        }
        yield* configure()
        yield* connect("sk-routes", litellm.origin)
        yield* install()

        expect(yield* discoveredModel("claude-sonnet")).toMatchObject({
          capabilities: { tools: false, input: ["text"] },
          limit: { context: 200_000, output: 64_000 },
          compatibility: { cacheFormat: "anthropic" },
        })
        expect(yield* modelIDs).toEqual(["claude-sonnet", "stub-chat"])
        expect(litellm.state.requests.map((request) => request.path)).toEqual(["/v1/model/info", "/v1/models"])
        expect(litellm.state.requests[1]?.authorization).toBe("Bearer sk-routes")
      }),
    ),
  )

  it.effect("keeps configured models over discovered ones and rediscovers when the config changes", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const litellm = yield* proxy
        const bus = yield* Bus.Service
        const models = yield* Model.Service
        const settings = (apiKey: string) => ({
          litellm: {
            settings: { baseURL: litellm.origin, apiKey },
            models: { "claude-sonnet": { name: "Pinned Sonnet", limit: { output: 1_000 } }, "hand-listed": {} },
          },
        })
        yield* configure(settings("sk-config"))
        yield* install()
        const plugin = yield* Plugin.Service
        yield* ConfigProviderPlugin.Plugin.effect(yield* PluginHost.make(plugin, "test"))

        expect(yield* discoveredModel("stub-chat")).toBeDefined()
        expect(litellm.state.requests[0]?.authorization).toBe("Bearer sk-config")
        expect(yield* models.get(providerID, Model.ID.make("claude-sonnet"))).toMatchObject({
          name: "Pinned Sonnet",
          capabilities: { tools: true },
          limit: { context: 200_000, output: 1_000 },
        })
        expect(yield* modelIDs).toEqual(["bare-custom", "claude-sonnet", "hand-listed", "stub-chat"])

        litellm.state.info = { status: 200, body: { data: [captured.model_info.data[0]] } }
        yield* configure(settings("sk-rotated"))
        yield* bus.publish(Event.Updated, {})
        yield* eventually(modelIDs, (ids) => !ids.includes("stub-chat"))
        expect(litellm.state.requests.at(-1)?.authorization).toBe("Bearer sk-rotated")
        expect(yield* modelIDs).toEqual(["claude-sonnet", "hand-listed"])
      }),
    ),
  )

  it.effect("keeps the last model list while the proxy is unavailable", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const litellm = yield* proxy
        yield* configure()
        yield* connect("sk-virtual", litellm.origin)
        yield* install()
        yield* discoveredModel("claude-sonnet")

        litellm.state.info = { status: 503, body: { error: "unavailable" } }
        const before = litellm.state.requests.length
        yield* TestClock.adjust("10 minutes")
        // The shared cache retries a 503 three times before keeping its last good value.
        yield* advance(() => litellm.state.requests.length - before >= 4)
        yield* drain
        expect(litellm.state.requests.slice(before).every((request) => request.path === "/v1/model/info")).toBe(true)
        expect(yield* modelIDs).toEqual(["bare-custom", "claude-sonnet", "stub-chat"])
      }),
    ),
  )

  it.effect("connects from LiteLLM's environment variables", () =>
    Effect.gen(function* () {
      const litellm = yield* proxy
      yield* withEnv({ ...unset, LITELLM_BASE_URL: `${litellm.origin}/v1`, LITELLM_PROXY_API_KEY: "sk-env" }, () =>
        Effect.gen(function* () {
          const integrations = yield* Integration.Service
          yield* configure()
          yield* install()

          expect(yield* discoveredModel("claude-sonnet")).toBeDefined()
          expect(litellm.state.requests[0]).toEqual({ path: "/v1/model/info", authorization: "Bearer sk-env" })
          expect((yield* integrations.get(integrationID))?.methods.slice(0, 2)).toEqual([
            { id: methodID, type: "oauth", label: "Sign in with LiteLLM" },
            { type: "key", label: "LiteLLM API key" },
          ])
        }),
      )
    }),
  )

  it.effect("sends the provider's configured headers to discovery", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const litellm = yield* proxy
        litellm.state.requireKey = true
        yield* configure({
          litellm: {
            settings: { baseURL: litellm.origin },
            headers: { "x-litellm-api-key": "Bearer sk-header", "X-Tenant": "engineering" },
          },
        })
        yield* installWithConfig(litellm.state.requests)

        expect(yield* discoveredModel("claude-sonnet")).toBeDefined()
        const sent = litellm.state.headers.at(-1)
        expect(sent?.get("x-litellm-api-key")).toBe("Bearer sk-header")
        expect(sent?.get("x-tenant")).toBe("engineering")
      }),
    ),
  )

  it.effect("uses a key from the provider's configured env variables", () =>
    withEnv({ ...unset, CORP_LITELLM_KEY: "sk-corp" }, () =>
      Effect.gen(function* () {
        const litellm = yield* proxy
        litellm.state.requireKey = true
        yield* configure({ litellm: { env: ["CORP_LITELLM_KEY"], settings: { baseURL: litellm.origin } } })
        yield* installWithConfig(litellm.state.requests)

        expect(yield* discoveredModel("claude-sonnet")).toBeDefined()
        expect(litellm.state.requests.at(-1)).toEqual({ path: "/v1/model/info", authorization: "Bearer sk-corp" })
      }),
    ),
  )

  it.live("signs in through the browser and discovers with the sign-in's token", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const litellm = yield* signInProxy
        const credentials = yield* Credential.Service
        yield* configure({ litellm: { settings: { baseURL: litellm.origin } } })
        yield* install()

        const { attempt, page } = yield* browserSignIn()
        expect(page.status).toBe(200)
        expect(yield* attemptStatus(attempt.attemptID)).toMatchObject({ status: "complete" })
        const authorize = new URL(attempt.url)
        const redirect = authorize.searchParams.get("redirect_uri") ?? ""
        expect(new URL(redirect)).toMatchObject({ hostname: "127.0.0.1", pathname: "/callback" })
        expect(litellm.state.registrations).toEqual([
          {
            client_name: "opencode",
            redirect_uris: [redirect],
            grant_types: ["authorization_code", "refresh_token"],
            response_types: ["code"],
            token_endpoint_auth_method: "none",
          },
        ])
        expect(Object.fromEntries(authorize.searchParams)).toMatchObject({
          response_type: "code",
          client_id: "llm_dcrc_test",
          code_challenge_method: "S256",
          resource: litellm.origin,
        })
        expect(litellm.state.tokenRequests[0]).toMatchObject({
          grant_type: "authorization_code",
          code: "llm_gcode_test",
          redirect_uri: redirect,
          client_id: "llm_dcrc_test",
          resource: litellm.origin,
        })
        const [stored] = yield* credentials.list(integrationID)
        expect(stored).toMatchObject({
          label: "alice@company.example · Payments",
          value: {
            type: "oauth",
            methodID: "browser",
            access: "sk-cli-1",
            refresh: "llm_srefresh_1",
            metadata: {
              baseURL: litellm.origin,
              clientID: "llm_dcrc_test",
              tokenEndpoint: `${litellm.origin}/token`,
              revocationEndpoint: `${litellm.origin}/revoke`,
              resource: litellm.origin,
              userID: "alice@company.example",
              teamID: "team-payments",
              teamName: "Payments",
            },
          },
        })
        expect(yield* discoveredModel("claude-sonnet")).toBeDefined()
        expect(litellm.state.discoveries.at(-1)).toBe("Bearer sk-cli-1")
      }),
    ),
  )

  it.live("signs in to the proxy URL entered in /connect", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const litellm = yield* signInProxy
        const credentials = yield* Credential.Service
        // A proxy that won't describe the team still names it by its ID.
        litellm.state.teamInfo = false
        yield* configure()
        yield* install()

        const { attempt } = yield* browserSignIn({ baseURL: `${litellm.origin}/v1` })
        expect(yield* attemptStatus(attempt.attemptID)).toMatchObject({ status: "complete" })
        const [stored] = yield* credentials.list(integrationID)
        expect(stored?.label).toBe("alice@company.example · team-payments")
        expect(stored?.value.metadata).toMatchObject({ baseURL: litellm.origin })
        expect(yield* discoveredModel("claude-sonnet")).toBeDefined()
      }),
    ),
  )

  it.live("renews the sign-in once before it expires and keeps the rotated refresh token", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const litellm = yield* signInProxy
        const credentials = yield* Credential.Service
        const integrations = yield* Integration.Service
        yield* configure({ litellm: { settings: { baseURL: litellm.origin } } })
        yield* install()
        const { attempt } = yield* browserSignIn()
        yield* attemptStatus(attempt.attemptID)
        yield* expireSoon()

        // Two callers at once, as a chat request and discovery can be: LiteLLM refuses a reused refresh token, so only
        // one renewal may reach it.
        const connection = yield* integrations.connection.active(integrationID)
        if (!connection) throw new Error("Expected a connection")
        const renewed = yield* Effect.all(
          [integrations.connection.resolve(connection), integrations.connection.resolve(connection)],
          { concurrency: "unbounded" },
        )
        expect(renewed.map((value) => (value?.type === "oauth" ? value.access : undefined))).toEqual([
          "sk-cli-2",
          "sk-cli-2",
        ])
        expect(litellm.state.tokenRequests.filter((form) => form.grant_type === "refresh_token")).toEqual([
          {
            grant_type: "refresh_token",
            refresh_token: "llm_srefresh_1",
            client_id: "llm_dcrc_test",
            resource: litellm.origin,
          },
        ])
        expect(litellm.state.refused).toEqual([])
        expect((yield* credentials.list(integrationID))[0]?.value).toMatchObject({
          access: "sk-cli-2",
          refresh: "llm_srefresh_2",
          metadata: { clientID: "llm_dcrc_test", teamID: "team-payments" },
        })
      }),
    ),
  )

  it.effect("asks to sign in again when LiteLLM refuses the renewal, keeping the models it had", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const litellm = yield* signInProxy
        const integrations = yield* Integration.Service
        yield* configure({ litellm: { settings: { baseURL: litellm.origin } } })
        yield* install()
        const { attempt } = yield* browserSignIn()
        yield* attemptStatus(attempt.attemptID)
        yield* discoveredModel("claude-sonnet")

        litellm.state.refusal = "the user is no longer a member of the team this grant was issued for"
        yield* expireSoon()
        // The next background refresh of the model list is the first to need the renewed token.
        yield* TestClock.adjust("10 minutes")
        const connection = yield* eventually(
          integrations.get(integrationID).pipe(Effect.map((integration) => integration?.connections[0])),
          (value) => value?.status !== undefined,
        )
        expect(connection?.status).toEqual({
          status: "needs_auth",
          message:
            "LiteLLM refused to renew your sign-in (the user is no longer a member of the team this grant was issued for). Sign in with LiteLLM again.",
        })
        expect(yield* modelIDs).toEqual(["bare-custom", "claude-sonnet", "stub-chat"])
      }),
    ),
  )

  it.live("tells the user to connect with a key when the proxy predates browser sign-in", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const litellm = yield* signInProxy
        const integrations = yield* Integration.Service
        litellm.state.discovery = false
        yield* configure({ litellm: { settings: { baseURL: litellm.origin } } })
        yield* install()

        const error = yield* integrations.oauth.connect({ integrationID, methodID }).pipe(Effect.flip)
        expect(error.message).toBe(
          "This LiteLLM proxy doesn't offer browser sign-in, which needs LiteLLM v1.99.0 or later. Connect with a LiteLLM API key instead.",
        )
        expect(litellm.state.registrations).toEqual([])
      }),
    ),
  )

  it.live("revokes the refresh token when the sign-in is removed", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const litellm = yield* signInProxy
        const credentials = yield* Credential.Service
        const integrations = yield* Integration.Service
        yield* configure({ litellm: { settings: { baseURL: litellm.origin } } })
        yield* install()
        const { attempt } = yield* browserSignIn()
        yield* attemptStatus(attempt.attemptID)

        const [stored] = yield* credentials.list(integrationID)
        if (!stored) throw new Error("Expected a credential")
        yield* integrations.connection.remove(stored.id)
        expect(litellm.state.revoked).toEqual([
          { token: "llm_srefresh_1", token_type_hint: "refresh_token", client_id: "llm_dcrc_test" },
        ])
        expect(yield* credentials.list(integrationID)).toEqual([])
      }),
    ),
  )

  it.live("says so when the proxy can't be reached for sign-in", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const integrations = yield* Integration.Service
        const closed = Bun.serve({ port: 0, fetch: () => new Response() })
        const origin = closed.url.origin
        yield* Effect.promise(() => closed.stop(true))
        yield* configure({ litellm: { settings: { baseURL: origin } } })
        yield* install()

        const error = yield* integrations.oauth.connect({ integrationID, methodID }).pipe(Effect.flip)
        expect(error.message).toBe(`Couldn't reach the LiteLLM proxy at ${origin}. Check its URL and try again.`)
      }),
    ),
  )

  it.effect("leaves a hand-written litellm provider alone while its flag is off", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const litellm = yield* proxy
        const integrations = yield* Integration.Service
        yield* configure(
          {
            litellm: {
              package: "@opencode/ai/providers/openai-compatible",
              settings: { baseURL: litellm.origin, apiKey: "sk-config" },
              models: { "hand-listed": {} },
            },
          },
          false,
        )
        yield* install()
        yield* drain
        expect(yield* integrations.get(integrationID)).toBeUndefined()

        const plugin = yield* Plugin.Service
        yield* ConfigProviderPlugin.Plugin.effect(yield* PluginHost.make(plugin, "test"))
        yield* drain
        expect(yield* integrations.get(integrationID)).toMatchObject({
          methods: [{ type: "key", label: "Manually enter API Key" }],
        })
        expect(yield* modelIDs).toEqual(["hand-listed"])
        expect(yield* integrations.oauth.connect({ integrationID, methodID }).pipe(Effect.exit)).toMatchObject({
          _tag: "Failure",
        })
        expect(litellm.state.requests).toEqual([])
      }),
    ),
  )
})
