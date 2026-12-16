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
import { PortkeyPlugin } from "@opencode/core/plugin/provider/portkey"
import { Provider } from "@opencode/core/provider"
import { Session } from "@opencode/core/session"
import { Document, Event, Info } from "@opencode/schema/config"
import { Money } from "@opencode/schema/money"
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
const providerID = Provider.ID.make("portkey")
const integrationID = Integration.ID.make("portkey")
const decode = Schema.decodeUnknownSync(Info)
const unset = { PORTKEY_API_KEY: undefined, PORTKEY_BASE_URL: undefined }

// What `GET /v1/models` lists for a workspace's Model Catalog, as Portkey documents it.
const listed = [
  { id: "@openai-prod/gpt-4o", slug: "gpt-4o", canonical_slug: "gpt-4o", object: "model" },
  { id: "@openai-prod/o3", slug: "o3", canonical_slug: "o3", object: "model" },
  { id: "@anthropic-prod/claude-sonnet-4-5", slug: "claude-sonnet-4-5", object: "model" },
  { id: "@openai-prod/text-embedding-3-small", slug: "text-embedding-3-small", object: "model" },
  { id: "@vllm-local/qwen-coder", slug: "qwen-coder", object: "model" },
  { id: "@vllm-local/bge-embed", object: "model" },
  { object: "model" },
]

type Reply = { readonly status: number; readonly body: unknown }

const gateway = Effect.acquireRelease(
  Effect.sync(() => {
    const state = {
      // Replaces the paged catalog when set.
      reply: undefined as Reply | undefined,
      headers: [] as Headers[],
      urls: [] as URL[],
    }
    const server = Bun.serve({
      port: 0,
      fetch: (request) => {
        const url = new URL(request.url)
        state.urls.push(url)
        state.headers.push(request.headers)
        if (url.pathname !== "/v1/models") return new Response(null, { status: 404 })
        // Portkey reads the key from its own header, or from a bearer token without it. `x-corp-token` stands in for a
        // proxy in front of it that reads a header of its own.
        if (["x-portkey-api-key", "authorization", "x-corp-token"].every((name) => !request.headers.has(name)))
          return Response.json({ status: "failure", message: "Portkey API Key Not Found" }, { status: 401 })
        if (state.reply) return Response.json(state.reply.body, { status: state.reply.status })
        // Two to a page, so discovery has to follow `total`.
        const offset = Number(url.searchParams.get("offset") ?? 0)
        return Response.json({ object: "list", total: listed.length, data: listed.slice(offset, offset + 2) })
      },
    })
    return { state, origin: server.url.origin, server }
  }),
  ({ server }) => Effect.promise(() => server.stop(true)),
)

const price = (value: number) => Money.USDPerMillionTokens.make(value)

// A slice of models.dev: the maker's entries, and a reseller that serves GPT-4o with smaller limits and other prices.
const catalog = Effect.fn(function* () {
  const plugin = yield* Plugin.Service
  const host = yield* PluginHost.make(plugin, "test")
  const model = (provider: string, id: string, patch: Partial<Model.Info>): Model.Info => ({
    ...Model.Info.default(Provider.ID.make(provider), Model.ID.make(id)),
    ...patch,
  })
  yield* host.provider.transform((editor) => {
    editor.add({
      info: {
        ...Provider.Info.empty(Provider.ID.make("reseller")),
        package: "@opencode/ai/providers/openai-compatible",
      },
      models: [model("reseller", "gpt-4o", { name: "GPT-4o (reseller)", limit: { context: 64_000, output: 4_096 } })],
    })
    editor.add({
      info: { ...Provider.Info.empty(Provider.ID.make("openai")), package: "@opencode/ai/providers/openai" },
      models: [
        model("openai", "gpt-4o", {
          name: "GPT-4o",
          family: Model.Family.make("gpt"),
          capabilities: { tools: true, input: ["text", "image"], output: ["text"], temperature: true },
          limit: { context: 128_000, output: 16_384 },
          cost: [{ input: price(2.5), output: price(10), cache: { read: price(1.25), write: price(0) } }],
          time: { released: 1_715_558_400_000 },
        }),
        model("openai", "o3", {
          name: "o3",
          capabilities: { tools: true, input: ["text", "image"], output: ["text"] },
          limit: { context: 200_000, output: 100_000 },
          variants: [{ id: Model.VariantID.make("high") }],
        }),
        model("openai", "text-embedding-3-small", { name: "Embedding", type: "embedding" }),
      ],
    })
    editor.add({
      info: { ...Provider.Info.empty(Provider.ID.make("anthropic")), package: "@opencode/ai/providers/anthropic" },
      models: [
        model("anthropic", "claude-sonnet-4-5", {
          name: "Claude Sonnet 4.5",
          capabilities: { tools: true, input: ["text", "image", "pdf"], output: ["text"] },
          limit: { context: 200_000, output: 64_000 },
          variants: [{ id: Model.VariantID.make("high") }],
        }),
      ],
    })
  })
})

