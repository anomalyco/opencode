import { describe, expect } from "bun:test"
import { Deferred, Effect, Schema } from "effect"
import { HttpClient, HttpClientRequest, HttpClientResponse } from "effect/http"
import { TestClock } from "effect/testing"
import { Bus } from "@opencode/core/bus"
import { Config } from "@opencode/core/config"
import { ConfigProviderPlugin } from "@opencode/core/config/plugin/provider"
import { Credential } from "@opencode/core/credential"
import { Integration } from "@opencode/core/integration"
import { Model } from "@opencode/core/model"
import { Plugin } from "@opencode/core/plugin"
import { PluginHost } from "@opencode/core/plugin/host"
import { GatewayModelsPlugin } from "@opencode/core/plugin/provider/gateway-models"
import { Provider } from "@opencode/core/provider"
import { SharedCache } from "@opencode/core/shared-cache"
import { Document, Event, Info } from "@opencode/schema/config"
import { withEnv } from "../fixture/env"
import { drain } from "../lib/clock"
import { testEffect } from "../lib/effect"
import { eventually } from "../lib/eventually"
import { PluginTestLayer } from "./fixture"

const it = testEffect(PluginTestLayer)
const providerID = Provider.ID.make("gateway")
const decode = Schema.decodeUnknownSync(Info)
const document = (value: unknown) => new Document({ type: "document", info: decode(value) })

const fixture = Effect.fn(function* (options?: { enabled?: boolean; discovery?: boolean }) {
  const config = yield* Config.Test
  const bus = yield* Bus.Service
  const plugin = yield* Plugin.Service
  const models = yield* Model.Service
  const host = yield* PluginHost.make(plugin, "test")
  const remote: {
    body: unknown
    status: number
    wait: Effect.Effect<void>
    requests: HttpClientRequest.HttpClientRequest[]
  } = {
    body: { data: [{ id: "upstream/coder" }] },
    status: 200,
    wait: Effect.void,
    requests: [],
  }
  const http = HttpClient.make((request) =>
    Effect.gen(function* () {
      remote.requests.push(request)
      const response = Response.json(remote.body, { status: remote.status })
      yield* remote.wait
      return HttpClientResponse.fromWeb(request, response)
    }),
  )
  const base = document({
    experimental: { gateway_models: options?.enabled ?? true },
    providers: {
      gateway: {
        discovery: options?.discovery ?? true,
        package: "@opencode/ai/providers/openai-compatible",
        settings: { baseURL: "https://gateway.example.com/proxy/v1/", apiKey: "test-key" },
        headers: { "X-Tenant": "engineering" },
      },
    },
  })
  yield* config.setEntries([base])
  yield* ConfigProviderPlugin.Plugin.effect(host)
  return {
    remote,
    models,
    install: GatewayModelsPlugin.effect(host).pipe(Effect.provideService(HttpClient.HttpClient, http)),
    ids: models.available().pipe(Effect.map((items) => items.map((model): string => model.id).toSorted())),
    configure: (overlay: unknown) =>
      config
        .setEntries([base, document(overlay)])
        .pipe(Effect.andThen(bus.publish(Event.Updated, {})), Effect.andThen(drain)),
  }
})

