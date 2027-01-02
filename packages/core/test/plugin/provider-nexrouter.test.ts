import { Config } from "@opencode/core/config"
import { ConfigProviderPlugin } from "@opencode/core/config/plugin/provider"
import { Credential } from "@opencode/core/credential"
import { Integration } from "@opencode/core/integration"
import { Model } from "@opencode/core/model"
import { Plugin } from "@opencode/core/plugin"
import { PluginHost } from "@opencode/core/plugin/host"
import { ProviderPlugins } from "@opencode/core/plugin/provider"
import { NexRouterPlugin } from "@opencode/core/plugin/provider/nexrouter"
import { Provider } from "@opencode/core/provider"
import { define } from "@opencode/plugin/effect/plugin"
import { Document, Info } from "@opencode/schema/config"
import { describe, expect } from "bun:test"
import { Effect, Schema } from "effect"
import { TestClock } from "effect/testing"
import { withEnv } from "../fixture/env"
import { eventually } from "../lib/eventually"
import { testEffect } from "../lib/effect"
import { PluginTestLayer } from "./fixture"

const it = testEffect(PluginTestLayer)
const providerID = Provider.ID.make("nexrouter")
const integrationID = Integration.ID.make("nexrouter")
const decode = Schema.decodeUnknownSync(Info)
const unset = { NEXROUTER_API_KEY: undefined, NEXROUTER_BASE_URL: undefined }
// What NexRouter answers without a valid key.
const refused = { error: { message: "Invalid token", type: "authentication_error" } }

type Reply = { readonly status: number; readonly body: unknown }

// A NexRouter-shaped gateway: an OpenAI-style model list under `/v1/models`, behind a bearer key.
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
      key: undefined as string | undefined,
    }
    const server = Bun.serve({
      port: 0,
      fetch: (request) => {
        const path = new URL(request.url).pathname
        state.requests.push({ path, headers: request.headers })
        if (state.key && request.headers.get("authorization") !== `Bearer ${state.key}`)
          return Response.json(refused, { status: 401 })
        if (path !== "/v1/models") return Response.json(refused, { status: 404 })
        return Response.json(state.models.body, { status: state.models.status })
      },
    })
    return { state, server, origin: server.url.origin }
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

const configure = Effect.fn(function* (providers?: unknown) {
  const config = yield* Config.Test
  yield* config.setEntries([
    new Document({
      type: "document",
      info: decode({
        ...(providers ? { providers } : {}),
      }),
    }),
  ])
})

const install = Effect.fn(function* (options?: { readonly config?: boolean }) {
  const plugin = yield* Plugin.Service
  yield* Catalog.effect(yield* PluginHost.make(plugin, "test"))
  yield* NexRouterPlugin.effect(yield* PluginHost.make(plugin, "test"))
  // Built-in provider plugins activate before config's, as they do in the app.
  if (options?.config) yield* ConfigProviderPlugin.Plugin.effect(yield* PluginHost.make(plugin, "test"))
})

const connect = Effect.fn(function* (key: string) {
  const credentials = yield* Credential.Service
  yield* credentials.create({ integrationID, value: Credential.Key.make({ type: "key", key }) })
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

describe("NexRouterPlugin", () => {
  it.effect("is registered", () =>
    Effect.sync(() => expect(ProviderPlugins.map((item) => item.id)).toContain("opencode.provider.nexrouter")),
  )

  it.effect("asks only for the key in /connect, with the environment variable as the other method", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const integrations = yield* Integration.Service
        yield* configure()
        yield* install()

        expect((yield* integrations.get(integrationID))?.methods).toEqual([
          { type: "key", label: "NexRouter API key" },
          { type: "env", names: ["NEXROUTER_API_KEY"] },
        ])
      }),
    ),
  )

  it.effect("discovers the gateway's models with the saved key as a bearer token and fills them from models.dev", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const nex = yield* gateway
        const providers = yield* Provider.Service
        nex.state.key = "nex-key"
        yield* configure({ nexrouter: { settings: { baseURL: nex.origin } } })
        yield* connect("nex-key")
        yield* install()

        const gpt = yield* model("gpt-test")
        expect(nex.state.requests[0]?.path).toBe("/v1/models")
        expect(nex.state.requests[0]?.headers.get("authorization")).toBe("Bearer nex-key")
        expect(yield* providers.get(providerID)).toMatchObject({
          name: "NexRouter",
          integrationID,
          package: "@opencode/ai/providers/openai-compatible",
          activation: "enabled",
          settings: { baseURL: `${nex.origin}/v1`, provider: "nexrouter" },
        })
        expect(gpt).toMatchObject({
          modelID: "gpt-test",
          name: "GPT Test",
          family: "gpt",
          // NexRouter speaks chat completions upstream, so the catalog's PDF input and freeform tools are left out.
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

  it.effect("connects from the environment from the first request", () =>
    Effect.gen(function* () {
      const nex = yield* gateway
      yield* withEnv({ NEXROUTER_BASE_URL: nex.origin, NEXROUTER_API_KEY: "env-key" }, () =>
        Effect.gen(function* () {
          nex.state.key = "env-key"
          yield* configure()
          yield* install()

          expect(yield* model("gpt-test")).toBeDefined()
          // The env method is registered before the first discovery, so even that one sends the key.
          expect(nex.state.requests[0]?.path).toBe("/v1/models")
          expect(nex.state.requests[0]?.headers.get("authorization")).toBe("Bearer env-key")
        }),
      )
    }),
  )

  it.effect("serves configured models with NexRouter's package before the first discovery ends", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const providers = yield* Provider.Service
        const models = yield* Model.Service
        // Nothing listens there, so discovery keeps retrying and, under the test clock, never finishes.
        yield* configure({
          nexrouter: {
            settings: { baseURL: "http://127.0.0.1:9", apiKey: "config-key" },
            models: { "gpt-test": {} },
          },
        })
        yield* install({ config: true })

        const provider = yield* eventually(
          providers.get(providerID),
          (item) => item?.package !== undefined && item.package !== "",
        )
        expect(provider).toMatchObject({
          package: "@opencode/ai/providers/openai-compatible",
        })
        expect(yield* models.get(providerID, Model.ID.make("gpt-test"))).toMatchObject({ name: "GPT Test" })
      }),
    ),
  )

  it.effect("asks for a new key when NexRouter rejects one that worked", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const nex = yield* gateway
        const integrations = yield* Integration.Service
        nex.state.key = "nex-key"
        yield* configure({ nexrouter: { settings: { baseURL: nex.origin } } })
        yield* connect("nex-key")
        yield* install()
        yield* model("gpt-test")

        nex.state.key = "nex-new"
        yield* TestClock.adjust("10 minutes")
        const integration = yield* eventually(integrations.get(integrationID), (value) =>
          Boolean(value?.connections.some((connection) => "status" in connection && connection.status !== undefined)),
        )
        expect(integration?.connections[0]).toMatchObject({
          status: {
            status: "needs_auth",
            message: "NexRouter rejected the API key (HTTP 401): Invalid token",
          },
        })
        expect(yield* eventually(modelIDs, (ids) => ids.length === 0)).toEqual([])

        yield* connect("nex-new")
        yield* model("gpt-test")
      }),
    ),
  )
})
