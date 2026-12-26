import { AI } from "@opencode/ai/effect"
import { Bus } from "@opencode/core/bus"
import { Config } from "@opencode/core/config"
import { ConfigIdentityPlugin } from "@opencode/core/config/plugin/identity"
import { ConfigProviderPlugin } from "@opencode/core/config/plugin/provider"
import { Credential } from "@opencode/core/credential"
import { AIHttpClient } from "@opencode/core/effect/app-node-platform"
import { Identity } from "@opencode/core/identity"
import { Integration } from "@opencode/core/integration"
import { Model } from "@opencode/core/model"
import { Plugin } from "@opencode/core/plugin"
import { PluginHost } from "@opencode/core/plugin/host"
import { acceptsLiteLLMToken } from "@opencode/core/oauth/litellm"
import { LiteLLMPlugin } from "@opencode/core/plugin/provider/litellm"
import { Provider } from "@opencode/core/provider"
import { Document, Event, Info } from "@opencode/schema/config"
import { Money } from "@opencode/schema/money"
import { describe, expect, test } from "bun:test"
import { Clock, Effect, Schema } from "effect"
import { HttpClient, HttpClientResponse } from "effect/http"
import { TestClock } from "effect/testing"
import captured from "../fixture/litellm.json"
import { withEnv } from "../fixture/env"
import { eventually } from "../lib/eventually"
import { testEffect } from "../lib/effect"
import { chatHeaders, chatRequest, identityHeaders, pick } from "./chat-request"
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
}

// A LiteLLM proxy with a master key: model routes answer 401 without a key it issued. The sign-in endpoints answer as
// the proxy does once the user has signed in and approved the consent page.
const proxy = Effect.acquireRelease(
  Effect.sync(() => {
    const state = {
      info: captured.model_info as unknown,
      models: captured.models as unknown,
      infoStatus: 200,
      keys: ["sk-key", "corp-token"],
      refusal: undefined as string | undefined,
      challenge: "",
      redirect: "",
      generation: 0,
      live: { access: "", refresh: "" },
      requests: [] as { readonly path: string; readonly headers: Headers }[],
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
        const authorization = request.headers.get("authorization") ?? ""
        const authorized =
          [...state.keys, state.live.access].map((key) => `Bearer ${key}`).includes(authorization) ||
          authorization === "Token corp-token" ||
          // As a proxy set to read keys from another header does.
          request.headers.get("x-corp-token") === "corp-token"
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
        if (url.pathname === "/v1/models") return Response.json(state.models)
        return new Response(null, { status: 404 })
      },
    })
    return { state, server, origin: server.url.origin }
  }),
  ({ server }) => Effect.promise(() => server.stop(true)),
)