describe("gateway model discovery", () => {
  it.effect("discovers IDs with gateway authentication, preserves overrides, and ignores malformed entries", () =>
    Effect.gen(function* () {
      const gateway = yield* fixture()
      gateway.remote.body = {
        object: "list",
        data: [{ id: "upstream/coder" }, { id: "upstream/coder" }, { id: "disabled" }, { id: "" }, { id: 1 }, null],
      }
      yield* gateway.configure({
        providers: {
          gateway: {
            models: {
              "upstream/coder": { name: "Coding model", limit: { context: 8192 }, capabilities: { tools: false } },
              manual: {},
              disabled: { disabled: true },
            },
          },
        },
      })
      yield* gateway.install
      yield* drain
      expect(gateway.remote.requests).toHaveLength(1)
      expect(gateway.remote.requests[0]).toMatchObject({
        method: "GET",
        url: "https://gateway.example.com/proxy/v1/models",
        headers: { authorization: "Bearer test-key", "x-tenant": "engineering" },
      })
      expect(yield* gateway.ids).toEqual(["manual", "upstream/coder"])
      expect(yield* gateway.models.get(providerID, Model.ID.make("upstream/coder"))).toMatchObject({
        name: "Coding model",
        limit: { context: 8192 },
        capabilities: { tools: false },
      })
    }),
  )

  it.effect("refreshes inventories, retains the last success on failure, and accepts an empty list", () =>
    Effect.gen(function* () {
      const gateway = yield* fixture()
      yield* gateway.install
      yield* drain
      expect(yield* gateway.ids).toEqual(["upstream/coder"])

      gateway.remote.status = 403
      yield* TestClock.adjust(SharedCache.interval)
      yield* drain
      expect(gateway.remote.requests).toHaveLength(2)
      expect(yield* gateway.ids).toEqual(["upstream/coder"])

      gateway.remote.status = 200
      gateway.remote.body = { data: [{ id: "next-model" }] }
      yield* TestClock.adjust(SharedCache.interval)
      yield* drain
      expect(yield* gateway.ids).toEqual(["next-model"])

      gateway.remote.body = { data: [] }
      yield* TestClock.adjust(SharedCache.interval)
      yield* drain
      expect(yield* gateway.ids).toEqual([])
    }),
  )

  it.effect("reloads layered endpoint, key, and header settings without retaining another endpoint's models", () =>
    Effect.gen(function* () {
      const gateway = yield* fixture()
      yield* gateway.install
      yield* drain
      gateway.remote.status = 401
      yield* gateway.configure({
        providers: { gateway: { settings: { baseURL: "https://other.example.com/v1", apiKey: "other-key" } } },
      })
      expect(yield* gateway.ids).toEqual([])
      expect(gateway.remote.requests.at(-1)).toMatchObject({
        url: "https://other.example.com/v1/models",
        headers: { authorization: "Bearer other-key", "x-tenant": "engineering" },
      })

      gateway.remote.status = 200
      gateway.remote.body = { data: [{ id: "other-model" }] }
      yield* gateway.configure({ providers: { gateway: { headers: { "x-tenant": "other" } } } })
      expect(gateway.remote.requests.at(-1)?.headers["x-tenant"]).toBe("other")
      expect(yield* gateway.ids).toEqual(["other-model"])
      yield* gateway.configure({ providers: { gateway: { discovery: false } } })
      expect(yield* gateway.ids).toEqual([])
    }),
  )

  it.effect("uses connected credentials ahead of settings and clears inventory when accounts change", () =>
    Effect.gen(function* () {
      const gateway = yield* fixture()
      const credentials = yield* Credential.Service
      const integrationID = Integration.ID.make("gateway")
      yield* credentials.create({ integrationID, value: Credential.Key.make({ type: "key", key: "connected-key" }) })
      yield* gateway.install
      yield* drain
      expect(gateway.remote.requests.at(-1)?.headers.authorization).toBe("Bearer connected-key")
      expect(yield* gateway.ids).toEqual(["upstream/coder"])
      gateway.remote.status = 401
      yield* credentials.create({ integrationID, value: Credential.Key.make({ type: "key", key: "next-key" }) })
      yield* drain
      expect(gateway.remote.requests.at(-1)?.headers.authorization).toBe("Bearer next-key")
      expect(yield* gateway.ids).toEqual([])
    }),
  )

  it.effect("discards a slow response after the configured endpoint changes", () =>
    Effect.gen(function* () {
      const gateway = yield* fixture()
      const release = yield* Deferred.make<void>()
      gateway.remote.wait = Deferred.await(release)
      yield* gateway.install
      yield* drain
      expect(gateway.remote.requests).toHaveLength(1)
      expect(yield* gateway.ids).toEqual([])

      gateway.remote.wait = Effect.void
      gateway.remote.body = { data: [{ id: "replacement-model" }] }
      yield* gateway.configure({
        providers: { gateway: { settings: { baseURL: "https://replacement.example.com/v1" } } },
      })
      expect(yield* gateway.ids).toEqual(["replacement-model"])
      yield* Deferred.succeed(release, undefined)
      yield* drain
      expect(yield* gateway.ids).toEqual(["replacement-model"])
    }),
  )

  it.effect("uses the provider's environment credential", () =>
    withEnv({ GATEWAY_DISCOVERY_KEY: "environment-key" }, () =>
      Effect.gen(function* () {
        const gateway = yield* fixture()
        yield* gateway.configure({ providers: { gateway: { env: ["GATEWAY_DISCOVERY_KEY"] } } })
        yield* gateway.install
        yield* drain
        expect(gateway.remote.requests.at(-1)?.headers.authorization).toBe("Bearer environment-key")
        expect(yield* gateway.ids).toEqual(["upstream/coder"])
      }),
    ),
  )

  it.effect("makes no discovery requests when the feature flag is disabled", () =>
    Effect.gen(function* () {
      const gateway = yield* fixture({ enabled: false })
      yield* gateway.install
      yield* drain
      expect(gateway.remote.requests).toHaveLength(0)
      expect(yield* gateway.ids).toEqual([])
      yield* gateway.configure({ experimental: { gateway_models: true } })
      expect(yield* gateway.ids).toEqual(["upstream/coder"])
    }),
  )

  it.effect("leaves providers without discovery enabled alone", () =>
    Effect.gen(function* () {
      const gateway = yield* fixture({ discovery: false })
      yield* gateway.install
      yield* drain
      expect(gateway.remote.requests).toHaveLength(0)
    }),
  )

  it.live("discovers a model through a real HTTP gateway without manual model configuration", () =>
    Effect.acquireUseRelease(
      Effect.sync(() =>
        Bun.serve({
          port: 0,
          fetch: (request) =>
            new URL(request.url).pathname === "/v1/models" && request.headers.get("authorization") === "Bearer test-key"
              ? Response.json({ data: [{ id: "live-coder" }] })
              : new Response(null, { status: 404 }),
        }),
      ),
      (server) =>
        Effect.gen(function* () {
          const config = yield* Config.Test
          yield* config.setEntries([
            document({
              experimental: { gateway_models: true },
              providers: {
                gateway: {
                  discovery: true,
                  package: "@opencode/ai/providers/openai-compatible",
                  settings: { baseURL: `${server.url.origin}/v1`, apiKey: "test-key" },
                },
              },
            }),
          ])
          const plugin = yield* Plugin.Service
          const host = yield* PluginHost.make(plugin, "test")
          const models = yield* Model.Service
          yield* ConfigProviderPlugin.Plugin.effect(host)
          yield* GatewayModelsPlugin.effect(host)
          const model = yield* eventually(
            models.get(providerID, Model.ID.make("live-coder")),
            (item) => item !== undefined,
          )
          expect(model?.modelID).toBe(Model.ID.make("live-coder"))
        }),
      (server) => Effect.promise(() => server.stop(true)),
    ),
  )
})
