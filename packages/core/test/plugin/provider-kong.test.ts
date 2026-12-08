import { Agent } from "@opencode/core/agent"
import { Bus } from "@opencode/core/bus"
import { Config } from "@opencode/core/config"
import { ConfigProviderPlugin } from "@opencode/core/config/plugin/provider"
import { Credential } from "@opencode/core/credential"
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
import { withEnv } from "../fixture/env"
import { drain } from "../lib/clock"
import { eventually } from "../lib/eventually"
import { testEffect } from "../lib/effect"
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

// The flag is off outside local and dev builds, so each test turns it on the way a user would.
const configure = Effect.fn(function* (providers?: unknown, flag = true) {
  const config = yield* Config.Test
  yield* config.setEntries([
    new Document({
      type: "document",
      info: decode({ experimental: { kong: flag }, ...(providers ? { providers } : {}) }),
    }),
  ])
})

const install = Effect.fn(function* (options?: { readonly config?: boolean }) {
  const plugin = yield* Plugin.Service
  yield* Catalog.effect(yield* PluginHost.make(plugin, "test"))
  yield* KongPlugin.effect(yield* PluginHost.make(plugin, "test"))
  // Built-in provider plugins activate before config's, as they do in the app.
  if (options?.config) yield* ConfigProviderPlugin.Plugin.effect(yield* PluginHost.make(plugin, "test"))
})

const connect = Effect.fn(function* (key: string, metadata: Record<string, string>) {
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
  it.effect("is registered", () =>
    Effect.sync(() => expect(ProviderPlugins.map((item) => item.id)).toContain("opencode.provider.kong")),
  )

  it.effect("offers an API key with the key-auth header and asks for the route only when nothing sets it", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const kong = yield* gateway
        const integrations = yield* Integration.Service
        const bus = yield* Bus.Service
        yield* configure()
        yield* install()

        expect(yield* integrations.get(integrationID)).toMatchObject({
          name: "Kong AI Gateway",
          methods: [
            {
              type: "key",
              label: "Kong API key",
              form: [{ key: "baseURL", required: true }, { key: "keyHeader", default: "apikey" }, { key: "models" }],
            },
            { type: "env", names: ["KONG_API_KEY"] },
          ],
        })

        // Managed config that names the route and its models leaves only the key and its header to ask for.
        yield* configure({ kong: { settings: { baseURL: kong.route }, models: { "gpt-test": {} } } })
        yield* bus.publish(Event.Updated, {})
        const methods = yield* eventually(
          integrations.get(integrationID).pipe(Effect.map((integration) => integration?.methods ?? [])),
          (list) => list[0]?.type === "key" && list[0].form?.length === 1,
        )
        expect(methods[0]).toMatchObject({ type: "key", form: [{ key: "keyHeader" }] })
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
        yield* connect("kong-key", { baseURL: `${kong.route}/`, keyHeader: "apikey" })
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

  it.effect("uses the models entered in /connect when the gateway lists none", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const kong = yield* gateway
        kong.state.models = { status: 404, body: { message: "no Route matched with those values" } }
        yield* configure()
        yield* connect("kong-key", { baseURL: kong.route, keyHeader: "X-API-Key", models: "gpt-test, house-model," })
        yield* install()

        expect(yield* model("gpt-test")).toMatchObject({ name: "GPT Test", limit: { context: 400_000 } })
        expect(yield* modelIDs).toEqual(["gpt-test", "house-model"])
        expect(kong.state.requests[0]?.headers.get("x-api-key")).toBe("kong-key")
      }),
    ),
  )

  it.effect("sends the key in the key-auth header and leaves other tokens alone", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const kong = yield* gateway
        yield* configure()
        yield* connect("kong-key", { baseURL: kong.route, keyHeader: "X-API-Key" })
        yield* install()
        yield* model("gpt-test")

        const moved = yield* chatRequest({ authorization: "Bearer kong-key", "content-type": "application/json" })
        expect(moved.get("x-api-key")).toBe("kong-key")
        expect(moved.has("authorization")).toBe(false)
        expect(moved.get("content-type")).toBe("application/json")

        // A session that resolved its model before a switch to another key still sends the key it resolved.
        yield* connect("second-key", { baseURL: kong.route, keyHeader: "apikey" })
        const stale = yield* chatRequest({ authorization: "Bearer kong-key" })
        expect(stale.get("x-api-key")).toBe("kong-key")
        expect((yield* chatRequest({ authorization: "Bearer second-key" })).get("apikey")).toBe("second-key")

        // A token from the provider's headers, such as a company sign-in, is not a saved key and stays.
        const kept = yield* chatRequest({ authorization: "Bearer company-token" })
        expect(kept.get("authorization")).toBe("Bearer company-token")
        expect(kept.has("x-api-key")).toBe(false)
      }),
    ),
  )

  it.effect("keeps a Bearer key when the key header is Authorization", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const kong = yield* gateway
        kong.state.key = { header: "authorization", value: "Bearer kong-key" }
        yield* configure()
        yield* connect("kong-key", { baseURL: kong.route, keyHeader: "Authorization" })
        yield* install()

        yield* model("gpt-test")
        const sent = yield* chatRequest({ authorization: "Bearer kong-key" })
        expect(sent.get("authorization")).toBe("Bearer kong-key")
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

        // Config lists the models before the first discovery ends; models.dev's values join them after it.
        const pinned = yield* eventually(
          models.get(providerID, Model.ID.make("gpt-test")),
          (model) => model?.limit.context === 400_000,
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

  it.effect("connects from the environment", () =>
    Effect.gen(function* () {
      const kong = yield* gateway
      yield* withEnv({ KONG_BASE_URL: `${kong.route}/chat/completions`, KONG_API_KEY: "env-key" }, () =>
        Effect.gen(function* () {
          kong.state.key = { header: "apikey", value: "env-key" }
          yield* configure()
          yield* install()

          expect(yield* model("gpt-test")).toBeDefined()
          expect(kong.state.requests[0]?.path).toBe("/openai/models")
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
        yield* connect("kong-key", { baseURL: kong.route, keyHeader: "apikey" })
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

  it.effect("leaves a hand-written kong provider alone when the flag is off", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const kong = yield* gateway
        const providers = yield* Provider.Service
        const integrations = yield* Integration.Service
        yield* configure(
          {
            kong: {
              name: "My Kong",
              package: "@opencode/ai/providers/openai-compatible",
              settings: { baseURL: kong.route },
              models: { "gpt-test": {} },
            },
          },
          false,
        )
        yield* install({ config: true })

        yield* eventually(modelIDs, (ids) => ids.length === 1)
        yield* drain
        expect(kong.state.requests).toEqual([])
        expect((yield* providers.get(providerID))?.name).toBe("My Kong")
        expect(yield* model("gpt-test")).toMatchObject({ name: "gpt-test", limit: { context: 200_000 } })
        expect((yield* integrations.get(integrationID))?.methods).toEqual([
          { type: "key", label: "Manually enter API Key" },
        ])
      }),
    ),
  )
})
