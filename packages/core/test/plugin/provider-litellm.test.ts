import { Bus } from "@opencode/core/bus"
import { Config } from "@opencode/core/config"
import { ConfigIdentityPlugin } from "@opencode/core/config/plugin/identity"
import { ConfigProviderPlugin } from "@opencode/core/config/plugin/provider"
import { Credential } from "@opencode/core/credential"
import { Identity } from "@opencode/core/identity"
import { Integration } from "@opencode/core/integration"
import { Model } from "@opencode/core/model"
import { Plugin } from "@opencode/core/plugin"
import { PluginHost } from "@opencode/core/plugin/host"
import { LiteLLMPlugin } from "@opencode/core/plugin/provider/litellm"
import { Provider } from "@opencode/core/provider"
import { WebSearch } from "@opencode/core/websearch"
import { Document, Event, Info } from "@opencode/schema/config"
import { describe, expect } from "bun:test"
import { Clock, Effect, Schema } from "effect"
import { HttpClientError } from "effect/http"
import { TestClock } from "effect/testing"
import captured from "../fixture/litellm.json"
import { withEnv } from "../fixture/env"
import { eventually } from "../lib/eventually"
import { testEffect } from "../lib/effect"
import { PluginTestLayer } from "./fixture"

const it = testEffect(PluginTestLayer)
const providerID = Provider.ID.make("litellm")
const integrationID = Integration.ID.make("litellm")
const methodID = Integration.MethodID.make("browser")
const decode = Schema.decodeUnknownSync(Info)
const unset = {
  LITELLM_API_KEY: undefined,
  LITELLM_PROXY_API_KEY: undefined,
  LITELLM_BASE_URL: undefined,
  LITELLM_PROXY_URL: undefined,
  LITELLM_SEARCH_TOOL: undefined,
}

// A LiteLLM proxy with a master key: model routes answer 401 without a key it issued. The sign-in endpoints answer as
// the proxy does once the user has signed in and approved the consent page.
const proxy = Effect.acquireRelease(
  Effect.sync(() => {
    const state = {
      info: captured.model_info as unknown,
      infoStatus: 200,
      searchResponse: { results: [] } as unknown,
      searchStatus: 200,
      refusal: undefined as string | undefined,
      challenge: "",
      redirect: "",
      generation: 0,
      live: { access: "", refresh: "" },
      requests: [] as { readonly path: string; readonly headers: Headers }[],
      searchRequests: [] as { readonly path: string; readonly headers: Headers; readonly body: unknown }[],
      refreshes: [] as Record<string, string>[],
      revoked: [] as Record<string, string>[],
    }
    const issue = () => {
      state.generation++
      state.live = { access: `sk-cli-${state.generation}`, refresh: `llm_srefresh_${state.generation}` }
      return Response.json({
        access_token: state.live.access,
        token_type: "Bearer",
        expires_in: 86_400,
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
        const authorized = ["Bearer sk-key", "Bearer corp-token", `Bearer ${state.live.access}`].includes(
          request.headers.get("authorization") ?? "",
        )
        state.requests.push({ path: url.pathname, headers: request.headers })
        if (url.pathname === "/.well-known/litellm-cli-auth")
          return Response.json({
            contract_version: 1,
            issuer: origin,
            authorization_endpoint: `${origin}/authorize`,
            token_endpoint: `${origin}/token`,
            registration_endpoint: `${origin}/register`,
            revocation_endpoint: `${origin}/revoke`,
            resource: origin,
            code_challenge_methods_supported: ["S256"],
          })
        if (url.pathname === "/register")
          return Response.json({ client_id: "llm_dcrc_test", token_endpoint_auth_method: "none" }, { status: 201 })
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
          if (form.grant_type === "authorization_code") {
            const challenge = new Bun.CryptoHasher("sha256").update(form.code_verifier ?? "").digest("base64url")
            if (challenge !== state.challenge || form.redirect_uri !== state.redirect || form.resource !== origin)
              return invalid("PKCE verification failed")
            return issue()
          }
          state.refreshes.push(form)
          if (state.refusal) return invalid(state.refusal)
          if (form.refresh_token !== state.live.refresh) return invalid("the refresh token was already used")
          return issue()
        }
        if (url.pathname === "/revoke") {
          state.revoked.push(Object.fromEntries(new URLSearchParams(await request.text())))
          return Response.json({})
        }
        if (!authorized) return Response.json({ error: { message: "No api key passed in." } }, { status: 401 })
        if (url.pathname === "/team/info") return Response.json({ team_info: { team_alias: "Payments" } })
        if (url.pathname === "/v1/model/info") return Response.json(state.info, { status: state.infoStatus })
        if (url.pathname === "/v1/models") return Response.json(captured.models)
        if (request.method === "POST" && url.pathname.startsWith("/v1/search/")) {
          state.searchRequests.push({ path: url.pathname, headers: request.headers, body: await request.json() })
          return Response.json(state.searchResponse, { status: state.searchStatus })
        }
        return new Response(null, { status: 404 })
      },
    })
    return { state, server, origin: server.url.origin }
  }),
  ({ server }) => Effect.promise(() => server.stop(true)),
)

