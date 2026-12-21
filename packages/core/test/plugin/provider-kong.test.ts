import { Agent } from "@opencode/core/agent"
import { Bus } from "@opencode/core/bus"
import { Config } from "@opencode/core/config"
import { ConfigIdentityPlugin } from "@opencode/core/config/plugin/identity"
import { ConfigProviderPlugin } from "@opencode/core/config/plugin/provider"
import { Credential } from "@opencode/core/credential"
import { Identity } from "@opencode/core/identity"
import { Integration } from "@opencode/core/integration"
import { Model } from "@opencode/core/model"
import { Plugin } from "@opencode/core/plugin"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { PluginHost } from "@opencode/core/plugin/host"
import { ProviderPlugins } from "@opencode/core/plugin/provider"
import { KongPlugin } from "@opencode/core/plugin/provider/kong"
import { Provider } from "@opencode/core/provider"
import { Session } from "@opencode/core/session"
import { define } from "@opencode/plugin/effect/plugin"
import { Document, Event, Info } from "@opencode/schema/config"
import { describe, expect } from "bun:test"
import { Effect, Schema } from "effect"
import { TestClock } from "effect/testing"
import { withEnv } from "../fixture/env"
import { advance, drain } from "../lib/clock"
import { eventually } from "../lib/eventually"
import { testEffect } from "../lib/effect"
import { chatHeaders, identityHeaders, pick } from "./chat-request"
import { PluginTestLayer } from "./fixture"

const it = testEffect(PluginTestLayer)
const providerID = Provider.ID.make("kong")
const integrationID = Integration.ID.make("kong")
const decode = Schema.decodeUnknownSync(Info)
const unset = { KONG_API_KEY: undefined, KONG_BASE_URL: undefined }
// What Kong's key-auth plugin answers without a valid key.
const refused = { message: "Invalid authentication credentials" }

type Reply = { readonly status: number; readonly body: unknown }

// A Kong route with key-auth, and a `/models` route in front of it as Kong's guides add for clients that list models.
const gateway = Effect.acquireRelease(
  Effect.sync(() => {
    const state = {
      models: {
        status: 200,
        body: {
          object: "list",
          data: [
            { id: "gpt-test", object: "model" },
            { id: "anthropic/claude-test", object: "model" },
            { id: "house-model", object: "model" },
            { id: "gpt-test", object: "model" },
            { object: "model" },
          ],
        },
      } as Reply,
      requests: [] as { readonly path: string; readonly headers: Headers }[],
      key: undefined as { readonly header: string; readonly value: string } | undefined,
    }
    const server = Bun.serve({
      port: 0,
      fetch: (request) => {
        const path = new URL(request.url).pathname
        state.requests.push({ path, headers: request.headers })
        if (state.key && request.headers.get(state.key.header) !== state.key.value)
          return Response.json(refused, { status: 401 })
        if (path !== "/openai/models")
          return Response.json({ message: "no Route matched with those values" }, { status: 404 })
        return Response.json(state.models.body, { status: state.models.status })
      },
    })
    return { state, server, route: `${server.url.origin}/openai` }
  }),
  ({ server }) => Effect.promise(() => server.stop(true)),
)

// Stands in for models.dev, which lists the upstreams' own models.
const Catalog = define({
  id: "test.catalog",
  effect: Effect.fn(function* (ctx) {
    yield* ctx.provider.transform((providers) => {
      providers.add({
        info: { ...Provider.Info.empty(Provider.ID.openai), name: "OpenAI", package: "@opencode/ai/providers/openai" },
        models: [
          {
            ...Model.Info.default(Provider.ID.openai, Model.ID.make("gpt-test")),
            name: "GPT Test",
            family: Model.Family.make("gpt"),
            capabilities: { tools: true, freeform: ["lark"], input: ["text", "image", "pdf"], output: ["text"] },
            limit: { context: 400_000, output: 128_000 },
            variants: [{ id: "low" }, { id: "medium" }, { id: "high" }].map((variant) => ({
              ...variant,
              id: Model.VariantID.make(variant.id),
            })),
          },
        ],
      })
      providers.add({
        info: {
          ...Provider.Info.empty(Provider.ID.anthropic),
          name: "Anthropic",
          package: "@opencode/ai/providers/anthropic",
        },
        models: [
          {
            ...Model.Info.default(Provider.ID.anthropic, Model.ID.make("claude-test")),
            name: "Claude Test",
            capabilities: { tools: true, input: ["text", "image"], output: ["text"] },
            limit: { context: 200_000, output: 64_000 },
          },
        ],
      })
    })
  }),
})

