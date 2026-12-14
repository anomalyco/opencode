import { Money } from "@opencode/schema/money"
import { Agent } from "@opencode/schema/agent"
import { Session } from "@opencode/core/session"
import { SessionEvent } from "@opencode/core/session/event"
import { SessionMessage } from "@opencode/core/session/message"
import { openai } from "@opencode/ai/providers/openai"
import { describe, expect } from "bun:test"
import { Context, DateTime, Effect } from "effect"
import { TestClock } from "effect/testing"
import type { SessionStep } from "@opencode/plugin/effect/session"
import { Credential } from "@opencode/core/credential"
import { Integration } from "@opencode/core/integration"
import { Location } from "@opencode/core/location"
import { Model } from "@opencode/core/model"
import { ModelsDev } from "@opencode/core/models-dev"
import { Bus } from "@opencode/core/bus"
import { Plugin } from "@opencode/core/plugin"
import { PluginHost } from "@opencode/core/plugin/host"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { GithubCopilotPlugin } from "@opencode/core/plugin/provider/github-copilot"
import { OpenAIPlugin } from "@opencode/core/plugin/provider/openai"
import { Project } from "@opencode/core/project"
import { Provider } from "@opencode/core/provider"
import { AbsolutePath } from "@opencode/core/schema"
import { SessionModelRequest } from "@opencode/core/session/model-request"
import { SessionModelTransport } from "@opencode/core/session/model-transport"
import { SessionRunnerModel } from "@opencode/core/session/runner/model"
import { drain } from "../lib/clock"
import { testEffect } from "../lib/effect"
import { PluginTestLayer } from "./fixture"
import { languageModel } from "../../../ai/test/lib/model"

const it = testEffect(PluginTestLayer)

const addPlugin = Effect.fn(function* () {
  const plugin = yield* Plugin.Service
  const host = yield* PluginHost.make(plugin, "test")
  yield* OpenAIPlugin.effect(host)
})

// A catalog whose OpenAI entry carries the given subscription model lists; `lists.current` can be swapped before a refresh.
const subscriptionCatalog = (lists: { current: Record<string, readonly string[]> }) =>
  ModelsDev.Service.of({
    get: () =>
      Effect.sync(() => [
        {
          info: {
            id: Provider.ID.openai,
            name: "OpenAI",
            activation: "auto",
            package: "@opencode/ai/providers/openai",
          },
          models: [],
          environment: [],
          subscriptions: lists.current,
        },
      ]),
    refresh: () => Effect.void,
  })

const addGithubCopilotPlugin = Effect.fn(function* () {
  const plugin = yield* Plugin.Service
  const host = yield* PluginHost.make(plugin, "test")
  yield* GithubCopilotPlugin.effect(host)
})

function required<T>(value: T | undefined): T {
  if (value === undefined) throw new Error("Expected value")
  return value
}

const toSystemMessages = (items: SessionStep["system"]): SessionMessage.System[] =>
  items.map((item) =>
    SessionMessage.System.make({
      id: SessionMessage.ID.create(),
      type: "system",
      text: item.text,
      description: item.description,
      metadata: item.metadata,
      time: { created: DateTime.makeUnsafe(0) },
    }),
  )

const persistentSteps = Effect.fn(function* (sessionID = Session.ID.make("ses_clock")) {
  yield* addPlugin()
  const hooks = yield* PluginHooks.Service
  const model = Model.Ref.make({
    providerID: Provider.ID.openai,
    id: Model.ID.make("gpt-6.3-astra"),
    variant: Model.VariantID.make("persistent"),
  })
  const step = (input: Partial<SessionStep> = {}) =>
    hooks
      .trigger("session", "experimental.step", { sessionID, model, wake: false, messages: [], system: [], ...input })
      .pipe(Effect.map((event) => toSystemMessages(event.system)))
  return { model, step, sessionID }
})

const request = Effect.fn(function* (
  providerID: Provider.ID,
  baseURL: string,
  sessionID = Session.ID.make("ses_test"),
) {
  const hooks = yield* PluginHooks.Service
  const event = yield* hooks.trigger("session", "model.request", {
    sessionID,
    agent: Agent.ID.make("build"),
    model: Model.Ref.make({ providerID, id: Model.ID.make("gpt-5.5") }),
    kind: "primary",
    baseURL,
    headers: {},
  })
  return {
    baseURL: event.baseURL,
    headers: event.headers,
    hasHttpHooks:
      (yield* hooks.has("session", "http.request", providerID)) ||
      (yield* hooks.has("session", "http.response", providerID)),
  }
})