const configure = Effect.fn(function* (providers?: unknown) {
  const config = yield* Config.Test
  yield* config.setEntries([
    new Document({
      type: "document",
      info: decode(providers ? { providers } : {}),
    }),
  ])
})

const install = Effect.fn(function* () {
  const plugin = yield* Plugin.Service
  yield* LiteLLMPlugin.effect(yield* PluginHost.make(plugin, "test"))
})

// Config's plugin activates after the built-in provider plugins, as it does in the app.
const installConfig = Effect.fn(function* () {
  const plugin = yield* Plugin.Service
  yield* ConfigProviderPlugin.Plugin.effect(yield* PluginHost.make(plugin, "test"))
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

// The browser: it follows the proxy's redirect back to OpenCode's loopback callback.
const signIn = Effect.gen(function* () {
  const integrations = yield* Integration.Service
  const attempt = yield* integrations.oauth.connect({ integrationID, methodID })
  yield* Effect.promise(() => fetch(attempt.url, { headers: { Connection: "close" } }))
  return yield* eventually(
    integrations.oauth.status({ integrationID, attemptID: attempt.attemptID }),
    (value) => value.status !== "pending",
  )
})

// Moves the stored sign-in to within the five minutes before expiry in which OpenCode renews it.
const expireSoon = Effect.gen(function* () {
  const credentials = yield* Credential.Service
  const [stored] = yield* credentials.list(integrationID)
  if (stored?.value.type !== "oauth") throw new Error("Expected a sign-in")
  yield* credentials.update(stored.id, {
    value: Credential.OAuth.make({ ...stored.value, expires: (yield* Clock.currentTimeMillis) + 60_000 }),
  })
})

describe("LiteLLMPlugin", () => {
  // Discovery can't reach the gateway, as for one that is down or a proxy before its sign-in, so the provider has no
  // name of its own yet.
  it.effect("names the provider config lists after its integration before discovery succeeds", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const providers = yield* Provider.Service
        yield* configure({ litellm: { settings: { baseURL: "http://127.0.0.1:9" } } })
        yield* install()
        yield* installConfig()
        expect((yield* providers.available()).find((provider) => provider.id === providerID)?.name).toBe("LiteLLM")
      }),
    ),
  )

  it.effect("discovers the key's chat models with their limits, capabilities and cost", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const litellm = yield* proxy
        const providers = yield* Provider.Service
        const credentials = yield* Credential.Service
        litellm.state.info = {
          data: [
            ...captured.model_info.data,
            { litellm_params: { model: "openai/nameless" } },
            { model_name: "bad-limit", model_info: { max_input_tokens: "lots" } },
          ],
        }
        yield* configure()
        // Entered in /connect with `/v1` and a trailing slash, as LiteLLM's docs spell the OpenAI base URL.
        yield* credentials.create({
          integrationID,
          value: Credential.Key.make({ type: "key", key: "sk-key", metadata: { baseURL: `${litellm.origin}/v1/` } }),
        })
        yield* install()

        const claude = yield* discoveredModel("claude-sonnet")
        expect(litellm.state.requests[0]?.path).toBe("/v1/model/info")
        expect(yield* providers.get(providerID)).toMatchObject({
          name: "LiteLLM",
          package: "@opencode/ai/providers/openai-compatible",
          activation: "enabled",
          settings: { baseURL: `${litellm.origin}/v1`, provider: "litellm" },
        })
        expect(claude).toMatchObject({
          capabilities: { tools: true, input: ["text", "image", "pdf"], output: ["text"] },
          limit: { context: 200_000, output: 64_000 },
          cost: [{ input: 3, output: 15, cache: { read: 0.3, write: 3.75 } }],
          compatibility: { cacheFormat: "anthropic" },
        })
        expect(claude?.variants.map((variant): string => variant.id)).toEqual(["low", "medium", "high"])
        // Two deployments share this name, so it gets the smaller of their limits. Without cache prices, cached tokens
        // are priced as input rather than as free.
        expect(yield* discoveredModel("stub-chat")).toMatchObject({
          capabilities: { tools: true, input: ["text"] },
          limit: { context: 32_768, output: 4_096 },
          cost: [{ input: 1, output: 2, cache: { read: 1, write: 1 } }],
        })
        expect(yield* discoveredModel("bare-custom")).toMatchObject({
          capabilities: { tools: false, input: ["text"] },
          limit: { context: 200_000, output: 32_000 },
          cost: [],
        })
        // Embedding, transcription and malformed entries are left out.
        expect(yield* modelIDs).toEqual(["bare-custom", "claude-sonnet", "stub-chat"])
      }),
    ),
  )

  it.effect("falls back to /v1/models when the model info isn't LiteLLM's", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const litellm = yield* proxy
        // A gateway in front of the proxy answers every path with a plain model list.
        litellm.state.info = captured.models
        yield* configure({ litellm: { settings: { baseURL: litellm.origin, apiKey: "sk-key" } } })
        yield* install()

        expect(yield* discoveredModel("claude-sonnet")).toMatchObject({
          capabilities: { tools: false, input: ["text"] },
          limit: { context: 200_000, output: 64_000 },
        })
        expect(yield* modelIDs).toEqual(["claude-sonnet", "stub-chat"])
      }),
    ),
  )

  it.effect("keeps a hand-written model's capabilities when the key can't read model info", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const litellm = yield* proxy
        const models = yield* Model.Service
        // What LiteLLM answers a key limited to inference routes.
        litellm.state.infoStatus = 401
        litellm.state.info = { error: { message: "key not allowed to access route" } }
        yield* configure({
          litellm: {
            package: "@opencode/ai/providers/openai-compatible",
            settings: { baseURL: litellm.origin, apiKey: "sk-key" },
            models: { "claude-sonnet": {} },
          },
        })
        yield* install()
        yield* installConfig()

        expect(yield* discoveredModel("stub-chat")).toMatchObject({ capabilities: { tools: false, input: ["text"] } })
        expect((yield* models.get(providerID, Model.ID.make("claude-sonnet")))?.capabilities).toEqual(
          Model.Capabilities.default(),
        )
      }),
    ),
  )

  it.effect("discovers with LiteLLM's environment variables from the first request", () =>
    withEnv({ ...unset, LITELLM_BASE_URL: "", LITELLM_PROXY_API_KEY: "sk-key" }, () =>
      Effect.gen(function* () {
        const litellm = yield* proxy
        const providers = yield* Provider.Service
        process.env.LITELLM_BASE_URL = `${litellm.origin}/v1`
        yield* configure()
        yield* install()

        expect(yield* discoveredModel("claude-sonnet")).toBeDefined()
        expect(litellm.state.requests[0]?.headers.get("authorization")).toBe("Bearer sk-key")
        expect((yield* providers.get(providerID))?.settings?.baseURL).toBe(`${litellm.origin}/v1`)
      }),
    ),
  )

  it.effect("authenticates the first discovery from config, before config's plugin applies it", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const litellm = yield* proxy
        yield* configure({
          litellm: {
            settings: { baseURL: litellm.origin, apiKey: "sk-key" },
            headers: { "X-Tenant": "engineering" },
          },
        })
        yield* install()

        expect(yield* discoveredModel("claude-sonnet")).toBeDefined()
        expect(litellm.state.requests[0]?.headers.get("authorization")).toBe("Bearer sk-key")
        expect(litellm.state.requests[0]?.headers.get("x-tenant")).toBe("engineering")
      }),
    ),
  )

  it.live("authenticates discovery with the identity the provider names, as chat does", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const litellm = yield* proxy
        const config = yield* Config.Test
        const credentials = yield* Credential.Service
        yield* config.setEntries([
          new Document({
            type: "document",
            info: decode({
              identities: {
                corp: {
                  type: "command",
                  name: "Corp SSO",
                  command: [process.execPath, "-e", "process.stdout.write('corp-token')"],
                },
              },
              providers: {
                litellm: {
                  identity: "corp",
                  settings: { baseURL: litellm.origin },
                  headers: { "X-Tenant": "{identity:corp}" },
                },
              },
            }),
          }),
        ])
        // Chat ignores a saved key once the provider names an identity, so discovery must too.
        yield* credentials.create({ integrationID, value: Credential.Key.make({ type: "key", key: "sk-key" }) })
        yield* install()

        expect(yield* discoveredModel("claude-sonnet")).toBeDefined()
        expect(litellm.state.requests[0]?.headers.get("authorization")).toBe("Bearer corp-token")
        expect(litellm.state.requests[0]?.headers.get("x-tenant")).toBe("corp-token")
      }),
    ),
  )

  it.live("drops the models when the provider's identity is signed out, until it signs in again", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const litellm = yield* proxy
        const config = yield* Config.Test
        const credentials = yield* Credential.Service
        const integrations = yield* Integration.Service
        const plugin = yield* Plugin.Service
        const identity = { issuer: "https://sso.corp.test", client_id: "opencode" }
        yield* config.setEntries([
          new Document({
            type: "document",
            info: decode({
              identities: { corp: { type: "oidc", name: "Corp SSO", ...identity } },
              providers: {
                litellm: {
                  identity: "corp",
                  settings: { baseURL: litellm.origin },
                  models: { "team-model": { name: "Team model" } },
                },
              },
            }),
          }),
        ])
        const signedIn = credentials.create({
          integrationID: Identity.integrationID("corp"),
          value: Credential.OAuth.make({
            type: "oauth",
            methodID: Identity.METHOD,
            access: "corp-token",
            refresh: "corp-refresh",
            expires: Date.now() + 3_600_000,
            metadata: identity,
          }),
        })
        const stored = yield* signedIn
        yield* ConfigIdentityPlugin.Plugin.effect(yield* PluginHost.make(plugin, "test"))
        yield* install()
        yield* installConfig()
        expect(yield* discoveredModel("claude-sonnet")).toBeDefined()

        // Only the discovered models go; the one written in config stays.
        yield* integrations.connection.remove(stored.id)
        expect(yield* eventually(modelIDs, (ids) => ids.length === 1)).toEqual(["team-model"])

        yield* signedIn
        expect(yield* discoveredModel("claude-sonnet")).toBeDefined()
      }),
    ),
  )

  it.effect("keeps configured models over discovered ones", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const litellm = yield* proxy
        const models = yield* Model.Service
        yield* configure({
          litellm: {
            settings: { baseURL: litellm.origin, apiKey: "sk-key" },
            models: { "claude-sonnet": { name: "Pinned Sonnet", limit: { output: 1_000 } }, "hand-listed": {} },
          },
        })
        yield* install()
        yield* installConfig()

        yield* discoveredModel("stub-chat")
        expect(yield* models.get(providerID, Model.ID.make("claude-sonnet"))).toMatchObject({
          name: "Pinned Sonnet",
          capabilities: { tools: true },
          limit: { context: 200_000, output: 1_000 },
        })
        expect(yield* modelIDs).toEqual(["bare-custom", "claude-sonnet", "hand-listed", "stub-chat"])
      }),
    ),
  )

  it.live("signs in through the browser, renews once and revokes when removed", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const litellm = yield* proxy
        const credentials = yield* Credential.Service
        const integrations = yield* Integration.Service
        yield* configure({ litellm: { settings: { baseURL: litellm.origin } } })
        yield* install()

        expect((yield* integrations.get(integrationID))?.methods[0]).toEqual({
          id: methodID,
          type: "oauth",
          label: "Sign in with LiteLLM",
        })
        expect(yield* signIn).toMatchObject({ status: "complete" })
        expect((yield* credentials.list(integrationID))[0]).toMatchObject({
          label: "alice@company.example · Payments",
          value: {
            access: "sk-cli-1",
            metadata: { clientID: "llm_dcrc_test", teamID: "team-payments", teamName: "Payments" },
          },
        })
        expect(yield* discoveredModel("claude-sonnet")).toBeDefined()

        // A chat request and discovery can renew at once, and LiteLLM refuses a reused refresh token, so only one
        // renewal may reach it.
        yield* expireSoon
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
        expect(litellm.state.refreshes).toEqual([
          {
            grant_type: "refresh_token",
            refresh_token: "llm_srefresh_1",
            client_id: "llm_dcrc_test",
            resource: litellm.origin,
          },
        ])

        const [stored] = yield* credentials.list(integrationID)
        if (!stored) throw new Error("Expected a credential")
        yield* integrations.connection.remove(stored.id)
        expect(litellm.state.revoked).toEqual([
          { token: "llm_srefresh_2", token_type_hint: "refresh_token", client_id: "llm_dcrc_test" },
        ])
        expect(yield* eventually(modelIDs, (ids) => ids.length === 0)).toEqual([])

        yield* signIn
        expect(yield* discoveredModel("claude-sonnet")).toBeDefined()
      }),
    ),
  )

  it.effect("asks to sign in again when LiteLLM refuses the renewal, keeping the models it had", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const litellm = yield* proxy
        const integrations = yield* Integration.Service
        yield* configure({ litellm: { settings: { baseURL: litellm.origin } } })
        yield* install()
        yield* signIn
        yield* discoveredModel("claude-sonnet")

        litellm.state.refusal = "the user is no longer a member of the team this grant was issued for"
        yield* expireSoon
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

  it.effect("does not register a web search provider when searchTool is unset", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const litellm = yield* proxy
        const websearch = yield* WebSearch.Service
        yield* configure({ litellm: { settings: { baseURL: litellm.origin, apiKey: "sk-key" } } })
        yield* install()

        expect(yield* websearch.providers()).toEqual([])
      }),
    ),
  )

  it.effect("registers web search from settings.searchTool or LITELLM_SEARCH_TOOL without setting it as default", () =>
    withEnv({ ...unset, LITELLM_SEARCH_TOOL: "  env-search  " }, () =>
      Effect.gen(function* () {
        const litellm = yield* proxy
        const websearch = yield* WebSearch.Service
        yield* configure({ litellm: { settings: { baseURL: litellm.origin, apiKey: "sk-key" } } })
        yield* install()

        expect(yield* websearch.providers()).toEqual([{ id: WebSearch.ID.make("litellm"), name: "LiteLLM" }])
        expect(yield* websearch.default()).toBeUndefined()

        yield* websearch.query({ query: "env tool check", providerID: WebSearch.ID.make("litellm") })
        expect(litellm.state.searchRequests[0]?.path).toBe("/v1/search/env-search")
      }),
    ),
  )

  it.effect("queries POST /v1/search/<encodedTool> with auth, custom headers, and maps results", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const litellm = yield* proxy
        const websearch = yield* WebSearch.Service
        litellm.state.searchResponse = {
          results: [
            {
              url: "https://example.com/1",
              title: "First Result",
              snippet: "Relevant snippet",
              date: "2026-03-01T12:00:00.000Z",
              last_updated: "2026-03-02T00:00:00.000Z",
            },
            {
              url: "https://example.com/2",
              title: "",
              snippet: null,
              date: null,
              last_updated: "2026-03-05T00:00:00.000Z",
            },
            {
              url: "https://example.com/3",
              title: null,
              snippet: "Fallback only",
              date: "not-a-date",
            },
          ],
        }
        yield* configure({
          litellm: {
            headers: { "x-team": "platform" },
            settings: { baseURL: `${litellm.origin}/v1/`, apiKey: "sk-key", searchTool: "team/web search" },
          },
        })
        yield* install()
        yield* installConfig()

        const response = yield* websearch.query({
          query: "opencode litellm",
          providerID: WebSearch.ID.make("litellm"),
        })

        expect(litellm.state.searchRequests).toHaveLength(1)
        const req = litellm.state.searchRequests[0]
        expect(req?.path).toBe("/v1/search/team%2Fweb%20search")
        expect(req?.body).toEqual({ query: "opencode litellm", max_results: 8 })
        expect(req?.headers.get("authorization")).toBe("Bearer sk-key")
        expect(req?.headers.get("x-team")).toBe("platform")
        expect(req?.headers.get("accept")).toContain("application/json")

        expect(response.providerID).toBe(WebSearch.ID.make("litellm"))
        expect(response.results).toEqual([
          {
            url: "https://example.com/1",
            title: "First Result",
            content: "Relevant snippet",
            time: { published: Date.parse("2026-03-01T12:00:00.000Z") },
          },
          {
            url: "https://example.com/2",
            time: { published: Date.parse("2026-03-05T00:00:00.000Z") },
          },
          {
            url: "https://example.com/3",
            content: "Fallback only",
            time: {},
          },
        ])
      }),
    ),
  )

  it.effect("propagates HTTP 429 errors from LiteLLM web search", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const litellm = yield* proxy
        const websearch = yield* WebSearch.Service
        litellm.state.searchStatus = 429
        litellm.state.searchResponse = { error: { message: "Rate limit exceeded" } }
        yield* configure({
          litellm: { settings: { baseURL: litellm.origin, apiKey: "sk-key", searchTool: "perplexity" } },
        })
        yield* install()

        const error = yield* websearch
          .query({ query: "rate limited", providerID: WebSearch.ID.make("litellm") })
          .pipe(Effect.flip)
        expect(error).toBeInstanceOf(WebSearch.RequestError)
        if (!(error instanceof WebSearch.RequestError)) return
        expect(HttpClientError.isHttpClientError(error.cause)).toBe(true)
        if (HttpClientError.isHttpClientError(error.cause)) {
          expect(error.cause.response?.status).toBe(429)
        }
      }),
    ),
  )

  it.effect("registers and unregisters web search when searchTool changes in config", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const litellm = yield* proxy
        const bus = yield* Bus.Service
        const websearch = yield* WebSearch.Service
        yield* configure({ litellm: { settings: { baseURL: litellm.origin, apiKey: "sk-key" } } })
        yield* install()
        expect(yield* websearch.providers()).toEqual([])

        yield* configure({
          litellm: { settings: { baseURL: litellm.origin, apiKey: "sk-key", searchTool: "tavily-proxy" } },
        })
        yield* bus.publish(Event.Updated, {})
        expect(
          yield* eventually(websearch.providers(), (list) => list.some((item) => item.id === "litellm")),
        ).toEqual([{ id: WebSearch.ID.make("litellm"), name: "LiteLLM" }])

        yield* configure({ litellm: { settings: { baseURL: litellm.origin, apiKey: "sk-key" } } })
        yield* bus.publish(Event.Updated, {})
        expect(yield* eventually(websearch.providers(), (list) => list.length === 0)).toEqual([])
      }),
    ),
  )
})