const configure = Effect.fn(function* (providers?: unknown, extra: Record<string, unknown> = {}) {
  const config = yield* Config.Test
  yield* config.setEntries([
    new Document({
      type: "document",
      info: decode({
        ...extra,
        ...(providers ? { providers } : {}),
      }),
    }),
  ])
})

const install = Effect.fn(function* (options?: { readonly config?: boolean; readonly identities?: boolean }) {
  const plugin = yield* Plugin.Service
  if (options?.identities) yield* ConfigIdentityPlugin.Plugin.effect(yield* PluginHost.make(plugin, "test"))
  yield* Catalog.effect(yield* PluginHost.make(plugin, "test"))
  yield* KongPlugin.effect(yield* PluginHost.make(plugin, "test"))
  // Built-in provider plugins activate before config's, as they do in the app.
  if (options?.config) yield* ConfigProviderPlugin.Plugin.effect(yield* PluginHost.make(plugin, "test"))
})

const connect = Effect.fn(function* (key: string, metadata: Record<string, string> = {}) {
  const credentials = yield* Credential.Service
  yield* credentials.create({ integrationID, value: Credential.Key.make({ type: "key", key, metadata }) })
})

const modelIDs = Effect.gen(function* () {
  const models = yield* Model.Service
  return (yield* models.all())
    .filter((model) => model.providerID === providerID)
    .map((model): string => model.id)
    .toSorted()
})

const model = (id: string) =>
  Effect.gen(function* () {
    const models = yield* Model.Service
    return yield* eventually(models.get(providerID, Model.ID.make(id)), (model) => model !== undefined)
  })

const chatRequest = Effect.fn(function* (headers: Record<string, string>) {
  const hooks = yield* PluginHooks.Service
  const event = yield* hooks.trigger("session", "http.request", {
    sessionID: Session.ID.make("ses_kong"),
    agent: Agent.ID.make("build"),
    model: Model.Ref.make({ providerID, id: Model.ID.make("gpt-test") }),
    kind: "primary",
    request: new Request("https://kong.example.com/openai/chat/completions", { method: "POST", headers, body: "{}" }),
  })
  return event.request.headers
})

const chatResponse = Effect.fn(function* (response: Response) {
  const hooks = yield* PluginHooks.Service
  const event = yield* hooks.trigger("session", "http.response", {
    sessionID: Session.ID.make("ses_kong"),
    agent: Agent.ID.make("build"),
    model: Model.Ref.make({ providerID, id: Model.ID.make("gpt-test") }),
    kind: "primary",
    request: new Request("https://kong.example.com/openai/chat/completions", { method: "POST" }),
    response,
  })
  return { status: event.response.status, body: yield* Effect.promise(() => event.response.json()) }
})

