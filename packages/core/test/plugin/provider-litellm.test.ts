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
import { Effect, Schema } from "effect"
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

  it.effect("offers a key method that asks for the proxy URL", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const integrations = yield* Integration.Service
        yield* configure()
        yield* install()

        expect(yield* integrations.get(integrationID)).toMatchObject({
          name: "LiteLLM",
          methods: [
            {
              type: "key",
              label: "LiteLLM API key",
              form: [{ type: "string", key: "baseURL", required: true }],
            },
            { type: "env", names: ["LITELLM_API_KEY", "LITELLM_PROXY_API_KEY"] },
          ],
        })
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
          cost: [{ input: 1, output: 2, cache: { read: 0, write: 0 } }],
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
          expect((yield* integrations.get(integrationID))?.methods[0]).toEqual({
            type: "key",
            label: "LiteLLM API key",
          })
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

  it.effect("does nothing while its flag is off", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const litellm = yield* proxy
        const integrations = yield* Integration.Service
        yield* configure({ litellm: { settings: { baseURL: litellm.origin, apiKey: "sk-config" } } }, false)
        yield* install()
        yield* drain

        expect(yield* integrations.get(integrationID)).toBeUndefined()
        expect(litellm.state.requests).toEqual([])
      }),
    ),
  )
})
