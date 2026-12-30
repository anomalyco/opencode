import { Money } from "@opencode/schema/money"
import { Agent } from "@opencode/schema/agent"
import { Session } from "@opencode/core/session"
import { SessionEvent } from "@opencode/core/session/event"
import { InstructionEntry } from "@opencode/core/session/instruction-entry"
import { InstructionState } from "@opencode/core/session/instruction-state"
import { SessionHistory } from "@opencode/core/session/history"
import { Instructions } from "@opencode/core/instructions/index"
import { Database } from "@opencode/core/database/database"
import { SessionMessage } from "@opencode/core/session/message"
import { Message } from "@opencode/ai/effect"
import { openai } from "@opencode/ai/providers/openai"
import { describe, expect } from "bun:test"
import { Context, DateTime, Effect } from "effect"
import { TestClock } from "effect/testing"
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
import { PersistentPlugin } from "@opencode/core/plugin/persistent"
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
import { SessionAffinity } from "@opencode/core/session/affinity"
import { languageModel } from "../../../ai/test/lib/model"

const it = testEffect(PluginTestLayer)

const addPlugin = Effect.fn(function* () {
  const plugin = yield* Plugin.Service
  const host = yield* PluginHost.make(plugin, "test")
  yield* OpenAIPlugin.effect(host)
  yield* PersistentPlugin.effect(host)
})

