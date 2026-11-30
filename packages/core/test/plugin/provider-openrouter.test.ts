import { describe, expect, test } from "bun:test"
import { Clock, Deferred, Effect, Schema } from "effect"
import { HttpClient, HttpClientError, HttpClientRequest, HttpClientResponse } from "effect/http"
import { TestClock } from "effect/testing"
import { Bus } from "@opencode/core/bus"
import { Config } from "@opencode/core/config"
import { ConfigProviderPlugin } from "@opencode/core/config/plugin/provider"
import { Credential } from "@opencode/core/credential"
import { Integration } from "@opencode/core/integration"
import { Model } from "@opencode/core/model"
import { Plugin } from "@opencode/core/plugin"
import { PluginHost } from "@opencode/core/plugin/host"
import { ProviderPlugins } from "@opencode/core/plugin/provider"
import { OpenRouterPlugin } from "@opencode/core/plugin/provider/openrouter"
import { Provider } from "@opencode/core/provider"
import { Document, Event, Info } from "@opencode/schema/config"
import { withEnv } from "../fixture/env"
import { advance, drain, trackSleeps } from "../lib/clock"
import { testEffect } from "../lib/effect"
import { PluginTestLayer } from "./fixture"

const it = testEffect(PluginTestLayer)
const integrationID = Integration.ID.make("openrouter")
const decodeConfig = Schema.decodeUnknownSync(Info)

const addPlugin = Effect.fn(function* () {
  const plugin = yield* Plugin.Service
  const host = yield* PluginHost.make(plugin, "test")
  yield* OpenRouterPlugin.effect(host)
})

const keyCredential = Effect.fn(function* (key = "or-key") {
  const credentials = yield* Credential.Service
  return yield* credentials.create({
    integrationID,
    value: Credential.Key.make({ type: "key", key }),
  })
})

const openrouterModels = Effect.gen(function* () {
  const models = yield* Model.Service
  return (yield* models.all())
    .filter((model) => model.providerID === Provider.ID.openrouter)
    .toSorted((a, b) => a.id.localeCompare(b.id))
})

const openrouterModelIDs = openrouterModels.pipe(Effect.map((models) => models.map((model): string => model.id)))

const discovery = Effect.gen(function* () {
  const providers = yield* Provider.Service
  const models = yield* Model.Service
  const integrations = yield* Integration.Service
  yield* integrations.transform((draft) => {
    draft.method.update({ integrationID, method: { type: "key" } })
    draft.method.update({ integrationID, method: { type: "env", names: ["OPENROUTER_API_KEY"] } })
  })
  yield* providers.transform((draft) => {
    draft.update(Provider.ID.openrouter, (provider) => {
      provider.package = "@opencode/ai/providers/openrouter"
      provider.integrationID = integrationID
    })
    draft.models.update(Provider.ID.openrouter, Model.ID.make("anthropic/claude-sonnet-4-6"), (model) => {
      model.name = "Claude Sonnet 4.6"
      model.limit = { context: 1_000_000, output: 128_000 }
    })
    draft.models.update(Provider.ID.openrouter, Model.ID.make("openai/gpt-5"), (model) => {
      model.name = "GPT-5"
      model.limit = { context: 400_000, output: 128_000 }
    })
    draft.models.update(Provider.ID.openrouter, Model.ID.make("openai/gpt-5-chat"), () => {})
    draft.models.update(Provider.ID.openrouter, Model.ID.make("google/imagen-4"), (model) => {
      model.type = "image"
      model.package = "@opencode/ai/providers/openrouter/images"
      model.capabilities = { tools: false, input: ["text"], output: ["image"] }
    })
    draft.update(Provider.ID.openai, (provider) => {
      provider.activation = "enabled"
    })
    draft.models.update(Provider.ID.openai, Model.ID.make("gpt-5"), () => {})
  })
  const remote: {
    status: number
    body: unknown
    fail?: boolean
    requests: HttpClientRequest.HttpClientRequest[]
    gate?: Deferred.Deferred<void>
  } = {
    status: 200,
    body: { data: [{ id: "anthropic/claude-sonnet-4-6" }, { id: "google/imagen-4" }] },
    requests: [],
  }
  const http = HttpClient.make((request) =>
    Effect.gen(function* () {
      remote.requests.push(request)
      if (remote.gate) yield* Deferred.await(remote.gate)
      if (remote.fail)
        return yield* Effect.fail(
          new HttpClientError.HttpClientError({
            reason: new HttpClientError.TransportError({ request, cause: new Error("offline") }),
          }),
        )
      return HttpClientResponse.fromWeb(request, Response.json(remote.body, { status: remote.status }))
    }),
  )
  return { models, providers, remote, install: addPlugin().pipe(Effect.provideService(HttpClient.HttpClient, http)) }
})