// The flag is off outside local and dev builds, so each test turns it on the way a user would.
const configure = Effect.fn(function* (providers?: unknown, flag = true) {
  const config = yield* Config.Test
  yield* config.setEntries([
    new Document({
      type: "document",
      info: decode({ experimental: { portkey: flag }, ...(providers ? { providers } : {}) }),
    }),
  ])
})

// A command identity whose token stands in for a Portkey Enterprise JWT.
const commandIdentity = {
  type: "command",
  name: "Corp SSO",
  command: [process.execPath, "-e", "process.stdout.write('corp-jwt')"],
}

const configureIdentity = Effect.fn(function* (portkey: Record<string, unknown>, identity: unknown = commandIdentity) {
  const config = yield* Config.Test
  yield* config.setEntries([
    new Document({
      type: "document",
      info: decode({
        experimental: { portkey: true },
        identities: { corp: identity },
        providers: { portkey },
      }),
    }),
  ])
})

const install = Effect.fn(function* () {
  const plugin = yield* Plugin.Service
  yield* PortkeyPlugin.effect(yield* PluginHost.make(plugin, "test"))
})

// Built-in provider plugins activate before config's, as they do in the app, so the first discovery can run before
// config has added its headers to the catalog.
const installWithConfig = Effect.fn(function* (urls: readonly unknown[]) {
  yield* install()
  yield* eventually(
    Effect.sync(() => urls.length),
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

describe("PortkeyPlugin", () => {
  // Discovery can't reach the gateway, as for one that is down or a proxy before its sign-in, so the provider has no
  // name of its own yet.
  it.effect("names the provider config lists after its integration before discovery succeeds", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const providers = yield* Provider.Service
        yield* configure({ portkey: { settings: { baseURL: "http://127.0.0.1:9/v1" } } })
        yield* install()
        yield* ConfigProviderPlugin.Plugin.effect(yield* PluginHost.make(yield* Plugin.Service, "test"))
        expect((yield* providers.available()).find((provider) => provider.id === providerID)?.name).toBe("Portkey")
      }),
    ),
  )

  it.effect("is registered", () =>
    Effect.sync(() => expect(ProviderPlugins.map((item) => item.id)).toContain("opencode.provider.portkey")),
  )

  it.effect("offers a key method with an optional gateway URL", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const integrations = yield* Integration.Service
        yield* configure()
        yield* install()

        expect(yield* integrations.get(integrationID)).toMatchObject({
          name: "Portkey",
          methods: [
            { type: "key", label: "Portkey API key", form: [{ type: "string", key: "baseURL" }] },
            { type: "env", names: ["PORTKEY_API_KEY"] },
          ],
        })
        const method = (yield* integrations.get(integrationID))?.methods[0]
        expect(method?.type === "key" ? method.form?.[0] : undefined).not.toHaveProperty("required")
      }),
    ),
  )

  it.effect("discovers the catalog's chat models with models.dev's limits, capabilities and prices", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const portkey = yield* gateway
        const providers = yield* Provider.Service
        yield* configure()
        yield* catalog()
        // Entered in /connect with `/v1` and a trailing slash, as Portkey spells its gateway URL.
        yield* connect("pk-workspace", `${portkey.origin}/v1/`)
        yield* install()

        const gpt = yield* discoveredModel("@openai-prod/gpt-4o")
        expect(portkey.state.urls.map((url) => `${url.pathname}${url.search}`)).toEqual([
          "/v1/models",
          "/v1/models?offset=2",
          "/v1/models?offset=4",
          "/v1/models?offset=6",
        ])
        expect(portkey.state.headers[0]?.get("x-portkey-api-key")).toBe("pk-workspace")
        expect(portkey.state.headers[0]?.get("authorization")).toBe("Bearer pk-workspace")
        expect(yield* providers.get(providerID)).toMatchObject({
          name: "Portkey",
          integrationID,
          package: "@opencode/ai/providers/openai-compatible",
          activation: "enabled",
          settings: { baseURL: `${portkey.origin}/v1`, provider: "portkey" },
        })
        // The maker's entry wins over a reseller's.
        expect(gpt).toMatchObject({
          modelID: "@openai-prod/gpt-4o",
          name: "GPT-4o (@openai-prod)",
          family: "gpt",
          capabilities: { tools: true, input: ["text", "image"], output: ["text"], temperature: true },
          limit: { context: 128_000, output: 16_384 },
          cost: [{ input: 2.5, output: 10, cache: { read: 1.25, write: 0 } }],
          time: { released: 1_715_558_400_000 },
          variants: [],
        })
        expect((yield* discoveredModel("@openai-prod/o3"))?.variants.map((variant): string => variant.id)).toEqual([
          "low",
          "medium",
          "high",
        ])
        expect(yield* discoveredModel("@anthropic-prod/claude-sonnet-4-5")).toMatchObject({
          name: "Claude Sonnet 4.5 (@anthropic-prod)",
          capabilities: { input: ["text", "image", "pdf"] },
          limit: { context: 200_000, output: 64_000 },
          compatibility: { cacheFormat: "anthropic" },
          variants: [],
        })
        // models.dev doesn't know it, so tools stay on and images off.
        expect(yield* discoveredModel("@vllm-local/qwen-coder")).toMatchObject({
          name: "@vllm-local/qwen-coder",
          capabilities: { tools: true, input: ["text"], output: ["text"] },
          cost: [],
        })
        expect(yield* modelIDs).toEqual([
          "@anthropic-prod/claude-sonnet-4-5",
          "@openai-prod/gpt-4o",
          "@openai-prod/o3",
          "@vllm-local/qwen-coder",
        ])
      }),
    ),
  )

  it.effect("sends the key in Portkey's header on chat requests unless the headers set one", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        yield* configure()
        yield* install()
        const hooks = yield* PluginHooks.Service
        const send = (headers: Record<string, string>) =>
          hooks
            .trigger("session", "http.request", {
              sessionID: Session.ID.make("ses_portkey"),
              agent: Agent.ID.make("build"),
              model: Model.Ref.make({ providerID, id: Model.ID.make("@openai-prod/gpt-4o") }),
              kind: "primary" as const,
              request: new Request("https://api.portkey.ai/v1/chat/completions", { method: "POST", headers }),
            })
            .pipe(Effect.map((event) => Object.fromEntries(event.request.headers)))

        expect(yield* send({ authorization: "Bearer pk-stored" })).toEqual({
          authorization: "Bearer pk-stored",
          "x-portkey-api-key": "pk-stored",
        })
        // A header config or an identity filled in, such as an Enterprise JWT, is left as it is.
        expect(yield* send({ authorization: "Bearer pk-stored", "x-portkey-api-key": "corp-jwt" })).toEqual({
          authorization: "Bearer pk-stored",
          "x-portkey-api-key": "corp-jwt",
        })
        expect(yield* send({ "x-portkey-api-key": "corp-jwt" })).toEqual({ "x-portkey-api-key": "corp-jwt" })
      }),
    ),
  )

  it.effect("asks for a new key when Portkey rejects it", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const portkey = yield* gateway
        const integrations = yield* Integration.Service
        portkey.state.reply = { status: 401, body: { status: "failure", message: "Invalid API Key" } }
        yield* configure()
        yield* connect("pk-revoked", portkey.origin)
        yield* install()

        const integration = yield* eventually(integrations.get(integrationID), (value) =>
          Boolean(value?.connections.some((connection) => "status" in connection && connection.status !== undefined)),
        )
        expect(integration?.connections[0]).toMatchObject({
          status: { status: "needs_auth", message: "Portkey rejected the API key (HTTP 401): Invalid API Key" },
        })
        expect(yield* modelIDs).toEqual([])

        portkey.state.reply = undefined
        yield* connect("pk-new", portkey.origin)
        yield* discoveredModel("@openai-prod/gpt-4o")
      }),
    ),
  )

  it.effect("authenticates discovery with the provider's configured headers alone", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const portkey = yield* gateway
        yield* configure({
          portkey: {
            settings: { baseURL: portkey.origin },
            headers: { "x-portkey-api-key": "pk-header", "x-portkey-config": "pc-routing" },
          },
        })
        yield* installWithConfig(portkey.state.urls)

        yield* discoveredModel("@openai-prod/gpt-4o")
        const sent = portkey.state.headers.at(-1)
        expect(sent?.get("x-portkey-api-key")).toBe("pk-header")
        expect(sent?.get("x-portkey-config")).toBe("pc-routing")
        expect(sent?.has("authorization")).toBe(false)
      }),
    ),
  )

  it.effect("authenticates the first discovery from config, before config's plugin applies it", () =>
    withEnv({ ...unset, CORP_PORTKEY_KEY: "pk-env-list" }, () =>
      Effect.gen(function* () {
        const portkey = yield* gateway
        yield* configure({
          portkey: {
            env: ["CORP_PORTKEY_KEY"],
            settings: { baseURL: portkey.origin },
            headers: { "x-portkey-config": "pc-routing" },
          },
        })
        yield* install()

        yield* discoveredModel("@openai-prod/gpt-4o")
        expect(portkey.state.headers[0]?.get("x-portkey-api-key")).toBe("pk-env-list")
        expect(portkey.state.headers[0]?.get("x-portkey-config")).toBe("pc-routing")
      }),
    ),
  )

  it.live("authenticates discovery with the identity the provider names, as chat does", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const portkey = yield* gateway
        const credentials = yield* Credential.Service
        yield* configureIdentity({
          identity: "corp",
          settings: { baseURL: portkey.origin },
          headers: { "x-portkey-config": "pc-routing" },
        })
        // Chat ignores a saved key once the provider names an identity, so discovery must too.
        yield* credentials.create({ integrationID, value: Credential.Key.make({ type: "key", key: "pk-saved" }) })
        yield* install()

        yield* discoveredModel("@openai-prod/gpt-4o")
        const sent = portkey.state.headers[0]
        expect(sent?.get("authorization")).toBe("Bearer corp-jwt")
        expect(sent?.get("x-portkey-api-key")).toBe("corp-jwt")
        expect(sent?.get("x-portkey-config")).toBe("pc-routing")
      }),
    ),
  )

  it.live("sends an identity's JWT in x-portkey-api-key alone when the header names it", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const portkey = yield* gateway
        yield* configureIdentity({
          identity: "corp",
          settings: { baseURL: portkey.origin },
          headers: { "x-portkey-api-key": "{identity:corp}" },
        })
        yield* install()

        yield* discoveredModel("@openai-prod/gpt-4o")
        // Chat sends a header that carries the identity's token instead of a bearer token.
        expect(portkey.state.headers[0]?.get("x-portkey-api-key")).toBe("corp-jwt")
        expect(portkey.state.headers[0]?.has("authorization")).toBe(false)
      }),
    ),
  )

  for (const headers of identityHeaders("corp-jwt"))
    it.live(`sends chat's identity headers in discovery with ${Object.keys(headers.configured)[0]}`, () =>
      withEnv(unset, () =>
        Effect.gen(function* () {
          const portkey = yield* gateway
          yield* configureIdentity({
            identity: "corp",
            settings: { baseURL: portkey.origin },
            headers: headers.configured,
          })
          yield* installWithConfig(portkey.state.urls)
          yield* discoveredModel("@openai-prod/gpt-4o")

          const names = ["authorization", "x-corp-token", "x-portkey-api-key"]
          const chat = pick(yield* chatHeaders(providerID, "@openai-prod/gpt-4o"), names)
          expect(chat).toEqual(headers.sent)
          expect(pick(portkey.state.headers[0], names)).toEqual(chat)
        }),
      ),
    )

  it.live("fills an identity's JWT into x-portkey-api-key without naming the identity, beside a saved key", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const portkey = yield* gateway
        const credentials = yield* Credential.Service
        yield* configureIdentity({
          settings: { baseURL: portkey.origin },
          headers: { "x-portkey-api-key": "{identity:corp}" },
        })
        yield* credentials.create({ integrationID, value: Credential.Key.make({ type: "key", key: "pk-saved" }) })
        yield* install()

        yield* discoveredModel("@openai-prod/gpt-4o")
        // As in chat: the saved key is the bearer token, and the hook leaves the filled header alone.
        expect(portkey.state.headers[0]?.get("x-portkey-api-key")).toBe("corp-jwt")
        expect(portkey.state.headers[0]?.get("authorization")).toBe("Bearer pk-saved")
      }),
    ),
  )

  it.live(
    "offers only the identity's sign-in and drops the models while it is signed out, keeping configured ones",
    () =>
      withEnv(unset, () =>
        Effect.gen(function* () {
          const portkey = yield* gateway
          const credentials = yield* Credential.Service
          const integrations = yield* Integration.Service
          const plugin = yield* Plugin.Service
          const identity = { issuer: "https://sso.corp.test", client_id: "opencode" }
          yield* configureIdentity(
            {
              identity: "corp",
              settings: { baseURL: portkey.origin },
              models: { "team-model": { name: "Team model" } },
            },
            { type: "oidc", name: "Corp SSO", ...identity },
          )
          const signedIn = credentials.create({
            integrationID: Identity.integrationID("corp"),
            value: Credential.OAuth.make({
              type: "oauth",
              methodID: Identity.METHOD,
              access: "corp-jwt",
              refresh: "corp-refresh",
              expires: Date.now() + 3_600_000,
              metadata: identity,
            }),
          })
          const stored = yield* signedIn
          yield* ConfigIdentityPlugin.Plugin.effect(yield* PluginHost.make(plugin, "test"))
          yield* install()
          yield* ConfigProviderPlugin.Plugin.effect(yield* PluginHost.make(plugin, "test"))

          expect((yield* integrations.get(integrationID))?.methods).toEqual([
            { id: Integration.MethodID.make("identity:corp"), type: "oauth", label: "Sign in with Corp SSO" },
          ])
          yield* discoveredModel("@openai-prod/gpt-4o")
          expect(portkey.state.headers.at(-1)?.get("x-portkey-api-key")).toBe("corp-jwt")

          yield* integrations.connection.remove(stored.id)
          expect(yield* eventually(modelIDs, (ids) => ids.length === 1)).toEqual(["team-model"])

          yield* signedIn
          yield* discoveredModel("@openai-prod/gpt-4o")
        }),
      ),
  )

  it.effect("keeps configured models over discovered ones and rediscovers when the config changes", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const portkey = yield* gateway
        const bus = yield* Bus.Service
        const models = yield* Model.Service
        const settings = (apiKey: string) => ({
          portkey: {
            settings: { baseURL: portkey.origin, apiKey },
            models: { "@openai-prod/gpt-4o": { name: "Pinned", limit: { output: 1_000 } }, "hand-listed": {} },
          },
        })
        yield* configure(settings("pk-config"))
        yield* catalog()
        yield* install()
        const plugin = yield* Plugin.Service
        yield* ConfigProviderPlugin.Plugin.effect(yield* PluginHost.make(plugin, "test"))

        yield* discoveredModel("@openai-prod/o3")
        expect(portkey.state.headers[0]?.get("x-portkey-api-key")).toBe("pk-config")
        expect(yield* models.get(providerID, Model.ID.make("@openai-prod/gpt-4o"))).toMatchObject({
          name: "Pinned",
          limit: { context: 128_000, output: 1_000 },
        })
        expect(yield* modelIDs).toContain("hand-listed")

        portkey.state.reply = { status: 200, body: { object: "list", data: [listed[0]] } }
        yield* configure(settings("pk-rotated"))
        yield* bus.publish(Event.Updated, {})
        yield* eventually(modelIDs, (ids) => !ids.includes("@openai-prod/o3"))
        expect(portkey.state.headers.at(-1)?.get("x-portkey-api-key")).toBe("pk-rotated")
        expect(yield* modelIDs).toEqual(["@openai-prod/gpt-4o", "hand-listed"])
      }),
    ),
  )

  it.effect("keeps the last model list while the gateway is unavailable", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const portkey = yield* gateway
        yield* configure()
        yield* connect("pk-workspace", portkey.origin)
        yield* install()
        yield* discoveredModel("@openai-prod/gpt-4o")
        const before = yield* modelIDs

        portkey.state.reply = { status: 503, body: { status: "failure", message: "unavailable" } }
        const sent = portkey.state.urls.length
        yield* TestClock.adjust("10 minutes")
        // The shared cache retries a 503 three times before keeping its last good value.
        yield* advance(() => portkey.state.urls.length - sent >= 4)
        yield* drain
        expect(yield* modelIDs).toEqual(before)
      }),
    ),
  )

  it.effect("asks for a new key when Portkey revokes one that worked", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const portkey = yield* gateway
        const integrations = yield* Integration.Service
        yield* configure()
        yield* connect("pk-workspace", portkey.origin)
        yield* install()
        yield* discoveredModel("@openai-prod/gpt-4o")

        portkey.state.reply = { status: 401, body: { status: "failure", message: "Invalid API Key" } }
        yield* TestClock.adjust("10 minutes")
        const integration = yield* eventually(integrations.get(integrationID), (value) =>
          Boolean(value?.connections.some((connection) => "status" in connection && connection.status !== undefined)),
        )
        expect(integration?.connections[0]).toMatchObject({
          status: { status: "needs_auth", message: "Portkey rejected the API key (HTTP 401): Invalid API Key" },
        })
        expect(yield* eventually(modelIDs, (ids) => ids.length === 0)).toEqual([])

        portkey.state.reply = undefined
        yield* connect("pk-new", portkey.origin)
        yield* discoveredModel("@openai-prod/gpt-4o")
      }),
    ),
  )

  it.effect("connects from Portkey's environment variables", () =>
    Effect.gen(function* () {
      const portkey = yield* gateway
      yield* withEnv({ PORTKEY_BASE_URL: portkey.origin, PORTKEY_API_KEY: "pk-env" }, () =>
        Effect.gen(function* () {
          const integrations = yield* Integration.Service
          yield* configure()
          yield* install()

          yield* discoveredModel("@openai-prod/gpt-4o")
          expect(portkey.state.headers[0]?.get("x-portkey-api-key")).toBe("pk-env")
          expect((yield* integrations.get(integrationID))?.methods[0]).toEqual({
            type: "key",
            label: "Portkey API key",
          })
        }),
      )
    }),
  )

  it.effect("stays idle without a key or a gateway of its own", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const providers = yield* Provider.Service
        yield* configure()
        yield* install()
        yield* drain

        expect(yield* providers.get(providerID)).toBeUndefined()
      }),
    ),
  )

  it.effect("does nothing while its flag is off", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const portkey = yield* gateway
        const integrations = yield* Integration.Service
        const hooks = yield* PluginHooks.Service
        yield* configure({ portkey: { settings: { baseURL: portkey.origin, apiKey: "pk-config" } } }, false)
        yield* install()
        yield* drain

        expect(yield* integrations.get(integrationID)).toBeUndefined()
        expect(yield* hooks.has("session", "http.request", providerID)).toBe(false)
        expect(portkey.state.urls).toEqual([])
      }),
    ),
  )
})