describe("OpenAIPlugin", () => {
  it.effect("registers browser and headless ChatGPT OAuth methods", () =>
    Effect.gen(function* () {
      yield* addPlugin()
      const integrations = yield* Integration.Service
      expect((yield* integrations.get(Integration.ID.make("openai")))?.methods).toEqual([
        {
          id: Integration.MethodID.make("chatgpt-browser"),
          type: "oauth",
          label: "Codex browser (legacy)",
        },
        {
          id: Integration.MethodID.make("chatgpt-headless"),
          type: "oauth",
          label: "Codex device code (legacy)",
        },
      ])
    }),
  )

  it.effect(
    "filters the OpenAI catalog to codex-eligible models under a ChatGPT connection when the catalog's Codex list is empty",
    () =>
      Effect.gen(function* () {
        const catalog = yield* Provider.Service
        const models = yield* Model.Service
        const credentials = yield* Credential.Service
        yield* catalog.transform((catalog) => {
          catalog.update(Provider.ID.openai, (draft) => {
            draft.package = "@opencode/ai/providers/openai"
          })
          catalog.models.update(Provider.ID.openai, Model.ID.make("gpt-5.5"), () => {})
          catalog.models.update(Provider.ID.openai, Model.ID.make("gpt-5.3-codex-spark"), () => {})
          catalog.models.update(Provider.ID.openai, Model.ID.make("gpt-5.6-sol"), (model) => {
            model.limit = { context: 1_050_000, input: 922_000, output: 128_000 }
            model.cost = [
              {
                input: Money.USDPerMillionTokens.make(1),
                output: Money.USDPerMillionTokens.make(2),
                cache: {
                  read: Money.USDPerMillionTokens.make(0.1),
                  write: Money.USDPerMillionTokens.zero,
                },
              },
            ]
          })
          catalog.models.update(Provider.ID.openai, Model.ID.make("gpt-5.5-pro"), () => {})
          catalog.models.update(Provider.ID.openai, Model.ID.make("gpt-5.4"), (model) => {
            model.limit = { context: 1_050_000, input: 922_000, output: 64_000 }
          })
          catalog.models.update(Provider.ID.openai, Model.ID.make("gpt-5.4-pro"), (model) => {
            model.modelID = Model.ID.make("gpt-5.4")
            model.body = { reasoning: { mode: "pro" } }
          })
          catalog.models.update(Provider.ID.openai, Model.ID.make("gpt-5.6"), () => {})
          catalog.models.update(Provider.ID.openai, Model.ID.make("gpt-4.1"), () => {})
          catalog.models.update(Provider.ID.openai, Model.ID.make("gpt-6-astra"), (model) => {
            model.limit = { context: 1_050_000, input: 922_000, output: 128_000 }
          })
          catalog.models.update(Provider.ID.openai, Model.ID.make("gpt-5.10"), (model) => {
            model.limit = { context: 1_050_000, input: 922_000, output: 128_000 }
          })
          catalog.models.update(Provider.ID.openai, Model.ID.make("gpt-5"), () => {})
          catalog.models.update(Provider.ID.openai, Model.ID.make("gpt-5.04-astra"), () => {})
          catalog.models.update(Provider.ID.openai, Model.ID.make("gpt-4.99"), () => {})
          catalog.models.update(Provider.ID.openai, Model.ID.make("gpt-image-1.5"), (model) => {
            model.type = "image"
          })
          catalog.models.update(Provider.ID.openai, Model.ID.make("gpt-image-2"), (model) => {
            model.type = "image"
            model.cost = [
              {
                input: Money.USDPerMillionTokens.make(8),
                output: Money.USDPerMillionTokens.make(30),
                cache: { read: Money.USDPerMillionTokens.zero, write: Money.USDPerMillionTokens.zero },
              },
            ]
          })
        })
        yield* credentials.create({
          integrationID: Integration.ID.make("openai"),
          value: Credential.OAuth.make({
            type: "oauth",
            methodID: Integration.MethodID.make("chatgpt-browser"),
            access: "chatgpt-token",
            refresh: "refresh",
            expires: Date.now() + 60_000,
            metadata: { accountID: "acct_123" },
          }),
        })
        yield* addPlugin().pipe(
          Effect.provideService(ModelsDev.Service, subscriptionCatalog({ current: { "openai-codex": [] } })),
        )

        const direct = yield* request(Provider.ID.openai, "https://api.openai.com/v1")
        const custom = yield* request(Provider.ID.make("custom-openai"), "https://custom.example/v1")
        const proxy = yield* request(Provider.ID.openai, "https://proxy.example/v1?region=us")

        const provider = required(yield* catalog.get(Provider.ID.openai))
        expect(provider.package).toBe("@opencode/ai/providers/openai")
        expect(provider.settings).toMatchObject({ baseURL: "https://chatgpt.com/backend-api/codex" })
        expect(provider.settings?.encoding).toBe("zstd")
        expect(provider.headers).toMatchObject({
          originator: "opencode",
          "chatgpt-account-id": "acct_123",
          "x-codex-beta-features": "remote_compaction_v2",
        })
        expect(direct.baseURL).toBe("https://chatgpt.com/backend-api/codex")
        expect(direct.headers).toMatchObject({ originator: "opencode", "session-id": "ses_test" })
        expect(direct.hasHttpHooks).toBe(false)
        expect(custom.headers).not.toHaveProperty("originator")
        expect(proxy.baseURL).toBe("https://proxy.example/v1?region=us")
        expect(proxy.headers).toMatchObject({ originator: "opencode", "session-id": "ses_test" })
        const sessions = yield* Session.Service
        const location = yield* Location.Service
        const parent = yield* sessions.create({ location: { directory: location.directory } })
        const child = yield* sessions.create({ parentID: parent.id })
        const childRequest = yield* request(Provider.ID.openai, "https://api.openai.com/v1", child.id)
        expect(childRequest.headers).toMatchObject({ "session-id": parent.id })
        const eligible = required(yield* models.get(Provider.ID.openai, Model.ID.make("gpt-5.6-sol")))
        expect(eligible.package).toBe("@opencode/ai/providers/openai")
        expect(eligible.headers).toMatchObject({ originator: "opencode", "chatgpt-account-id": "acct_123" })
        expect(eligible.cost).toEqual([])
        expect(eligible.limit).toEqual({ context: 1_050_000, input: 922_000, output: 128_000 })
        expect(eligible.enabled).toBe(true)
        expect(required(yield* models.get(Provider.ID.openai, Model.ID.make("gpt-5.5"))).enabled).toBe(false)
        expect(required(yield* models.get(Provider.ID.openai, Model.ID.make("gpt-5.3-codex-spark"))).enabled).toBe(
          false,
        )
        expect(required(yield* models.get(Provider.ID.openai, Model.ID.make("gpt-5.5-pro"))).enabled).toBe(false)
        expect(required(yield* models.get(Provider.ID.openai, Model.ID.make("gpt-5.4-pro"))).enabled).toBe(false)
        expect(required(yield* models.get(Provider.ID.openai, Model.ID.make("gpt-5.4"))).enabled).toBe(false)
        expect(required(yield* models.get(Provider.ID.openai, Model.ID.make("gpt-5.6"))).enabled).toBe(false)
        expect(required(yield* models.get(Provider.ID.openai, Model.ID.make("gpt-4.1"))).enabled).toBe(false)
        expect(required(yield* models.get(Provider.ID.openai, Model.ID.make("gpt-6-astra"))).enabled).toBe(true)
        expect(required(yield* models.get(Provider.ID.openai, Model.ID.make("gpt-5.10"))).enabled).toBe(true)
        expect(required(yield* models.get(Provider.ID.openai, Model.ID.make("gpt-5"))).enabled).toBe(false)
        expect(required(yield* models.get(Provider.ID.openai, Model.ID.make("gpt-5.04-astra"))).enabled).toBe(false)
        expect(required(yield* models.get(Provider.ID.openai, Model.ID.make("gpt-4.99"))).enabled).toBe(false)
        // Only the image model the Codex client uses is offered, covered by the subscription.
        const images = (yield* models.available(["image"])).filter((model) => model.providerID === Provider.ID.openai)
        expect(images.map((model) => model.id)).toEqual([Model.ID.make("gpt-image-2")])
        expect(images[0]?.cost).toEqual([])
      }),
  )

  it.effect("offers only the catalog's Codex list under a ChatGPT connection, and follows its refreshes", () =>
    Effect.gen(function* () {
      const catalog = yield* Provider.Service
      const models = yield* Model.Service
      const credentials = yield* Credential.Service
      const bus = yield* Bus.Service
      yield* catalog.transform((catalog) => {
        catalog.update(Provider.ID.openai, (draft) => {
          draft.package = "@opencode/ai/providers/openai"
        })
        for (const id of ["gpt-5.5", "gpt-6-sol", "gpt-6-sol-fast", "gpt-6-sol-pro", "gpt-7"])
          catalog.models.update(Provider.ID.openai, Model.ID.make(id), () => {})
        catalog.models.update(Provider.ID.openai, Model.ID.make("gpt-image-2"), (model) => {
          model.type = "image"
        })
      })
      yield* credentials.create({
        integrationID: Integration.ID.make("openai"),
        value: Credential.OAuth.make({
          type: "oauth",
          methodID: Integration.MethodID.make("chatgpt-browser"),
          access: "chatgpt-token",
          refresh: "refresh",
          expires: Date.now() + 60_000,
          metadata: { accountID: "acct_123" },
        }),
      })
      const lists = { current: { "openai-codex": ["gpt-5.5", "gpt-6-sol", "gpt-6-sol-fast", "gpt-image-2"] } }
      const plugin = yield* Plugin.Service
      const host = yield* PluginHost.make(plugin, "test")
      yield* OpenAIPlugin.effect(host).pipe(Effect.provideService(ModelsDev.Service, subscriptionCatalog(lists)))
      const enabled = (id: string) =>
        models.get(Provider.ID.openai, Model.ID.make(id)).pipe(Effect.map((model) => required(model).enabled))

      // The list wins over the version rule: gpt-5.5 is listed and gpt-7 isn't.
      expect(yield* enabled("gpt-5.5")).toBe(true)
      expect(yield* enabled("gpt-6-sol-fast")).toBe(true)
      expect(yield* enabled("gpt-6-sol-pro")).toBe(false)
      expect(yield* enabled("gpt-7")).toBe(false)
      const images = (yield* models.available(["image"])).filter((model) => model.providerID === Provider.ID.openai)
      expect(images.map((model) => model.id)).toEqual([Model.ID.make("gpt-image-2")])
      expect(required(yield* models.get(Provider.ID.openai, Model.ID.make("gpt-6-sol"))).cost).toEqual([])

      lists.current = { "openai-codex": ["gpt-7"] }
      yield* bus.publish(ModelsDev.Event.Refreshed, {})
      yield* drain
      expect(yield* enabled("gpt-7")).toBe(true)
      expect(yield* enabled("gpt-5.5")).toBe(false)
    }),
  )

  it.effect("keeps the full OpenAI catalog under an API key connection", () =>
    Effect.gen(function* () {
      const catalog = yield* Provider.Service
      const models = yield* Model.Service
      const credentials = yield* Credential.Service
      yield* catalog.transform((catalog) => {
        catalog.update(Provider.ID.openai, (draft) => {
          draft.package = "@opencode/ai/providers/openai"
        })
        catalog.models.update(Provider.ID.openai, Model.ID.make("gpt-5.5"), (model) => {
          model.limit = { context: 1_050_000, input: 922_000, output: 128_000 }
        })
        catalog.models.update(Provider.ID.openai, Model.ID.make("gpt-4.1"), () => {})
      })
      yield* credentials.create({
        integrationID: Integration.ID.make("openai"),
        value: Credential.Key.make({ type: "key", key: "sk-test" }),
      })
      yield* addPlugin()

      const direct = yield* request(Provider.ID.openai, "https://api.openai.com/v1")

      const provider = required(yield* catalog.get(Provider.ID.openai))
      const model = required(yield* models.get(Provider.ID.openai, Model.ID.make("gpt-5.5")))
      expect(model.package).toBe("@opencode/ai/providers/openai")
      expect(model.enabled).toBe(true)
      expect(model.limit).toEqual({ context: 1_050_000, input: 922_000, output: 128_000 })
      expect(provider.settings?.transport).toBe("websocket")
      expect(provider.settings?.encoding).toBeUndefined()
      expect(model.settings?.transport).toBeUndefined()
      expect(direct.headers).not.toHaveProperty("originator")
      expect(direct.baseURL).toBe("https://api.openai.com/v1")
      expect(provider.headers).not.toHaveProperty("x-codex-beta-features")
      expect(direct.hasHttpHooks).toBe(false)
      expect(provider.headers).not.toHaveProperty("originator")
      expect(required(yield* models.get(Provider.ID.openai, Model.ID.make("gpt-4.1"))).enabled).toBe(true)
    }),
  )

  it.effect("reloads providers on a switch only when the ChatGPT login changes", () =>
    Effect.gen(function* () {
      const catalog = yield* Provider.Service
      const credentials = yield* Credential.Service
      yield* catalog.transform((catalog) => {
        catalog.update(Provider.ID.openai, () => {})
      })
      const first = yield* credentials.create({
        integrationID: Integration.ID.make("openai"),
        value: Credential.Key.make({ type: "key", key: "sk-first" }),
      })
      yield* addPlugin()
      const folds = { count: 0 }
      yield* catalog.transform(() => {
        folds.count++
      })
      const before = folds.count

      yield* credentials.create({
        integrationID: Integration.ID.make("openai"),
        value: Credential.Key.make({ type: "key", key: "sk-second" }),
      })
      yield* credentials.activate(first.id)
      yield* drain
      expect(folds.count).toBe(before)

      yield* credentials.create({
        integrationID: Integration.ID.make("openai"),
        value: Credential.OAuth.make({
          type: "oauth",
          methodID: Integration.MethodID.make("chatgpt-browser"),
          access: "chatgpt-token",
          refresh: "refresh",
          expires: Date.now() + 60_000,
          metadata: { accountID: "acct_123" },
        }),
      })
      yield* drain
      expect(folds.count).toBeGreaterThan(before)
      expect(required(yield* catalog.get(Provider.ID.openai)).headers).toMatchObject({
        "chatgpt-account-id": "acct_123",
      })
    }),
  )

  it.effect("omits the default output limit from OpenAI steps and compaction", () =>
    Effect.gen(function* () {
      yield* addPlugin()
      const hooks = yield* PluginHooks.Service
      const maxTokens = (providerID: Provider.ID) =>
        Effect.gen(function* () {
          const draft = {
            sessionID: Session.ID.make("ses_test"),
            model: Model.Ref.make({ providerID, id: Model.ID.make("gpt-5.5") }),
            system: [],
            messages: [],
            options: { maxTokens: 128_000 },
          }
          const events = [
            yield* hooks.trigger("session", "context", { ...draft, agent: Agent.ID.make("build"), tools: {} }),
            yield* hooks.trigger("session", "compaction", { ...draft, agent: Agent.ID.make("build"), tools: {} }),
          ]
          return events.map((event) => event.options.maxTokens)
        })

      expect(yield* maxTokens(Provider.ID.openai)).toEqual([undefined, undefined])
      expect(yield* maxTokens(Provider.ID.azure)).toEqual([128_000, 128_000])
    }),
  )

  it.effect("selects WebSocket only from explicit policy", () =>
    Effect.gen(function* () {
      const credentials = yield* Credential.Service
      yield* credentials.create({
        integrationID: Integration.ID.make("openai"),
        value: Credential.Key.make({ type: "key", key: "sk-test" }),
      })
      yield* addPlugin()
      yield* addGithubCopilotPlugin()
      const transport = SessionModelTransport.Service.of({
        context: () => Context.empty(),
        close: () => Effect.void,
        closeAll: Effect.void,
      })
      const sessionID = Session.ID.make("ses_websocket_hooks")
      const agentID = Agent.ID.make("build")
      const api = openai().model("gpt-5.5").api
      const prepare = (preference?: Provider.Transport) =>
        Effect.gen(function* () {
          const model = SessionRunnerModel.resolved(
            languageModel({ id: "gpt-5.5", provider: Provider.ID.azure, api }),
            {
              capabilities: { tools: true, input: ["text"], output: ["text"] },
              cost: [],
              limit: { context: 200_000, output: 32_000 },
              transport: preference,
            },
          )
          const requests = yield* SessionModelRequest.Service
          return yield* requests.primary({
            session: Session.Info.make({
              id: sessionID,
              projectID: Project.ID.global,
              cost: Money.USD.zero,
              tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
              time: { created: DateTime.makeUnsafe(0), updated: DateTime.makeUnsafe(0) },
              location: Location.Ref.make({ directory: AbsolutePath.make("/project") }),
            }),
            agent: agentID,
            model,
            tools: { definitions: [], execute: () => Effect.die("unused tool execution") },
            system: [],
            messages: [],
            webSocket: "session",
          })
        }).pipe(
          Effect.provide(SessionModelRequest.layer),
          Effect.provideService(SessionModelTransport.Service, transport),
        )

      const prepared = yield* prepare("websocket")
      const defaulted = yield* prepare()
      const disabled = yield* prepare("http")

      expect(prepared.options.webSocket).toEqual({ session: sessionID, idleTimeout: 30 * 60 * 1000 })
      expect(prepared.options.http).toBeUndefined()
      expect(defaulted.options.webSocket).toBeUndefined()
      expect(disabled.options.webSocket).toBeUndefined()
    }),
  )

  it.effect("activates and deactivates Persistent instructions only for root Astra sessions", () =>
    Effect.gen(function* () {
      const { model, step, sessionID } = yield* persistentSteps()
      expect(yield* step({ parentID: sessionID })).toEqual([])
      expect(yield* step({ model: { ...model, variant: Model.VariantID.make("high") } })).toEqual([])
      expect(yield* step({ model: { ...model, id: Model.ID.make("gpt-6.2-astra") } })).toEqual([])
      const messages = yield* step({ wake: true })
      const first = required(messages[0])
      expect(first.text).toContain("1970-01-02T00:00:00.000Z")
      expect(first.text).toContain("<persistent_mode>")
      const high = { ...model, variant: Model.VariantID.make("high") }
      const off = required((yield* step({ model: high, messages }))[0])
      expect(off.text).toContain("disabled")
      const disabled = [...messages, off]
      expect(yield* step({ model: high, messages: disabled })).toEqual([])
      const reactivated = yield* step({ messages: disabled })
      expect(reactivated[0]?.text).toContain("<persistent_mode>")
      // Switching to another provider also deactivates Persistent mode.
      const otherProvider = Model.Ref.make({
        providerID: Provider.ID.make("anthropic"),
        id: Model.ID.make("claude-opus-4-6"),
      })
      expect((yield* step({ model: otherProvider, messages: [...disabled, ...reactivated] }))[0]?.text).toContain(
        "disabled",
      )
    }),
  )

  it.effect("emits only a clock reminder at the one-second boundary", () =>
    Effect.gen(function* () {
      const { step } = yield* persistentSteps()
      const messages = yield* step()
      yield* TestClock.adjust("999 millis")
      expect(yield* step({ messages })).toEqual([])
      yield* TestClock.adjust("1 millis")
      expect(yield* step({ messages })).toMatchObject([{ text: "Current UTC time: 1970-01-01T00:00:01.000Z" }])
    }),
  )

  it.effect("grants a new task a fresh day even before the renewal threshold", () =>
    Effect.gen(function* () {
      const { step } = yield* persistentSteps()
      const messages = yield* step()
      yield* TestClock.adjust("1 hour")
      expect((yield* step({ messages, wake: true }))[0]?.text).toContain("1970-01-02T01:00:00.000Z")
    }),
  )

  it.effect("renews an ongoing task at twelve hours", () =>
    Effect.gen(function* () {
      const { step } = yield* persistentSteps()
      const messages = yield* step()
      yield* TestClock.adjust("43199 seconds")
      const before = yield* step({ messages })
      expect(before).toHaveLength(1)
      expect(before[0]?.text).toContain("Current UTC time:")
      yield* TestClock.adjust("1 second")
      expect((yield* step({ messages: [...messages, ...before] }))[0]?.text).toContain("1970-01-02T12:00:00.000Z")
    }),
  )

  it.effect("renews from the actual late step and restores that deadline after compaction", () =>
    Effect.gen(function* () {
      const { step } = yield* persistentSteps()
      const messages = yield* step()
      yield* TestClock.adjust("15 hours")
      const late = yield* step({ messages })
      expect(late[0]?.text).toContain("1970-01-02T15:00:00.000Z")
      yield* TestClock.adjust("1 hour")
      const restored = yield* step()
      expect(restored[0]?.text).toContain("<persistent_mode>")
      expect(restored[0]?.text).toContain("1970-01-02T15:00:00.000Z")
    }),
  )

  it.effect("carries the active deadline through compaction and forgets it when the execution ends", () =>
    Effect.gen(function* () {
      const bus = yield* Bus.Service
      const sessions = yield* Session.Service
      const location = yield* Location.Service
      const session = yield* sessions.create({ location: { directory: location.directory } })
      const { model, step, sessionID } = yield* persistentSteps(session.id)
      const grant = yield* step()
      const deadline = (items: SessionMessage.System[]) => required(items[0]).metadata?.["openai.deadline"]
      yield* TestClock.adjust("3 hours")
      expect(deadline(yield* step())).toBe(deadline(grant))
      yield* bus.publish(SessionEvent.Execution.Succeeded, { sessionID })
      yield* drain
      const next = yield* step()
      expect(deadline(next)).not.toBe(deadline(grant))
      yield* TestClock.adjust("1 hour")
      yield* bus.publish(SessionEvent.Execution.Interrupted, { sessionID, reason: "user" })
      yield* drain
      expect(deadline(yield* step())).not.toBe(deadline(next))
      // Recovered history takes precedence and repopulates the fallback before the next cut.
      yield* step({ messages: grant })
      expect(deadline(yield* step())).toBe(deadline(grant))
      yield* step({ messages: grant, model: { ...model, variant: Model.VariantID.make("high") } })
      expect(deadline(yield* step())).not.toBe(deadline(grant))
    }),
  )

  it.effect("exposes the persistent variant on OpenAI gpt-6.3-astra for both API key and OAuth", () =>
    Effect.gen(function* () {
      const providers = yield* Provider.Service
      const models = yield* Model.Service
      const credentials = yield* Credential.Service
      const astra = Model.Info.make({
        ...Model.Info.default(Provider.ID.openai, Model.ID.make("gpt-6.3-astra")),
        variants: [{ id: Model.VariantID.make("high"), settings: { reasoningEffort: "high" } }],
      })
      const astra62 = Model.Info.make({
        ...Model.Info.default(Provider.ID.openai, Model.ID.make("gpt-6.2-astra")),
        variants: [{ id: Model.VariantID.make("high"), settings: { reasoningEffort: "high" } }],
      })
      yield* providers.transform((editor) => {
        editor.add({
          info: Provider.Info.make({
            id: Provider.ID.openai,
            name: "OpenAI",
            activation: "auto",
            package: "@opencode/ai/providers/openai",
          }),
          models: [astra, astra62],
        })
      })
      yield* credentials.create({
        integrationID: Integration.ID.make("openai"),
        value: Credential.Key.make({ type: "key", key: "sk-test" }),
        activate: true,
      })
      yield* addPlugin()

      const expectedVariants = [
        { id: Model.VariantID.make("high"), settings: { reasoningEffort: "high" } },
        {
          id: Model.VariantID.make("persistent"),
          settings: {
            reasoningEffort: "disabled",
            reasoningSummary: "auto",
            include: ["reasoning.encrypted_content"],
          },
        },
      ]
      expect(required(yield* models.get(Provider.ID.openai, Model.ID.make("gpt-6.3-astra"))).variants).toEqual(
        expectedVariants,
      )
      expect(
        required(yield* models.get(Provider.ID.openai, Model.ID.make("gpt-6.2-astra"))).variants.map((v) => v.id),
      ).toEqual([Model.VariantID.make("high")])

      // Switching to OAuth keeps the same persistent variant.
      yield* credentials.create({
        integrationID: Integration.ID.make("openai"),
        value: Credential.OAuth.make({
          type: "oauth",
          methodID: Integration.MethodID.make("chatgpt-token-sharing"),
          access: "access",
          refresh: "refresh",
          expires: Date.now() + 60_000,
        }),
        activate: true,
      })
      yield* drain

      expect(required(yield* models.get(Provider.ID.openai, Model.ID.make("gpt-6.3-astra"))).variants).toEqual(
        expectedVariants,
      )
    }),
  )
})