const configure = Effect.fn(function* (providers: unknown = {}) {
  const config = yield* Config.Test
  yield* config.setEntries([new Document({ type: "document", info: decode({ providers }) })])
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

// A slice of models.dev.
const catalog = Effect.fn(function* () {
  const host = yield* PluginHost.make(yield* Plugin.Service, "test")
  const model = (provider: string, id: string, patch: Partial<Model.Info>): Model.Info => ({
    ...Model.Info.default(Provider.ID.make(provider), Model.ID.make(id)),
    ...patch,
  })
  const price = (value: number) => Money.USDPerMillionTokens.make(value)
  yield* host.provider.transform((editor) => {
    editor.add({
      info: { ...Provider.Info.empty(Provider.ID.make("openai")), package: "@opencode/ai/providers/openai" },
      models: [
        model("openai", "gpt-4o", { name: "GPT-4o", limit: { context: 128_000, output: 16_384 } }),
        model("openai", "gpt-6-astra", {
          name: "GPT-6 Astra",
          family: Model.Family.make("gpt"),
          capabilities: { tools: true, input: ["text", "image", "pdf"], output: ["text"], temperature: true },
          limit: { context: 1_050_000, input: 922_000, output: 128_000 },
          cost: [{ input: price(5), output: price(30), cache: { read: price(0.5), write: price(0) } }],
          time: { released: 1_700_000_000_000 },
          status: "deprecated",
          variants: [{ id: Model.VariantID.make("low") }, { id: Model.VariantID.make("high") }],
        }),
        model("openai", "text-embedding-3-small", { name: "Embedding", type: "embedding" }),
        model("openai", "text-embedding-3-large", { name: "Embedding Large", type: "embedding" }),
      ],
    })
    editor.add({
      info: { ...Provider.Info.empty(Provider.ID.make("anthropic")), package: "@opencode/ai/providers/anthropic" },
      models: [
        model("anthropic", "claude-sonnet-4-5-20250929", {
          name: "Claude Sonnet 4.5",
          capabilities: { tools: true, input: ["text", "image", "pdf"], output: ["text"] },
          limit: { context: 200_000, output: 64_000 },
          cost: [{ input: price(3), output: price(15), cache: { read: price(0.3), write: price(3.75) } }],
          time: { released: 1_757_000_000_000 },
          status: "active",
        }),
      ],
    })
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

describe("acceptsLiteLLMToken", () => {
  const sign = {
    baseURL: "https://proxy.example.com",
    clientID: "client",
    tokenEndpoint: "https://proxy.example.com/token",
    revocationEndpoint: "https://proxy.example.com/revoke",
    resource: "https://proxy.example.com",
  }
  const oauth = (metadata?: Record<string, unknown>) =>
    Credential.OAuth.make({
      type: "oauth",
      methodID,
      access: "token",
      refresh: "refresh",
      expires: 0,
      ...(metadata === undefined ? {} : { metadata }),
    })

  test("only checks browser credentials belonging to a LiteLLM provider", () => {
    const credential = oauth(sign)
    expect(acceptsLiteLLMToken(credential, "https://other.example.com", { id: "other" })).toBe(true)
    expect(acceptsLiteLLMToken(credential, "https://other.example.com", { id: "staging", canonical: "other" })).toBe(
      true,
    )
    expect(
      acceptsLiteLLMToken(credential, "https://proxy.example.com/v1", { id: "staging", canonical: "litellm" }),
    ).toBe(true)
    expect(acceptsLiteLLMToken(credential, "https://other.example.com", { id: "staging", canonical: "litellm" })).toBe(
      false,
    )
  })

  test("fails closed when a LiteLLM browser sign-in lacks decodable metadata", () => {
    expect(acceptsLiteLLMToken(oauth(), "https://proxy.example.com", { id: providerID })).toBe(false)
    expect(acceptsLiteLLMToken(oauth({ baseURL: sign.baseURL }), "https://proxy.example.com", { id: providerID })).toBe(
      false,
    )
    expect(acceptsLiteLLMToken(oauth({ ...sign, clientID: 42 }), "https://proxy.example.com", { id: providerID })).toBe(
      false,
    )
    expect(
      acceptsLiteLLMToken(Credential.Key.make({ type: "key", key: "sk-key" }), "https://proxy.example.com", {
        id: providerID,
      }),
    ).toBe(true)
  })
})

// The browser: it follows the proxy's redirect back to OpenCode's loopback callback.
const signIn = Effect.fn(function* (id = integrationID) {
  const integrations = yield* Integration.Service
  const attempt = yield* integrations.oauth.connect({ integrationID: id, methodID })
  yield* Effect.promise(() => fetch(attempt.url, { headers: { Connection: "close" } }))
  return yield* eventually(
    integrations.oauth.status({ integrationID: id, attemptID: attempt.attemptID }),
    (value) => value.status !== "pending",
  )
})

// Moves the stored sign-in to within the five minutes before expiry in which OpenCode renews it.
const expireSoon = Effect.fn(function* (id = integrationID) {
  const credentials = yield* Credential.Service
  const [stored] = yield* credentials.list(id)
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

  it.effect("asks for a new key when LiteLLM rejects one that worked", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const litellm = yield* proxy
        const integrations = yield* Integration.Service
        const credentials = yield* Credential.Service
        const connect = (key: string) =>
          credentials.create({
            integrationID,
            value: Credential.Key.make({ type: "key", key, metadata: { baseURL: litellm.origin } }),
          })
        yield* configure()
        yield* connect("sk-key")
        yield* install()
        yield* discoveredModel("claude-sonnet")

        litellm.state.keys = ["sk-new"]
        yield* TestClock.adjust("10 minutes")
        const connection = yield* eventually(
          integrations.get(integrationID).pipe(Effect.map((integration) => integration?.connections[0])),
          (value) => value?.status !== undefined,
        )
        expect(connection?.status).toEqual({
          status: "needs_auth",
          message: "LiteLLM rejected the credential (HTTP 401): No api key passed in.",
        })
        expect(yield* eventually(modelIDs, (ids) => ids.length === 0)).toEqual([])

        yield* connect("sk-new")
        yield* discoveredModel("claude-sonnet")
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
                  headers: { "X-Tenant": "platform" },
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
        expect(litellm.state.requests[0]?.headers.get("x-tenant")).toBe("platform")
      }),
    ),
  )

  it.live("offers no way to connect while a command identity supplies the token, keeping saved connections", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const config = yield* Config.Test
        const credentials = yield* Credential.Service
        const integrations = yield* Integration.Service
        const plugin = yield* Plugin.Service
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
              providers: { litellm: { identity: "corp" } },
            }),
          }),
        ])
        const stored = yield* credentials.create({
          integrationID,
          value: Credential.Key.make({ type: "key", key: "sk-key" }),
        })
        yield* ConfigIdentityPlugin.Plugin.effect(yield* PluginHost.make(plugin, "test"))
        yield* install()
        yield* installConfig()

        // Requests send the command's token, so neither a sign-in nor a key entered in /connect would be used.
        expect((yield* integrations.get(integrationID))?.methods).toEqual([])
        expect((yield* integrations.list()).find((item) => item.id === integrationID)?.methods).toEqual([])
        expect((yield* integrations.get(integrationID))?.connections).toMatchObject([
          { type: "credential", id: stored.id, method: "key" },
        ])
        yield* integrations.connection.remove(stored.id)
        expect((yield* integrations.get(integrationID))?.connections).toEqual([])
      }),
    ),
  )

  for (const headers of identityHeaders("corp-token"))
    it.live(`sends chat's identity headers in discovery with ${Object.keys(headers.configured)[0]}`, () =>
      withEnv(unset, () =>
        Effect.gen(function* () {
          const litellm = yield* proxy
          const config = yield* Config.Test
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
                  litellm: { identity: "corp", settings: { baseURL: litellm.origin }, headers: headers.configured },
                },
              }),
            }),
          ])
          yield* install()
          yield* installConfig()
          yield* discoveredModel("claude-sonnet")

          const names = ["authorization", "x-corp-token"]
          const chat = pick(yield* chatHeaders(providerID, "claude-sonnet"), names)
          expect(chat).toEqual(headers.sent)
          expect(pick(litellm.state.requests[0]?.headers, names)).toEqual(chat)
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

  it.effect("enriches discovered models from models.dev by exposed ID and underlying target", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const litellm = yield* proxy
        litellm.state.info = {
          data: [
            {
              model_name: "openai/gpt-6-astra",
              litellm_params: { model: "openai/gpt-6-astra" },
              model_info: { mode: "chat" },
            },
            {
              model_name: "team-sonnet",
              litellm_params: { model: "anthropic/claude-sonnet-4-5-20250929" },
              model_info: { mode: "chat" },
            },
            {
              model_name: "azure-claude",
              litellm_params: { model: "azure/my-claude-deployment", base_model: "claude-sonnet-4-5-20250929" },
              model_info: { mode: "chat" },
            },
          ],
        }
        yield* configure({ litellm: { settings: { baseURL: litellm.origin, apiKey: "sk-key" } } })
        yield* catalog()
        yield* install()

        const gpt = yield* discoveredModel("openai/gpt-6-astra")
        expect(gpt).toMatchObject({
          modelID: "openai/gpt-6-astra",
          name: "GPT-6 Astra",
          family: "gpt",
          capabilities: { tools: true, input: ["text", "image"], output: ["text"], temperature: true },
          limit: { context: 1_050_000, input: 922_000, output: 128_000 },
          time: { released: 1_700_000_000_000 },
          status: "deprecated",
          cost: [],
        })
        expect(gpt?.variants.map((variant): string => variant.id)).toEqual(["low", "high"])
        expect(yield* discoveredModel("team-sonnet")).toMatchObject({
          name: "Claude Sonnet 4.5 (team-sonnet)",
          capabilities: { tools: true, input: ["text", "image"], output: ["text"] },
          limit: { context: 200_000, output: 64_000 },
          cost: [],
        })
        expect(yield* discoveredModel("azure-claude")).toMatchObject({
          name: "Claude Sonnet 4.5 (azure-claude)",
          limit: { context: 200_000, output: 64_000 },
        })
        expect((yield* discoveredModel("azure-claude"))?.variants).toEqual([])
        expect(yield* modelIDs).toEqual(["azure-claude", "openai/gpt-6-astra", "team-sonnet"])
      }),
    ),
  )

  it.effect("distinguishes aliases of the same model in the plain list and respects configured names", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const litellm = yield* proxy
        litellm.state.infoStatus = 401
        litellm.state.models = {
          data: [
            { id: "team-primary", model: "openai/gpt-4o" },
            { id: "team-fallback", base_model: "gpt-4o" },
            { id: "team-pinned", model: "openai/gpt-4o" },
            { id: "gpt-4o" },
            { id: "openai/gpt-4o" },
          ],
        }
        yield* configure({
          litellm: {
            settings: { baseURL: litellm.origin, apiKey: "sk-key" },
            models: { "team-pinned": { name: "Pinned" } },
          },
        })
        yield* catalog()
        yield* install()
        yield* installConfig()

        const primary = yield* discoveredModel("team-primary")
        const fallback = yield* discoveredModel("team-fallback")
        expect([primary, fallback]).toMatchObject([
          { modelID: "team-primary", name: "GPT-4o (team-primary)", limit: { context: 128_000 } },
          { modelID: "team-fallback", name: "GPT-4o (team-fallback)", limit: { context: 128_000 } },
        ])
        expect((yield* discoveredModel("team-pinned"))?.name).toBe("Pinned")
        expect((yield* discoveredModel("gpt-4o"))?.name).toBe("GPT-4o")
        expect((yield* discoveredModel("openai/gpt-4o"))?.name).toBe("GPT-4o")
      }),
    ),
  )

  it.effect("prefers LiteLLM's upstream target over an exposed ID that matches another model", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const litellm = yield* proxy
        const exposed = "anthropic/claude-sonnet-4-5-20250929"
        litellm.state.info = {
          data: [
            {
              model_name: exposed,
              litellm_params: { model: "openai/gpt-6-astra" },
              model_info: { mode: "chat" },
            },
          ],
        }
        yield* configure({ litellm: { settings: { baseURL: litellm.origin, apiKey: "sk-key" } } })
        yield* catalog()
        yield* install()

        expect(yield* discoveredModel(exposed)).toMatchObject({
          name: `GPT-6 Astra (${exposed})`,
          family: "gpt",
          limit: { context: 1_050_000, output: 128_000 },
        })
      }),
    ),
  )

  it.effect("keeps LiteLLM's metadata ahead of models.dev and never copies its prices", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const litellm = yield* proxy
        litellm.state.info = {
          data: [
            {
              model_name: "openai/gpt-6-astra",
              litellm_params: { model: "openai/gpt-6-astra" },
              model_info: {
                mode: "chat",
                max_input_tokens: 200_000,
                max_output_tokens: 64_000,
                supports_function_calling: false,
                supports_vision: false,
                supports_pdf_input: false,
                supports_reasoning: false,
                input_cost_per_token: 0.000003,
                output_cost_per_token: 0.000015,
                cache_read_input_token_cost: 0.0000003,
                cache_creation_input_token_cost: 0.00000375,
              },
            },
          ],
        }
        yield* configure({ litellm: { settings: { baseURL: litellm.origin, apiKey: "sk-key" } } })
        yield* catalog()
        yield* install()

        const model = yield* discoveredModel("openai/gpt-6-astra")
        expect(model).toMatchObject({
          name: "GPT-6 Astra",
          capabilities: { tools: false, input: ["text"], output: ["text"], temperature: true },
          limit: { context: 200_000, input: 922_000, output: 64_000 },
          cost: [{ input: 3, output: 15, cache: { read: 0.3, write: 3.75 } }],
          time: { released: 1_700_000_000_000 },
          status: "deprecated",
        })
        expect(model?.variants).toEqual([])
      }),
    ),
  )

  it.effect("skips models.dev's non-chat models unless the user config lists them", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const litellm = yield* proxy
        litellm.state.info = {
          data: [
            {
              model_name: "text-embedding-3-small",
              litellm_params: { model: "openai/text-embedding-3-small" },
              model_info: { mode: "chat" },
            },
            {
              model_name: "text-embedding-3-large",
              litellm_params: { model: "openai/text-embedding-3-large" },
              model_info: { mode: "chat" },
            },
            {
              model_name: "openai/gpt-6-astra",
              litellm_params: { model: "openai/gpt-6-astra" },
              model_info: { mode: "chat" },
            },
          ],
        }
        yield* configure({
          litellm: {
            settings: { baseURL: litellm.origin, apiKey: "sk-key" },
            models: { "text-embedding-3-large": { name: "Configured embedding", limit: { context: 4_096 } } },
          },
        })
        yield* catalog()
        yield* install()
        yield* installConfig()

        expect(yield* discoveredModel("text-embedding-3-large")).toMatchObject({
          name: "Configured embedding",
          limit: { context: 4_096 },
        })
        expect(yield* discoveredModel("openai/gpt-6-astra")).toBeDefined()
        expect(yield* modelIDs).toEqual(["openai/gpt-6-astra", "text-embedding-3-large"])
      }),
    ),
  )

  it.effect("keeps explicit model overrides ahead of LiteLLM and models.dev", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const litellm = yield* proxy
        litellm.state.info = {
          data: [
            {
              model_name: "openai/gpt-6-astra",
              litellm_params: { model: "openai/gpt-6-astra" },
              model_info: {
                mode: "chat",
                max_input_tokens: 300_000,
                supports_function_calling: true,
                supports_vision: true,
                supports_reasoning: true,
                input_cost_per_token: 0.000001,
                output_cost_per_token: 0.000002,
              },
            },
            {
              model_name: "bare-custom",
              litellm_params: { model: "openai/bare-custom" },
              model_info: { mode: "chat" },
            },
          ],
        }
        yield* configure({
          litellm: {
            settings: { baseURL: litellm.origin, apiKey: "sk-key" },
            models: {
              "openai/gpt-6-astra": {
                name: "Team GPT",
                limit: { context: 4_096, output: 512 },
                capabilities: {
                  tools: false,
                  input: ["text"],
                  reasoning: { supported: true, effort: ["minimal"] },
                },
              },
            },
          },
        })
        yield* catalog()
        yield* install()
        yield* installConfig()

        // Wait for discovery before reading the configured model, which exists as soon as config loads.
        yield* discoveredModel("bare-custom")
        const model = yield* discoveredModel("openai/gpt-6-astra")
        expect(model).toMatchObject({
          name: "Team GPT",
          capabilities: { tools: false, input: ["text"], output: ["text"] },
          limit: { context: 4_096, output: 512 },
        })
        expect(model?.variants.map((variant): string => variant.id)).toEqual(["minimal"])
      }),
    ),
  )

  it.effect("only uses the default LiteLLM environment for the built-in gateway", () =>
    withEnv({ ...unset, LITELLM_PROXY_API_KEY: "sk-key" }, () =>
      Effect.gen(function* () {
        const primary = yield* proxy
        const other = yield* proxy
        process.env.LITELLM_BASE_URL = primary.origin
        const integrations = yield* Integration.Service
        const settings = { staging: { canonical: "litellm", settings: { baseURL: other.origin } } }
        yield* configure(settings)
        yield* install()
        yield* installConfig()
        const id = Integration.ID.make("staging")
        yield* eventually(integrations.get(id), (v) => !!v?.methods.some((m) => m.type === "oauth"))
        yield* eventually(
          Effect.sync(() => other.state.requests.length),
          (n) => n > 0,
        )
        expect(other.state.requests.every((r) => !r.headers.has("authorization"))).toBe(true)
        expect((yield* integrations.get(id))?.methods.some((m) => m.type === "env")).toBe(false)
        yield* discoveredModel("claude-sonnet")
        expect(primary.state.requests.some((r) => r.headers.get("authorization") === "Bearer sk-key")).toBe(true)
      }),
    ),
  )

  it.live("keeps named gateways' browser sessions, models and logout independent", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const staging = yield* proxy
        const production = yield* proxy
        const integrations = yield* Integration.Service
        const credentials = yield* Credential.Service
        const models = yield* Model.Service
        const stage = Provider.ID.make("staging")
        const prod = Provider.ID.make("production")
        const shared = Model.ID.make("shared")
        staging.state.generation = 10
        staging.state.info = { data: [{ model_name: shared }, { model_name: "stage-only" }] }
        production.state.info = { data: [{ model_name: shared }] }
        yield* configure({
          staging: { canonical: "litellm", settings: { baseURL: staging.origin } },
          production: { canonical: "litellm", settings: { baseURL: production.origin } },
        })
        yield* install()
        yield* installConfig()
        expect(yield* signIn(Integration.ID.make(stage))).toMatchObject({ status: "complete" })
        yield* eventually(models.get(stage, shared), (model) => !!model)
        expect(yield* models.get(prod, shared)).toBeUndefined()
        expect(yield* signIn(Integration.ID.make(prod))).toMatchObject({ status: "complete" })
        yield* eventually(models.get(prod, shared), (model) => !!model)
        expect(yield* models.get(prod, Model.ID.make("stage-only"))).toBeUndefined()
        const a = yield* chatRequest(stage, shared)
        const b = yield* chatRequest(prod, shared)
        expect(new URL(a.url).origin).toBe(staging.origin)
        expect(a.headers.get("authorization")).toBe("Bearer sk-cli-11")
        expect(new URL(b.url).origin).toBe(production.origin)
        expect(b.headers.get("authorization")).toBe("Bearer sk-cli-1")

        yield* expireSoon(Integration.ID.make(stage))
        expect((yield* chatHeaders(stage, shared)).get("authorization")).toBe("Bearer sk-cli-12")
        expect(staging.state.refreshes).toHaveLength(1)
        expect(production.state.refreshes).toEqual([])

        const [account] = yield* credentials.list(Integration.ID.make(stage))
        if (!account) throw new Error("Expected a staging account")
        yield* integrations.connection.remove(account.id)
        yield* eventually(models.get(stage, shared), (model) => !model)
        expect(staging.state.revoked).toHaveLength(1)
        expect(production.state.revoked).toEqual([])
        expect((yield* chatHeaders(prod, shared)).get("authorization")).toBe("Bearer sk-cli-1")
        expect(staging.state.requests.some((r) => r.headers.get("authorization") === "Bearer sk-cli-1")).toBe(false)
        expect(
          production.state.requests.some((r) => /^Bearer sk-cli-1[12]$/.test(r.headers.get("authorization") ?? "")),
        ).toBe(false)
      }),
    ),
  )

  it.live("reconciles named gateways on reload and rejects a sign-in issued by the previous proxy", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const first = yield* proxy
        const next = yield* proxy
        const bus = yield* Bus.Service
        const integrations = yield* Integration.Service
        const models = yield* Model.Service
        const providers = yield* Provider.Service
        const stage = Provider.ID.make("staging")
        const id = Integration.ID.make(stage)
        const model = Model.ID.make("claude-sonnet")
        const config = (baseURL: string) => ({
          staging: { canonical: "litellm", settings: { baseURL }, models: { pinned: {} } },
        })
        yield* configure()
        yield* install()
        yield* installConfig()
        yield* configure(config(first.origin))
        yield* bus.publish(Event.Updated, {})
        yield* eventually(
          integrations.get(id),
          (value) => !!value?.methods.some((m) => m.type === "oauth" && m.id === methodID),
        )
        expect(yield* signIn(id)).toMatchObject({ status: "complete" })
        yield* eventually(models.get(stage, model), (value) => !!value)
        yield* configure(config(next.origin))
        yield* bus.publish(Event.Updated, {})
        yield* eventually(providers.get(stage), (p) => p?.settings?.baseURL === next.origin)
        yield* eventually(models.get(stage, model), (value) => !value)
        expect((yield* integrations.get(id))?.connections[0]?.status?.status).toBe("needs_auth")
        expect(yield* Effect.flip(chatHeaders(stage, "pinned"))).toBeInstanceOf(Integration.AuthorizationError)
        expect(next.state.requests.some((r) => r.headers.get("authorization") === "Bearer sk-cli-1")).toBe(false)
        yield* configure()
        yield* bus.publish(Event.Updated, {})
        yield* eventually(integrations.get(id), (value) => !value)
      }),
    ),
  )

  it.live("accepts a LiteLLM sign-in when the configured baseURL uses a variable", () =>
    withEnv({ ...unset, STAGING_URL: undefined }, () =>
      Effect.gen(function* () {
        const staging = yield* proxy
        const models = yield* Model.Service
        const providers = yield* Provider.Service
        const bus = yield* Bus.Service
        const stage = Provider.ID.make("staging")
        const id = Integration.ID.make(stage)
        const pinned = Model.ID.make("pinned")
        const config = (baseURL: string) => ({
          staging: { canonical: "litellm", settings: { baseURL }, models: { pinned: {} } },
        })
        yield* configure(config(staging.origin))
        yield* install()
        yield* installConfig()
        expect(yield* signIn(id)).toMatchObject({ status: "complete" })
        process.env.STAGING_URL = staging.origin
        yield* configure(config("${STAGING_URL}"))
        yield* bus.publish(Event.Updated, {})
        yield* eventually(providers.get(stage), (provider) => provider?.settings?.baseURL === "${STAGING_URL}")
        yield* eventually(models.get(stage, pinned), (model) => !!model)

        const request = yield* chatRequest(stage, "pinned")
        expect(new URL(request.url).origin).toBe(staging.origin)
        expect(request.headers.get("authorization")).toBe("Bearer sk-cli-1")
      }),
    ),
  )

  it.live("fails closed when a LiteLLM browser sign-in has no decodable metadata", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const litellm = yield* proxy
        const credentials = yield* Credential.Service
        const integrations = yield* Integration.Service
        const models = yield* Model.Service
        yield* configure({
          litellm: { settings: { baseURL: litellm.origin }, models: { pinned: {} } },
        })
        yield* credentials.create({
          integrationID,
          value: Credential.OAuth.make({
            type: "oauth",
            methodID,
            access: "sk-key",
            refresh: "llm_srefresh_test",
            expires: (yield* Clock.currentTimeMillis) + 3_600_000,
            metadata: { baseURL: litellm.origin },
          }),
        })
        yield* install()
        yield* installConfig()
        yield* eventually(models.get(providerID, Model.ID.make("pinned")), (model) => !!model)
        const connection = yield* eventually(
          integrations.get(integrationID).pipe(Effect.map((integration) => integration?.connections[0])),
          (value) => value?.status?.status === "needs_auth",
        )
        expect(connection?.status).toEqual({
          status: "needs_auth",
          message: "Sign in to litellm for its configured LiteLLM proxy.",
        })
        expect(yield* Effect.flip(chatHeaders(providerID, "pinned"))).toBeInstanceOf(Integration.AuthorizationError)
        expect(litellm.state.requests).toEqual([])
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
        expect(yield* signIn()).toMatchObject({ status: "complete" })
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
        yield* expireSoon()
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

        yield* signIn()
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
        yield* signIn()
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

  const declared = (name: string, extra: Record<string, unknown>) => ({
    model_name: name,
    litellm_params: { model: `openai/${name}` },
    model_info: { mode: "chat", supports_reasoning: true, ...extra },
  })

  it.effect("offers exactly the reasoning efforts and default LiteLLM declares for a model", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const litellm = yield* proxy
        litellm.state.info = {
          data: [
            declared("exact", {
              reasoning_effort_levels: ["off", "low", "high", "xhigh"],
              default_reasoning_effort: "high",
            }),
            declared("ladder", { reasoning_effort_levels: ["low", "high", "max"] }),
            declared("repeated", { reasoning_effort_levels: ["high", "low", "high"] }),
            declared("empty", { reasoning_effort_levels: [] }),
            declared("filtered", { reasoning_effort_levels: ["default", "low"] }),
            declared("defaultOnly", { default_reasoning_effort: "high" }),
            declared("xhighDefault", { default_reasoning_effort: "xhigh" }),
            declared("defaultDefault", { default_reasoning_effort: "default" }),
            declared("unreported", { supports_reasoning: undefined, reasoning_effort_levels: ["low", "high"] }),
            declared("plain", {}),
          ],
        }
        yield* configure({ litellm: { settings: { baseURL: litellm.origin, apiKey: "sk-key" } } })
        yield* install()

        const exact = yield* discoveredModel("exact")
        expect(exact?.variants.map((variant): string => variant.id)).toEqual(["off", "low", "high", "xhigh"])
        expect(exact?.variants.map((variant) => variant.settings)).toEqual([
          { reasoningEffort: "off" },
          { reasoningEffort: "low" },
          { reasoningEffort: "high" },
          { reasoningEffort: "xhigh" },
        ])
        expect(exact?.settings).toMatchObject({ reasoningEffort: "high" })

        const ladder = yield* discoveredModel("ladder")
        expect(ladder?.variants.map((variant): string => variant.id)).toEqual(["low", "high", "max"])
        expect(ladder?.settings?.reasoningEffort).toBeUndefined()

        expect((yield* discoveredModel("repeated"))?.variants.map((variant): string => variant.id)).toEqual([
          "high",
          "low",
        ])
        expect((yield* discoveredModel("empty"))?.variants).toEqual([])
        // `default` names the provider's own effort, never a selectable one.
        expect((yield* discoveredModel("filtered"))?.variants.map((variant): string => variant.id)).toEqual(["low"])
        // A default without declared efforts still applies, over the generic variants.
        expect(yield* discoveredModel("defaultOnly")).toMatchObject({
          variants: [{ id: "low" }, { id: "medium" }, { id: "high" }],
          settings: { reasoningEffort: "high" },
        })
        // A default without declared levels must still name an offered variant; `default` names none.
        expect((yield* discoveredModel("xhighDefault"))?.settings?.reasoningEffort).toBeUndefined()
        expect((yield* discoveredModel("defaultDefault"))?.settings?.reasoningEffort).toBeUndefined()
        // Declared efforts imply reasoning support; `supports_reasoning` need not say so.
        expect((yield* discoveredModel("unreported"))?.variants.map((variant): string => variant.id)).toEqual([
          "low",
          "high",
        ])
        expect((yield* discoveredModel("plain"))?.variants.map((variant): string => variant.id)).toEqual([
          "low",
          "medium",
          "high",
        ])
      }),
    ),
  )

  it.effect("offers only the efforts and default every deployment of a model declares", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const litellm = yield* proxy
        litellm.state.info = {
          data: [
            declared("shared", { reasoning_effort_levels: ["low", "high", "xhigh"] }),
            declared("shared", { reasoning_effort_levels: ["low", "high"] }),
            declared("disjoint", { reasoning_effort_levels: ["low"] }),
            declared("disjoint", { reasoning_effort_levels: ["xhigh"] }),
            declared("partial", { reasoning_effort_levels: ["low", "high"] }),
            declared("partial", {}),
            declared("agreed", { reasoning_effort_levels: ["low", "high"], default_reasoning_effort: "high" }),
            declared("agreed", { reasoning_effort_levels: ["high", "low"], default_reasoning_effort: "high" }),
            declared("conflicted", { reasoning_effort_levels: ["low", "high"], default_reasoning_effort: "high" }),
            declared("conflicted", { reasoning_effort_levels: ["low", "high"], default_reasoning_effort: "low" }),
            declared("offlist", { reasoning_effort_levels: ["low"], default_reasoning_effort: "xhigh" }),
            declared("offlist", { reasoning_effort_levels: ["low"], default_reasoning_effort: "xhigh" }),
          ],
        }
        yield* configure({ litellm: { settings: { baseURL: litellm.origin, apiKey: "sk-key" } } })
        yield* install()

        expect((yield* discoveredModel("shared"))?.variants.map((variant): string => variant.id)).toEqual([
          "low",
          "high",
        ])
        expect((yield* discoveredModel("disjoint"))?.variants).toEqual([])
        expect((yield* discoveredModel("partial"))?.variants).toEqual([])
        expect(yield* discoveredModel("agreed")).toMatchObject({
          variants: [{ id: "low" }, { id: "high" }],
          settings: { reasoningEffort: "high" },
        })
        expect((yield* discoveredModel("conflicted"))?.settings?.reasoningEffort).toBeUndefined()
        expect((yield* discoveredModel("offlist"))?.settings?.reasoningEffort).toBeUndefined()
      }),
    ),
  )

  it.effect("lets a configured model's reasoning settings win over the discovered ones", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const litellm = yield* proxy
        const models = yield* Model.Service
        litellm.state.info = {
          data: [
            declared("exact", {
              reasoning_effort_levels: ["off", "low", "high", "xhigh"],
              default_reasoning_effort: "high",
            }),
          ],
        }
        yield* configure({
          litellm: {
            settings: { baseURL: litellm.origin, apiKey: "sk-key" },
            models: { exact: { settings: { reasoningEffort: "low" } } },
          },
        })
        yield* install()
        yield* installConfig()

        // The catalogue rebuilds after discovery, so wait for the settled model.
        const settled = yield* eventually(
          Effect.gen(function* () {
            const model = yield* models.get(providerID, Model.ID.make("exact"))
            return model && model.variants.length === 4 && model.settings?.reasoningEffort === "low" ? model : undefined
          }),
          (model) => model !== undefined,
        )
        expect(settled).toMatchObject({
          settings: { reasoningEffort: "low" },
          variants: [{ id: "off" }, { id: "low" }, { id: "high" }, { id: "xhigh" }],
        })
      }),
    ),
  )

  it.effect("keeps declared efforts and partial metadata ahead of models.dev", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const litellm = yield* proxy
        litellm.state.info = {
          data: [
            {
              model_name: "declared-gpt",
              litellm_params: { model: "openai/gpt-6-astra" },
              model_info: {
                mode: "chat",
                supports_reasoning: true,
                reasoning_effort_levels: ["off", "low"],
                default_reasoning_effort: "off",
              },
            },
            {
              model_name: "partial-gpt",
              litellm_params: { model: "openai/gpt-6-astra" },
              model_info: { mode: "chat", supports_reasoning: true },
            },
            {
              model_name: "partial-gpt",
              litellm_params: { model: "openai/gpt-6-astra" },
              model_info: { mode: "chat", supports_reasoning: true, reasoning_effort_levels: ["low", "high"] },
            },
            {
              model_name: "default-gpt",
              litellm_params: { model: "openai/gpt-6-astra" },
              model_info: { mode: "chat", default_reasoning_effort: "high" },
            },
            {
              model_name: "rejected-default-gpt",
              litellm_params: { model: "openai/gpt-6-astra" },
              model_info: { mode: "chat", default_reasoning_effort: "medium" },
            },
          ],
        }
        yield* configure({ litellm: { settings: { baseURL: litellm.origin, apiKey: "sk-key" } } })
        yield* catalog()
        yield* install()

        // LiteLLM's declared levels win over the low/high efforts models.dev knows for this model.
        expect(yield* discoveredModel("declared-gpt")).toMatchObject({
          variants: [{ id: "off" }, { id: "low" }],
          settings: { reasoningEffort: "off" },
        })
        // Partial metadata suppresses models.dev's efforts too, leaving no variants.
        expect((yield* discoveredModel("partial-gpt"))?.variants).toEqual([])
        // A default without declared levels applies only to an effort models.dev offers.
        expect(yield* discoveredModel("default-gpt")).toMatchObject({
          variants: [{ id: "low" }, { id: "high" }],
          settings: { reasoningEffort: "high" },
        })
        expect((yield* discoveredModel("rejected-default-gpt"))?.settings?.reasoningEffort).toBeUndefined()
      }),
    ),
  )

  it.effect("uses the provider's client certificate for native discovery and refreshes when it is removed", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const bus = yield* Bus.Service
        const origin = "https://proxy.test"
        const tls = { cert: "test-cert", key: "test-key", passphrase: "test-passphrase" }
        const tlsCertificates: Provider.Settings["tls"][] = []
        const plainCertificates: Provider.Settings["tls"][] = []
        const client = (id: string, seen: Provider.Settings["tls"][]) =>
          HttpClient.make((request) =>
            Effect.gen(function* () {
              seen.push(yield* AI.CurrentTls)
              return HttpClientResponse.fromWeb(request, Response.json({ data: [{ model_name: id }] }))
            }),
          )
        yield* configure({ litellm: { settings: { baseURL: origin, apiKey: "sk-key", tls } } })
        yield* install().pipe(
          Effect.provideService(HttpClient.HttpClient, client("public", plainCertificates)),
          Effect.provideService(AIHttpClient, client("company", tlsCertificates)),
        )

        expect(yield* eventually(modelIDs, (ids) => ids.length > 0)).toEqual(["company"])
        expect(tlsCertificates).toEqual([tls])
        expect(plainCertificates).toEqual([])

        yield* configure({ litellm: { settings: { baseURL: origin, apiKey: "sk-key" } } })
        yield* bus.publish(Event.Updated, {})
        expect(yield* eventually(modelIDs, (ids) => ids.includes("public"))).toEqual(["public"])
        expect(tlsCertificates).toEqual([tls])
        expect(plainCertificates).toEqual([undefined])
      }),
    ),
  )

  it.live("uses the provider's client certificate for OAuth sign-in, renewal and revocation", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const origin = "https://proxy.test"
        const tls = { cert: "test-cert", key: "test-key", passphrase: "test-passphrase" }
        const seen: { readonly path: string; readonly tls: Provider.Settings["tls"] }[] = []
        const plainPaths: string[] = []
        let generation = 0
        const plainClient = HttpClient.make((request) => {
          plainPaths.push(new URL(request.url).pathname)
          return Effect.succeed(HttpClientResponse.fromWeb(request, new Response(null, { status: 500 })))
        })
        const tlsClient = HttpClient.make((request) =>
          Effect.gen(function* () {
            const path = new URL(request.url).pathname
            seen.push({ path, tls: yield* AI.CurrentTls })
            if (path === "/.well-known/litellm-cli-auth")
              return HttpClientResponse.fromWeb(
                request,
                Response.json({
                  contract_version: 1,
                  issuer: origin,
                  authorization_endpoint: `${origin}/authorize`,
                  token_endpoint: `${origin}/token`,
                  registration_endpoint: `${origin}/register`,
                  revocation_endpoint: `${origin}/revoke`,
                  resource: origin,
                  code_challenge_methods_supported: ["S256"],
                }),
              )
            if (path === "/register")
              return HttpClientResponse.fromWeb(
                request,
                Response.json({ client_id: "llm_dcrc_test", token_endpoint_auth_method: "none" }, { status: 201 }),
              )
            if (path === "/token") {
              generation++
              return HttpClientResponse.fromWeb(
                request,
                Response.json({
                  access_token: `sk-cli-${generation}`,
                  token_type: "Bearer",
                  expires_in: 86_400,
                  refresh_token: `llm_srefresh_${generation}`,
                  user_id: "alice@company.example",
                  team_id: "team-payments",
                }),
              )
            }
            if (path === "/team/info")
              return HttpClientResponse.fromWeb(request, Response.json({ team_info: { team_alias: "Payments" } }))
            if (path === "/revoke") return HttpClientResponse.fromWeb(request, Response.json({}))
            return HttpClientResponse.fromWeb(request, Response.json({ data: [] }))
          }),
        )
        const integrations = yield* Integration.Service
        const credentials = yield* Credential.Service
        yield* configure({ litellm: { settings: { baseURL: origin, tls } } })
        yield* install().pipe(
          Effect.provideService(HttpClient.HttpClient, plainClient),
          Effect.provideService(AIHttpClient, tlsClient),
        )

        const attempt = yield* integrations.oauth.connect({ integrationID, methodID })
        const authURL = new URL(attempt.url)
        const redirect = new URL(authURL.searchParams.get("redirect_uri") ?? "")
        redirect.searchParams.set("code", "llm_gcode_test")
        redirect.searchParams.set("state", authURL.searchParams.get("state") ?? "")
        yield* integrations.oauth.complete({
          integrationID,
          attemptID: attempt.attemptID,
          code: redirect.toString(),
        })
        expect(
          yield* eventually(
            integrations.oauth.status({ integrationID, attemptID: attempt.attemptID }),
            (value) => value.status !== "pending",
          ),
        ).toMatchObject({ status: "complete" })

        yield* expireSoon()
        const connection = yield* integrations.connection.active(integrationID)
        if (!connection) throw new Error("Expected a connection")
        expect(yield* integrations.connection.resolve(connection)).toMatchObject({ access: "sk-cli-2" })

        const [stored] = yield* credentials.list(integrationID)
        if (!stored) throw new Error("Expected a credential")
        yield* integrations.connection.remove(stored.id)

        expect(plainPaths).toEqual([])
        const oauthPaths = seen.filter((entry) => entry.path !== "/v1/model/info")
        expect(oauthPaths.map((entry) => entry.path)).toEqual([
          "/.well-known/litellm-cli-auth",
          "/register",
          "/token",
          "/team/info",
          "/token",
          "/revoke",
        ])
        expect(oauthPaths.map((entry) => entry.tls)).toEqual(oauthPaths.map(() => tls))
      }),
    ),
  )
})