describe("OpenRouterPlugin", () => {
  test("is registered so legacy OpenRouter behavior can be applied", () => {
    expect(ProviderPlugins.map((item) => item.id)).toContain("opencode.provider.openrouter")
  })

  it.effect("applies legacy referer headers only to openrouter", () =>
    Effect.gen(function* () {
      const catalog = yield* Provider.Service
      yield* catalog.transform((catalog) => {
        catalog.update(Provider.ID.openrouter, (provider) => {
          provider.package = "@opencode/ai/providers/openrouter"
          provider.headers = { Existing: "value" }
        })
        catalog.update(Provider.ID.make("nvidia"), () => {})
      })
      yield* addPlugin()

      expect((yield* catalog.get(Provider.ID.openrouter))?.headers).toEqual({
        Existing: "value",
        "HTTP-Referer": "https://opencode.ai/",
        "X-Title": "opencode",
      })
      expect((yield* catalog.get(Provider.ID.make("nvidia")))?.headers).toBeUndefined()
    }),
  )

  it.effect("filters OpenRouter's gpt-5 chat alias", () =>
    Effect.gen(function* () {
      const catalog = yield* Provider.Service
      const models = yield* Model.Service
      yield* catalog.transform((catalog) => {
        catalog.update(Provider.ID.openrouter, (provider) => {
          provider.package = "@opencode/ai/providers/openrouter"
        })
        catalog.update(Provider.ID.openai, () => {})
        catalog.models.update(Provider.ID.openrouter, Model.ID.make("openai/gpt-5-chat"), () => {})
        catalog.models.update(Provider.ID.openrouter, Model.ID.make("openai/gpt-5"), () => {})
        catalog.models.update(Provider.ID.openai, Model.ID.make("openai/gpt-5-chat"), () => {})
      })
      yield* addPlugin()

      expect((yield* models.get(Provider.ID.openrouter, Model.ID.make("openai/gpt-5-chat")))?.enabled).toBe(false)
      expect((yield* models.get(Provider.ID.openrouter, Model.ID.make("openai/gpt-5")))?.enabled).toBe(true)
      expect((yield* models.get(Provider.ID.openai, Model.ID.make("openai/gpt-5-chat")))?.enabled).toBe(true)
    }),
  )

  it.effect("does not disable gpt-5-chat-latest for non-OpenRouter providers", () =>
    Effect.gen(function* () {
      const catalog = yield* Provider.Service
      const models = yield* Model.Service
      yield* catalog.transform((catalog) => {
        catalog.update(Provider.ID.make("custom-openrouter"), () => {})
        catalog.models.update(Provider.ID.make("custom-openrouter"), Model.ID.make("gpt-5-chat-latest"), () => {})
      })
      yield* addPlugin()
      expect(
        (yield* models.get(Provider.ID.make("custom-openrouter"), Model.ID.make("gpt-5-chat-latest")))?.enabled,
      ).toBe(true)
    }),
  )

  it.effect("filters OpenRouter models via /models/user while preserving catalog metadata and other providers", () =>
    withEnv({ OPENROUTER_API_KEY: undefined }, () =>
      Effect.gen(function* () {
        const fixture = yield* discovery
        fixture.remote.body = {
          data: [
            { id: "anthropic/claude-sonnet-4-6" },
            { id: "openai/gpt-5-chat" },
            { id: "google/imagen-4" },
            { id: 42 },
            {},
          ],
        }
        yield* keyCredential("sk-or-test")
        yield* fixture.install
        yield* drain

        expect(fixture.remote.requests).toHaveLength(1)
        expect(fixture.remote.requests[0]).toMatchObject({
          method: "GET",
          url: "https://openrouter.ai/api/v1/models/user?output_modalities=all",
          headers: {
            authorization: "Bearer sk-or-test",
            accept: "application/json",
            "http-referer": "https://opencode.ai/",
            "x-title": "opencode",
            "user-agent": expect.any(String),
          },
        })
        expect(yield* openrouterModelIDs).toEqual(["anthropic/claude-sonnet-4-6", "openai/gpt-5-chat"])
        expect(yield* fixture.models.get(Provider.ID.openrouter, Model.ID.make("anthropic/claude-sonnet-4-6"))).toMatchObject({
          name: "Claude Sonnet 4.6",
          limit: { context: 1_000_000, output: 128_000 },
          enabled: true,
        })
        expect((yield* fixture.models.get(Provider.ID.openrouter, Model.ID.make("openai/gpt-5-chat")))?.enabled).toBe(false)
        expect(yield* fixture.models.get(Provider.ID.openrouter, Model.ID.make("openai/gpt-5"))).toBeUndefined()
        const images = yield* fixture.models.available(["image"])
        expect(images.map((model) => model.id)).toEqual([Model.ID.make("google/imagen-4")])
        expect(yield* fixture.models.get(Provider.ID.openai, Model.ID.make("gpt-5"))).toBeDefined()
      }),
    ),
  )

  it.effect("does not fetch or poll when OpenRouter has no credentials", () =>
    withEnv({ OPENROUTER_API_KEY: undefined }, () =>
      Effect.gen(function* () {
        const fixture = yield* discovery
        const sleeps = yield* trackSleeps
        yield* fixture.install.pipe(Effect.provideService(Clock.Clock, sleeps.clock))
        yield* drain

        expect(fixture.remote.requests).toEqual([])
        expect(sleeps.pending()).toBe(0)
      }),
    ),
  )

  it.effect("loads user models using OPENROUTER_API_KEY from the environment", () =>
    withEnv({ OPENROUTER_API_KEY: "env-or-key" }, () =>
      Effect.gen(function* () {
        const fixture = yield* discovery
        yield* fixture.install
        yield* drain

        expect(fixture.remote.requests).toHaveLength(1)
        expect(fixture.remote.requests[0]?.headers.authorization).toBe("Bearer env-or-key")
        expect(yield* openrouterModelIDs).toEqual(["anthropic/claude-sonnet-4-6"])
      }),
    ),
  )

  it.effect("uses configured baseURL and settings apiKey and refreshes on config.updated", () =>
    withEnv({ OPENROUTER_API_KEY: undefined }, () =>
      Effect.gen(function* () {
        const fixture = yield* discovery
        const bus = yield* Bus.Service
        const entries = {
          list: [
            new Document({
              type: "document",
              info: decodeConfig({
                providers: {
                  openrouter: {
                    settings: {
                      baseURL: "https://eu.openrouter.ai/api/v1/",
                      apiKey: "cfg-key-1",
                    },
                  },
                },
              }),
            }),
          ],
        }
        const config = Config.Service.of({
          ...(yield* Config.Service),
          entries: () => Effect.sync(() => entries.list),
        })
        yield* fixture.providers.transform((draft) => {
          draft.update(Provider.ID.openrouter, (provider) => {
            provider.activation = "enabled"
          })
        })
        yield* fixture.install.pipe(Effect.provideService(Config.Service, config))
        yield* drain

        expect(fixture.remote.requests).toHaveLength(1)
        expect(fixture.remote.requests[0]).toMatchObject({
          url: "https://eu.openrouter.ai/api/v1/models/user?output_modalities=all",
          headers: { authorization: "Bearer cfg-key-1" },
        })
        expect(yield* openrouterModelIDs).toEqual(["anthropic/claude-sonnet-4-6"])

        fixture.remote.body = { data: [{ id: "openai/gpt-5" }] }
        entries.list = [
          new Document({
            type: "document",
            info: decodeConfig({
              providers: {
                openrouter: {
                  settings: {
                    baseURL: "https://us.openrouter.ai/api/v1",
                    apiKey: "cfg-key-2",
                  },
                },
              },
            }),
          }),
        ]
        yield* bus.publish(Event.Updated, {})
        yield* drain

        expect(fixture.remote.requests).toHaveLength(2)
        expect(fixture.remote.requests[1]).toMatchObject({
          url: "https://us.openrouter.ai/api/v1/models/user?output_modalities=all",
          headers: { authorization: "Bearer cfg-key-2" },
        })
        expect(yield* openrouterModelIDs).toEqual(["openai/gpt-5"])
      }),
    ),
  )

  it.effect("falls back to the unfiltered catalog on HTTP, network, or malformed responses", () =>
    withEnv({ OPENROUTER_API_KEY: undefined }, () =>
      Effect.gen(function* () {
        const fixture = yield* discovery
        fixture.remote.status = 401
        yield* keyCredential("bad-key")
        yield* fixture.install
        yield* drain

        expect(fixture.remote.requests).toHaveLength(1)
        expect(yield* openrouterModelIDs).toEqual([
          "anthropic/claude-sonnet-4-6",
          "openai/gpt-5",
          "openai/gpt-5-chat",
        ])

        fixture.remote.status = 200
        fixture.remote.body = { wrong: true }
        yield* keyCredential("malformed-key")
        yield* drain
        expect(yield* openrouterModelIDs).toEqual([
          "anthropic/claude-sonnet-4-6",
          "openai/gpt-5",
          "openai/gpt-5-chat",
        ])

        fixture.remote.fail = true
        yield* keyCredential("offline-key")
        yield* advance(() => fixture.remote.requests.filter((req) => req.headers.authorization === "Bearer offline-key").length === 4)
        yield* drain
        expect(yield* openrouterModelIDs).toEqual([
          "anthropic/claude-sonnet-4-6",
          "openai/gpt-5",
          "openai/gpt-5-chat",
        ])
      }),
    ),
  )

  it.effect("keeps the last filtered list on transient refresh failure and skips reload when unchanged", () =>
    withEnv({ OPENROUTER_API_KEY: undefined }, () =>
      Effect.gen(function* () {
        const fixture = yield* discovery
        fixture.remote.body = { data: [{ id: "anthropic/claude-sonnet-4-6" }, { id: "openai/gpt-5" }] }
        yield* keyCredential("steady-key")
        yield* fixture.install
        yield* drain
        expect(yield* openrouterModelIDs).toEqual(["anthropic/claude-sonnet-4-6", "openai/gpt-5"])

        const folds = { count: 0 }
        yield* fixture.models.transform(() => {
          folds.count++
        })
        const before = folds.count

        // Reordered identical list must not trigger a model rebuild.
        fixture.remote.body = { data: [{ id: "openai/gpt-5" }, { id: "anthropic/claude-sonnet-4-6" }] }
        yield* TestClock.adjust("10 minutes")
        yield* advance(() => fixture.remote.requests.length === 2)
        yield* drain
        expect(folds.count).toBe(before)

        // Transient 503 during periodic refresh keeps the last good filtered set.
        fixture.remote.status = 503
        yield* TestClock.adjust("10 minutes")
        yield* advance(() => fixture.remote.requests.length === 6)
        yield* drain
        expect(yield* openrouterModelIDs).toEqual(["anthropic/claude-sonnet-4-6", "openai/gpt-5"])
      }),
    ),
  )

  it.effect("preserves explicitly configured OpenRouter models and custom presets", () =>
    withEnv({ OPENROUTER_API_KEY: undefined }, () =>
      Effect.gen(function* () {
        const fixture = yield* discovery
        fixture.remote.body = { data: [{ id: "anthropic/claude-sonnet-4-6" }] }
        yield* keyCredential("configured-key")
        yield* fixture.install
        const plugin = yield* Plugin.Service
        yield* ConfigProviderPlugin.Plugin.effect(yield* PluginHost.make(plugin, "test")).pipe(
          Effect.provide(
            Config.testLayer([
              new Document({
                type: "document",
                info: decodeConfig({
                  providers: {
                    openrouter: {
                      models: {
                        "openai/gpt-5": { name: "Pinned GPT-5" },
                        "@preset/coding": { name: "Coding Preset" },
                      },
                    },
                  },
                }),
              }),
            ]),
          ),
        )
        yield* drain

        expect(yield* openrouterModelIDs).toEqual([
          "@preset/coding",
          "anthropic/claude-sonnet-4-6",
          "openai/gpt-5",
        ])
        expect(yield* fixture.models.get(Provider.ID.openrouter, Model.ID.make("openai/gpt-5"))).toMatchObject({
          name: "Pinned GPT-5",
          limit: { context: 400_000, output: 128_000 },
          enabled: true,
        })
        expect(yield* fixture.models.get(Provider.ID.openrouter, Model.ID.make("@preset/coding"))).toMatchObject({
          name: "Coding Preset",
          enabled: true,
        })
      }),
    ),
  )

  it.effect("switches accounts, reuses cached list for returning account, and clears filter on logout", () =>
    withEnv({ OPENROUTER_API_KEY: undefined }, () =>
      Effect.gen(function* () {
        const fixture = yield* discovery
        const credentials = yield* Credential.Service
        fixture.remote.body = { data: [{ id: "anthropic/claude-sonnet-4-6" }] }
        const first = yield* keyCredential("account-a")
        yield* fixture.install
        yield* drain
        expect(yield* openrouterModelIDs).toEqual(["anthropic/claude-sonnet-4-6"])

        fixture.remote.body = { data: [{ id: "openai/gpt-5" }] }
        const second = yield* keyCredential("account-b")
        yield* drain
        expect(fixture.remote.requests.at(-1)?.headers.authorization).toBe("Bearer account-b")
        expect(yield* openrouterModelIDs).toEqual(["openai/gpt-5"])

        // Returning to account A applies its cached filter immediately while refreshing in the background.
        fixture.remote.body = { data: [{ id: "anthropic/claude-sonnet-4-6" }, { id: "openai/gpt-5" }] }
        fixture.remote.gate = yield* Deferred.make<void>()
        const count = fixture.remote.requests.length
        yield* credentials.activate(first.id)
        yield* drain
        expect(yield* openrouterModelIDs).toEqual(["anthropic/claude-sonnet-4-6"])
        expect(fixture.remote.requests).toHaveLength(count + 1)

        yield* Deferred.succeed(fixture.remote.gate, undefined)
        fixture.remote.gate = undefined
        yield* drain
        expect(yield* openrouterModelIDs).toEqual(["anthropic/claude-sonnet-4-6", "openai/gpt-5"])

        // Switching to an account whose lookup fails clears the previous account's filter.
        fixture.remote.status = 401
        const third = yield* keyCredential("account-c")
        yield* drain
        expect(yield* openrouterModelIDs).toEqual([
          "anthropic/claude-sonnet-4-6",
          "openai/gpt-5",
          "openai/gpt-5-chat",
        ])

        // Removing credentials clears the filter and stops polling.
        yield* credentials.remove(third.id)
        yield* credentials.remove(second.id)
        yield* credentials.remove(first.id)
        yield* drain
        const afterLogout = fixture.remote.requests.length
        yield* TestClock.adjust("10 minutes")
        yield* drain
        expect(fixture.remote.requests).toHaveLength(afterLogout)
      }),
    ),
  )
})