describe("KongPlugin", () => {
  // Discovery can't reach the gateway, as for one that is down or a proxy before its sign-in, so the provider has no
  // name of its own yet.
  it.effect("names the provider config lists after its integration before discovery succeeds", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const providers = yield* Provider.Service
        yield* configure({ kong: { settings: { baseURL: "http://127.0.0.1:9/openai" } } })
        yield* install({ config: true })
        expect((yield* providers.available()).find((provider) => provider.id === providerID)?.name).toBe(
          "Kong AI Gateway",
        )
      }),
    ),
  )

  it.effect("is registered", () =>
    Effect.sync(() => expect(ProviderPlugins.map((item) => item.id)).toContain("opencode.provider.kong")),
  )

  it.effect("asks only for the route URL and the key, and only for the key when something sets the route", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const kong = yield* gateway
        const integrations = yield* Integration.Service
        const bus = yield* Bus.Service
        yield* configure()
        yield* install()

        expect((yield* integrations.get(integrationID))?.methods).toEqual([
          {
            type: "key",
            label: "Kong API key",
            form: [expect.objectContaining({ key: "baseURL", required: true, format: "uri" })],
          },
          { type: "env", names: ["KONG_API_KEY"] },
        ])

        // Managed config that names the route leaves only the key to ask for.
        yield* configure({ kong: { settings: { baseURL: kong.route } } })
        yield* bus.publish(Event.Updated, {})
        const methods = yield* eventually(
          integrations.get(integrationID).pipe(Effect.map((integration) => integration?.methods ?? [])),
          (list) => list[0]?.type === "key" && list[0].form === undefined,
        )
        expect(methods).toEqual([
          { type: "key", label: "Kong API key" },
          { type: "env", names: ["KONG_API_KEY"] },
        ])
      }),
    ),
  )

  it.effect("discovers the route's models with the key in Kong's apikey header and fills them from models.dev", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const kong = yield* gateway
        const providers = yield* Provider.Service
        kong.state.key = { header: "apikey", value: "kong-key" }
        yield* configure()
        // Entered in /connect with a trailing slash.
        yield* connect("kong-key", { baseURL: `${kong.route}/` })
        yield* install()

        const gpt = yield* model("gpt-test")
        expect(kong.state.requests[0]?.path).toBe("/openai/models")
        expect(kong.state.requests[0]?.headers.get("apikey")).toBe("kong-key")
        expect(kong.state.requests[0]?.headers.has("authorization")).toBe(false)
        expect(yield* providers.get(providerID)).toMatchObject({
          name: "Kong AI Gateway",
          integrationID,
          package: "@opencode/ai/providers/openai-compatible",
          activation: "enabled",
          settings: { baseURL: kong.route, provider: "kong" },
        })
        expect(gpt).toMatchObject({
          modelID: "gpt-test",
          name: "GPT Test",
          family: "gpt",
          // Kong speaks chat completions upstream, so the catalog's PDF input and freeform tools are left out.
          capabilities: { tools: true, input: ["text", "image"], output: ["text"] },
          limit: { context: 400_000, output: 128_000 },
          cost: [],
        })
        expect(gpt?.capabilities.freeform).toBeUndefined()
        expect(gpt?.variants.map((variant): string => variant.id)).toEqual(["low", "medium", "high"])
        // A provider prefix finds the model in that provider's catalog.
        expect(yield* model("anthropic/claude-test")).toMatchObject({
          name: "Claude Test",
          limit: { context: 200_000, output: 64_000 },
        })
        // An ID models.dev doesn't know gets the defaults a hand-written config model gets.
        expect(yield* model("house-model")).toMatchObject({
          name: "house-model",
          capabilities: Model.Capabilities.default(),
          limit: { context: 200_000, output: 32_000 },
        })
        expect(yield* modelIDs).toEqual(["anthropic/claude-test", "gpt-test", "house-model"])
      }),
    ),
  )

  it.effect("sends the key in Kong's apikey header and leaves other tokens alone", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const kong = yield* gateway
        yield* configure()
        yield* connect("kong-key", { baseURL: kong.route })
        yield* install()
        yield* model("gpt-test")

        const moved = yield* chatRequest({ authorization: "Bearer kong-key", "content-type": "application/json" })
        expect(moved.get("apikey")).toBe("kong-key")
        expect(moved.has("authorization")).toBe(false)
        expect(moved.get("content-type")).toBe("application/json")

        // A session that resolved its model before a switch to another key still sends the key it resolved.
        yield* connect("second-key", { baseURL: kong.route })
        expect((yield* chatRequest({ authorization: "Bearer kong-key" })).get("apikey")).toBe("kong-key")
        expect((yield* chatRequest({ authorization: "Bearer second-key" })).get("apikey")).toBe("second-key")

        // A token from the provider's headers, such as a company sign-in, is not a saved key and stays.
        const kept = yield* chatRequest({ authorization: "Bearer company-token" })
        expect(kept.get("authorization")).toBe("Bearer company-token")
        expect(kept.has("apikey")).toBe(false)
      }),
    ),
  )

  it.effect("keeps configured values over models.dev and authenticates discovery with the configured headers", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const kong = yield* gateway
        const models = yield* Model.Service
        kong.state.key = { header: "authorization", value: "Bearer company-token" }
        kong.state.models = { status: 404, body: { message: "no Route matched with those values" } }
        yield* configure({
          kong: {
            settings: { baseURL: kong.route },
            headers: { Authorization: "Bearer company-token", "X-Team": "payments" },
            models: {
              "gpt-test": { name: "Pinned GPT", limit: { output: 1_000 } },
              fast: { modelID: "claude-test" },
            },
          },
        })
        yield* install({ config: true })

        const pinned = yield* eventually(
          models.get(providerID, Model.ID.make("gpt-test")),
          (model) => model?.limit.context === 400_000,
        )
        yield* eventually(
          Effect.sync(() => kong.state.requests.length),
          (count) => count > 0,
        )
        expect(kong.state.requests.at(-1)?.headers.get("authorization")).toBe("Bearer company-token")
        expect(kong.state.requests.at(-1)?.headers.get("x-team")).toBe("payments")
        expect(pinned).toMatchObject({
          name: "Pinned GPT",
          capabilities: { tools: true, input: ["text", "image"] },
          limit: { context: 400_000, output: 1_000 },
        })
        expect(yield* models.get(providerID, Model.ID.make("fast"))).toMatchObject({
          modelID: "claude-test",
          name: "Claude Test",
          limit: { context: 200_000, output: 64_000 },
        })
        // No key is saved, so nothing is moved out of Authorization.
        expect((yield* chatRequest({ authorization: "Bearer company-token" })).get("authorization")).toBe(
          "Bearer company-token",
        )
      }),
    ),
  )

  it.effect("connects from the environment from the first request", () =>
    Effect.gen(function* () {
      const kong = yield* gateway
      yield* withEnv({ KONG_BASE_URL: `${kong.route}/chat/completions`, KONG_API_KEY: "env-key" }, () =>
        Effect.gen(function* () {
          kong.state.key = { header: "apikey", value: "env-key" }
          yield* configure()
          yield* install()

          expect(yield* model("gpt-test")).toBeDefined()
          // The env method is registered before the first discovery, so even that one sends the key.
          expect(kong.state.requests[0]?.path).toBe("/openai/models")
          expect(kong.state.requests[0]?.headers.get("apikey")).toBe("env-key")
          expect((yield* chatRequest({ authorization: "Bearer env-key" })).get("apikey")).toBe("env-key")
        }),
      )
    }),
  )

  it.effect("explains Kong's refusals and leaves upstream errors as they are", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const kong = yield* gateway
        yield* configure()
        yield* connect("kong-key", { baseURL: kong.route })
        yield* install()
        yield* model("gpt-test")

        const refusedKey = yield* chatResponse(
          Response.json(
            { message: "Unauthorized", request_id: "abc" },
            { status: 401, headers: { "content-length": "44" } },
          ),
        )
        expect(refusedKey.status).toBe(401)
        expect(refusedKey.body).toMatchObject({
          error: { message: expect.stringContaining("Kong AI Gateway refused the request: Unauthorized.") },
        })
        // A caller Kong knows but may not use this model, such as an ACL on the model's groups, needs access, not a new key.
        const denied = yield* chatResponse(
          Response.json({ message: "You cannot consume this service", request_id: "abc" }, { status: 403 }),
        )
        expect(denied.status).toBe(403)
        expect(denied.body).toEqual({
          error: { message: "Kong AI Gateway denied access to this model: You cannot consume this service." },
        })
        const unread = yield* chatResponse(
          Response.json({ error: { message: "request body doesn't contain valid prompts" } }, { status: 400 }),
        )
        expect(unread.body).toMatchObject({
          error: { message: expect.stringContaining("max_request_body_size") },
        })
        // The upstream's own refusal, passed through by AI Proxy, is about Kong's upstream key, not the user's.
        const upstream = yield* chatResponse(
          Response.json({ error: { message: "Incorrect API key provided" } }, { status: 401 }),
        )
        expect(upstream.body).toEqual({ error: { message: "Incorrect API key provided" } })
      }),
    ),
  )

  it.effect("authenticates the first discovery from config, before config's plugin applies it", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const kong = yield* gateway
        kong.state.key = { header: "apikey", value: "config-key" }
        yield* configure({
          kong: { settings: { baseURL: kong.route, apiKey: "config-key" }, headers: { "X-Team": "payments" } },
        })
        yield* install()

        expect(yield* model("gpt-test")).toBeDefined()
        expect(kong.state.requests[0]?.headers.get("apikey")).toBe("config-key")
        expect(kong.state.requests[0]?.headers.get("x-team")).toBe("payments")
        // Chat sends the configured key as a bearer token, which goes in the apikey header too.
        expect((yield* chatRequest({ authorization: "Bearer config-key" })).get("apikey")).toBe("config-key")
      }),
    ),
  )

  it.effect("keeps sending the key as a bearer token for a provider written with its own package", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const kong = yield* gateway
        // A `providers.kong` written by hand before Kong was built in, for a route that takes a bearer token.
        yield* configure({
          kong: {
            package: "@opencode/ai/providers/openai-compatible",
            settings: { baseURL: kong.route, apiKey: "config-key" },
            models: { "gpt-test": {} },
          },
        })
        yield* install({ config: true })
        yield* model("gpt-test")

        const configured = yield* chatRequest({ authorization: "Bearer config-key" })
        expect(configured.get("authorization")).toBe("Bearer config-key")
        expect(configured.has("apikey")).toBe(false)

        // So does a key saved in /connect, which offered "Manually enter API Key" for such a provider.
        yield* connect("saved-key")
        const saved = yield* chatRequest({ authorization: "Bearer saved-key" })
        expect(saved.get("authorization")).toBe("Bearer saved-key")
        expect(saved.has("apikey")).toBe(false)
      }),
    ),
  )

  it.effect("discovers with a bearer token for a provider written with its own package", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const kong = yield* gateway
        kong.state.key = { header: "authorization", value: "Bearer config-key" }
        yield* configure({
          kong: {
            package: "@opencode/ai/providers/openai-compatible",
            settings: { baseURL: kong.route, apiKey: "config-key" },
          },
        })
        yield* install({ config: true })

        expect(yield* model("house-model")).toBeDefined()
        expect(kong.state.requests[0]?.headers.has("apikey")).toBe(false)
      }),
    ),
  )

  it.effect("serves configured models with Kong's package before the first discovery ends", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const providers = yield* Provider.Service
        const models = yield* Model.Service
        // Nothing listens there, so discovery keeps retrying and, under the test clock, never finishes.
        yield* configure({
          kong: { settings: { baseURL: "http://127.0.0.1:9/openai" }, models: { "gpt-test": {} } },
        })
        yield* install({ config: true })

        const provider = yield* eventually(
          providers.get(providerID),
          (item) => item?.package !== undefined && item.package !== "",
        )
        expect(provider).toMatchObject({
          package: "@opencode/ai/providers/openai-compatible",
          settings: { baseURL: "http://127.0.0.1:9/openai" },
        })
        expect(yield* models.get(providerID, Model.ID.make("gpt-test"))).toMatchObject({ name: "GPT Test" })
      }),
    ),
  )

  it.effect("keeps the last model list while the gateway is unavailable", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const kong = yield* gateway
        yield* configure()
        yield* connect("kong-key", { baseURL: kong.route })
        yield* install()
        yield* model("gpt-test")

        kong.state.models = { status: 503, body: { message: "unavailable" } }
        const before = kong.state.requests.length
        yield* TestClock.adjust("10 minutes")
        // The shared cache retries a 503 three times before keeping its last good value.
        yield* advance(() => kong.state.requests.length - before >= 4)
        yield* drain
        expect(yield* modelIDs).toEqual(["anthropic/claude-test", "gpt-test", "house-model"])
      }),
    ),
  )

  it.effect("asks for a new key when Kong rejects one that worked", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const kong = yield* gateway
        const integrations = yield* Integration.Service
        kong.state.key = { header: "apikey", value: "kong-key" }
        yield* configure()
        yield* connect("kong-key", { baseURL: kong.route })
        yield* install()
        yield* model("gpt-test")

        kong.state.key = { header: "apikey", value: "kong-new" }
        yield* TestClock.adjust("10 minutes")
        const integration = yield* eventually(integrations.get(integrationID), (value) =>
          Boolean(value?.connections.some((connection) => "status" in connection && connection.status !== undefined)),
        )
        expect(integration?.connections[0]).toMatchObject({
          status: {
            status: "needs_auth",
            message: "Kong rejected the API key (HTTP 401): Invalid authentication credentials",
          },
        })
        expect(yield* eventually(modelIDs, (ids) => ids.length === 0)).toEqual([])

        yield* connect("kong-new", { baseURL: kong.route })
        yield* model("gpt-test")
      }),
    ),
  )

  it.live("authenticates discovery with the identity the provider names, as chat does", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const kong = yield* gateway
        kong.state.key = { header: "authorization", value: "Bearer corp-token" }
        yield* configure(
          {
            kong: {
              identity: "corp",
              settings: { baseURL: kong.route },
              headers: { "X-Tenant": "platform" },
            },
          },
          {
            identities: {
              corp: {
                type: "command",
                name: "Corp SSO",
                command: [process.execPath, "-e", "process.stdout.write('corp-token')"],
              },
            },
          },
        )
        // Chat ignores a saved key once the provider names an identity, so discovery must too.
        yield* connect("kong-key", { baseURL: kong.route })
        yield* install()

        expect(yield* model("gpt-test")).toBeDefined()
        expect(kong.state.requests[0]?.headers.get("authorization")).toBe("Bearer corp-token")
        expect(kong.state.requests[0]?.headers.get("x-tenant")).toBe("platform")
        expect(kong.state.requests[0]?.headers.has("apikey")).toBe(false)
      }),
    ),
  )

  for (const headers of identityHeaders("corp-token"))
    it.live(`sends chat's identity headers in discovery with ${Object.keys(headers.configured)[0]}`, () =>
      withEnv(unset, () =>
        Effect.gen(function* () {
          const kong = yield* gateway
          yield* configure(
            { kong: { identity: "corp", settings: { baseURL: kong.route }, headers: headers.configured } },
            {
              identities: {
                corp: {
                  type: "command",
                  name: "Corp SSO",
                  command: [process.execPath, "-e", "process.stdout.write('corp-token')"],
                },
              },
            },
          )
          yield* install({ config: true })
          yield* model("gpt-test")

          const names = ["authorization", "x-corp-token", "apikey"]
          const chat = pick(yield* chatHeaders(providerID, "gpt-test"), names)
          expect(chat).toEqual(headers.sent)
          expect(pick(kong.state.requests[0]?.headers, names)).toEqual(chat)
        }),
      ),
    )

  it.live("drops the discovered models while the provider's identity is signed out", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const kong = yield* gateway
        const credentials = yield* Credential.Service
        const integrations = yield* Integration.Service
        const identity = { issuer: "https://sso.corp.test", client_id: "opencode" }
        kong.state.key = { header: "authorization", value: "Bearer corp-token" }
        yield* configure(
          {
            kong: {
              identity: "corp",
              settings: { baseURL: kong.route },
              models: { "team-model": { name: "Team model" } },
            },
          },
          { identities: { corp: { type: "oidc", name: "Corp SSO", ...identity } } },
        )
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
        yield* install({ config: true, identities: true })
        expect(yield* model("gpt-test")).toBeDefined()

        // Only the discovered models go; the one written in config stays.
        yield* integrations.connection.remove(stored.id)
        expect(yield* eventually(modelIDs, (ids) => ids.length === 1)).toEqual(["team-model"])

        yield* signedIn
        expect(yield* model("gpt-test")).toBeDefined()
      }),
    ),
  )

  it.effect("offers only the identity's sign-in in /connect when the provider names one", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const kong = yield* gateway
        const integrations = yield* Integration.Service
        yield* configure(
          { kong: { identity: "corp", settings: { baseURL: kong.route } } },
          {
            identities: { corp: { type: "oidc", name: "Corp SSO", issuer: "https://sso.corp.test", client_id: "x" } },
          },
        )
        yield* install({ config: true, identities: true })

        expect(yield* integrations.get(integrationID)).toMatchObject({
          name: "Kong AI Gateway",
          methods: [{ type: "oauth", label: "Sign in with Corp SSO" }],
        })
      }),
    ),
  )
})