// A catalog whose OpenAI entry carries the given subscription model lists; `lists.current` can be swapped before a refresh.
const subscriptionCatalog = (lists: { current: ModelsDev.Snapshot["subscriptions"] }) =>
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
          label: "Codex browser",
        },
        {
          id: Integration.MethodID.make("chatgpt-headless"),
          type: "oauth",
          label: "Codex device code",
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
        expect(childRequest.headers).toMatchObject({ "session-id": SessionAffinity.cacheKey(child, "build") })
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
      const list = (input: string[]) => ({
        "openai-codex": [
          { id: "gpt-5.5" },
          { id: "gpt-6-sol", modalities: { input, output: ["text"] } },
          { id: "gpt-6-sol-fast" },
          { id: "gpt-image-2" },
        ],
      })
      const lists = { current: list(["text", "audio"]) }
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

      const sol = models.get(Provider.ID.openai, Model.ID.make("gpt-6-sol"))
      expect((yield* sol)?.capabilities.input).toEqual(["text", "audio"])
      lists.current = list(["text"])
      yield* bus.publish(ModelsDev.Event.Refreshed, {})
      yield* drain
      expect((yield* sol)?.capabilities.input).toEqual(["text"])

      lists.current = { "openai-codex": [{ id: "gpt-7" }] }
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

  it.effect("keeps Persistent instructions in session context while the Persistent variant is selected", () =>
    Effect.gen(function* () {
      yield* addPlugin()
      const hooks = yield* PluginHooks.Service
      const bus = yield* Bus.Service
      const sessions = yield* Session.Service
      const location = yield* Location.Service
      const entries = yield* InstructionEntry.Service
      const astra = (variant: string) =>
        Model.Ref.make({
          providerID: Provider.ID.openai,
          id: Model.ID.make("gpt-6.3-astra"),
          variant: Model.VariantID.make(variant),
        })
      const session = yield* sessions.create({ location, model: astra("persistent") })
      const keys = entries.list(session.id).pipe(Effect.map((items) => items.map((item) => item.key)))
      const select = (model: Model.Ref) =>
        bus.publish(SessionEvent.ModelSelected, { sessionID: session.id, model }).pipe(Effect.andThen(drain))

      expect(yield* keys).toEqual([])
      // A prompt syncs before its first step reads instructions.
      yield* hooks.trigger("session", "prompt", {
        sessionID: session.id,
        messageID: SessionMessage.ID.create(),
        prompt: { text: "start" },
        delivery: "steer",
      })
      expect(yield* keys).toEqual(["openai.persistent-mode"])
      const { db } = yield* Database.Service
      const history = Effect.gen(function* () {
        const instructions = yield* entries.load(session.id)
        yield* InstructionState.prepare(db, bus, instructions, session.id)
        return yield* SessionHistory.entriesForRunner(db, session.id, instructions, "local")
      })
      expect(Instructions.join((yield* history).initial)).toContain("<persistent_mode>")

      yield* select(astra("high"))
      expect(yield* keys).toEqual([])
      expect((yield* history).entries.at(-1)?.message).toMatchObject({
        type: "system",
        text: 'The context under "openai.persistent-mode" no longer applies. Disregard it.',
      })
      const providers = yield* Provider.Service
      const gateway = Model.Ref.make({ ...astra("persistent"), providerID: Provider.ID.opencode })
      yield* providers.transform((editor) => {
        editor.add({
          info: Provider.Info.make({
            id: gateway.providerID,
            name: "OpenCode",
            activation: "auto",
            package: "@opencode/ai/providers/openai/responses",
          }),
          models: [
            Model.Info.make({
              ...Model.Info.default(gateway.providerID, gateway.id),
              variants: [{ id: Model.VariantID.make("persistent"), settings: { reasoningEffort: "disabled" } }],
            }),
          ],
        })
      })
      yield* select(gateway)
      expect(yield* keys).toEqual(["openai.persistent-mode"])
      yield* select(Model.Ref.make({ providerID: Provider.ID.make("anthropic"), id: Model.ID.make("claude") }))
      expect(yield* keys).toEqual([])
    }),
  )

  it.effect("follows the agent's model for Persistent mode when the session has none", () =>
    Effect.gen(function* () {
      yield* addPlugin()
      const plugin = yield* Plugin.Service
      const host = yield* PluginHost.make(plugin, "test")
      yield* host.agent.transform((editor) =>
        editor.update("build", (agent) => {
          agent.model = {
            providerID: Provider.ID.openai,
            id: Model.ID.make("gpt-6.3-astra"),
            variant: Model.VariantID.make("persistent"),
          }
        }),
      )
      const hooks = yield* PluginHooks.Service
      const bus = yield* Bus.Service
      const sessions = yield* Session.Service
      const location = yield* Location.Service
      const entries = yield* InstructionEntry.Service
      const session = yield* sessions.create({ location, agent: Agent.ID.make("build") })
      const keys = entries.list(session.id).pipe(Effect.map((items) => items.map((item) => item.key)))

      yield* hooks.trigger("session", "prompt", {
        sessionID: session.id,
        messageID: SessionMessage.ID.create(),
        prompt: { text: "start" },
        delivery: "steer",
      })
      expect(yield* keys).toEqual(["openai.persistent-mode"])
      yield* host.agent.transform((editor) =>
        editor.update("build", (agent) => {
          agent.model = { providerID: Provider.ID.openai, id: Model.ID.make("gpt-6.3-astra") }
        }),
      )
      yield* bus.publish(SessionEvent.AgentSelected, { sessionID: session.id, agent: Agent.ID.make("build") })
      yield* drain
      expect(yield* keys).toEqual([])
    }),
  )

  it.effect("records Persistent deadline and clock reminders before steps, and sends them as developer messages", () =>
    Effect.gen(function* () {
      yield* addPlugin()
      const hooks = yield* PluginHooks.Service
      const bus = yield* Bus.Service
      const sessions = yield* Session.Service
      const location = yield* Location.Service
      const astra = (variant: string) =>
        Model.Ref.make({
          providerID: Provider.ID.openai,
          id: Model.ID.make("gpt-6.3-astra"),
          variant: Model.VariantID.make(variant),
        })
      const session = yield* sessions.create({ location, model: astra("persistent") })
      yield* hooks.trigger("session", "prompt", {
        sessionID: session.id,
        messageID: SessionMessage.ID.create(),
        prompt: { text: "start" },
        delivery: "steer",
      })
      // Records each step's reminders as the runner does: the plugin reads its state back from them.
      const step = (first: boolean) =>
        Effect.gen(function* () {
          const event = yield* hooks.trigger("session", "experimental.step", {
            sessionID: session.id,
            first,
            messages: [],
          })
          yield* Effect.forEach(event.messages, (item) =>
            bus.publish(SessionEvent.Synthetic, { sessionID: session.id, text: item.text, metadata: item.metadata }),
          )
          return event.messages
        })
      const texts = (first: boolean) => step(first).pipe(Effect.map((items) => items.map((item) => item.text)))
      const budget = (deadline: string) =>
        expect.stringMatching(
          new RegExp(
            `^<developer_instructions># Instructions\\n[^]*</developer_instructions>\\n\\nThe task deadline is ${deadline}\\.$`,
          ),
        )
      const clock = (at: string) => `<current_time_reminder>It is ${at}.</current_time_reminder>`

      const started = yield* step(true)
      expect(started.map((item) => item.text)).toEqual([
        budget("1970-01-02 00:00:00 UTC"),
        clock("1970-01-01 00:00:00 UTC"),
      ])
      // Nothing happened since, as when a control or a move takes over the boundary: no new turn.
      expect(yield* texts(true)).toEqual([])
      // At most one clock reminder a second.
      expect(yield* texts(false)).toEqual([])
      yield* TestClock.adjust("1 second")
      expect(yield* texts(false)).toEqual([clock("1970-01-01 00:00:01 UTC")])
      yield* TestClock.adjust("12 hours")
      expect(yield* texts(false)).toEqual([
        "<developer_instructions>The task deadline is 1970-01-02 12:00:01 UTC. This replaces the previous task deadline.</developer_instructions>",
        clock("1970-01-01 12:00:01 UTC"),
      ])
      // A compacted window gets the full budget and the time again, even within the second.
      yield* bus.publish(SessionEvent.Compaction.Started, { sessionID: session.id, reason: "manual" })
      yield* bus.publish(SessionEvent.Compaction.Ended, { sessionID: session.id, reason: "manual", text: "summary" })
      expect(yield* texts(false)).toEqual([budget("1970-01-02 12:00:01 UTC"), clock("1970-01-01 12:00:01 UTC")])

      const context = yield* hooks.trigger("session", "context", {
        sessionID: session.id,
        agent: Agent.ID.make("build"),
        model: astra("persistent"),
        system: [],
        tools: {},
        options: {},
        messages: [Message.user("hello"), { ...Message.user(started[1].text), metadata: started[1].metadata }],
      })
      expect(context.messages.map((message) => message.role)).toEqual(["user", "system"])
      expect(Message.text(context.messages[1])).toBe(clock("1970-01-01 00:00:00 UTC"))

      yield* bus.publish(SessionEvent.ModelSelected, { sessionID: session.id, model: astra("high") })
      yield* drain
      expect(yield* texts(false)).toEqual(["The previous reasoning budget and deadline no longer apply."])
      expect(yield* texts(true)).toEqual([])
    }),
  )
  it.effect("reads the Persistent deadline back from history, so it outlives the plugin's memory", () =>
    Effect.gen(function* () {
      yield* addPlugin()
      const hooks = yield* PluginHooks.Service
      const bus = yield* Bus.Service
      const sessions = yield* Session.Service
      const location = yield* Location.Service
      const session = yield* sessions.create({
        location,
        model: Model.Ref.make({
          providerID: Provider.ID.openai,
          id: Model.ID.make("gpt-6.3-astra"),
          variant: Model.VariantID.make("persistent"),
        }),
      })
      yield* hooks.trigger("session", "prompt", {
        sessionID: session.id,
        messageID: SessionMessage.ID.create(),
        prompt: { text: "start" },
        delivery: "steer",
      })
      // A reminder an earlier process wrote before a compaction, which another process finished.
      yield* bus.publish(SessionEvent.Synthetic, {
        sessionID: session.id,
        text: "<current_time_reminder>It is 1970-01-01 00:00:00 UTC.</current_time_reminder>",
        metadata: { "openai.persistent-reminder": { clock: 0, budget: { deadline: 3_600_000, renewed: 0 } } },
      })
      yield* bus.publish(SessionEvent.Compaction.Started, { sessionID: session.id, reason: "manual" })
      yield* bus.publish(SessionEvent.Compaction.Ended, { sessionID: session.id, reason: "manual", text: "summary" })
      yield* TestClock.adjust("1 second")

      // Recovery resumes mid-turn, and the compacted window no longer shows the budget.
      const event = yield* hooks.trigger("session", "experimental.step", {
        sessionID: session.id,
        first: false,
        messages: [],
      })
      expect(event.messages.map((item) => item.text)).toEqual([
        expect.stringMatching(/The task deadline is 1970-01-01 01:00:00 UTC\.$/),
        "<current_time_reminder>It is 1970-01-01 00:00:01 UTC.</current_time_reminder>",
      ])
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
          models: [
            astra,
            astra62,
            Model.Info.make({
              ...astra,
              id: Model.ID.make("astra-chat"),
              modelID: astra.id,
              package: "@opencode/ai/providers/openai/chat",
            }),
          ],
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

      expect(required(yield* models.get(Provider.ID.openai, Model.ID.make("astra-chat"))).variants).toEqual(
        astra.variants,
      )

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
