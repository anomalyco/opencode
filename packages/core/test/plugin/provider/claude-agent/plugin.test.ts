import { Message, SystemPart } from "@opencode/ai/effect"
import type { LanguageModelV3, LanguageModelV3Prompt } from "@ai-sdk/provider"
import type { AccountInfo } from "@anthropic-ai/claude-agent-sdk"
import { AISDK } from "@opencode/core/aisdk"
import { Agent } from "@opencode/core/agent"
import { Bus } from "@opencode/core/bus"
import type { ClaudeIO } from "@opencode/core/plugin/provider/claude-agent/claude/io"
import { ClaudeSessions } from "@opencode/core/plugin/provider/claude-agent/claude/sessions"
import { RequestKind } from "@opencode/core/plugin/provider/claude-agent/language-model/request-kind"
import { ClaudeSystemPrompt } from "@opencode/core/plugin/provider/claude-agent/language-model/system-prompt"
import { ClaudeIntegration } from "@opencode/core/plugin/provider/claude-agent/integration"
import { ClaudeProvider } from "@opencode/core/plugin/provider/claude-agent/provider"
import { ClaudeContextCapsPlugin } from "@opencode/core/plugin/provider/claude-context-caps"
import { Config } from "@opencode/core/config"
import { Credential } from "@opencode/core/credential"
import { Database } from "@opencode/core/database/database"
import { Environment } from "@opencode/core/environment/index"
import { Integration } from "@opencode/core/integration"
import { KV } from "@opencode/core/kv"
import { Location } from "@opencode/core/location"
import { Model } from "@opencode/core/model"
import { Money } from "@opencode/schema/money"
import { Plugin } from "@opencode/core/plugin"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { PluginHost } from "@opencode/core/plugin/host"
import { ID, make } from "@opencode/core/plugin/provider/claude-agent/index"
import { Provider } from "@opencode/core/provider"
import { Session } from "@opencode/core/session"
import { SessionInbox } from "@opencode/core/session/inbox"
import { describe, expect } from "bun:test"
import { Effect, Option } from "effect"
import os from "node:os"
import path from "node:path"
import { FakeClaude } from "./lib/fake-claude"
import { FakeIO } from "./lib/fake-io"
import { TestSessions } from "./lib/sessions"
import { eventually } from "../../../lib/eventually"
import { testEffect } from "../../../lib/effect"
import { PluginTestLayer } from "../../fixture"

const it = testEffect(PluginTestLayer)
const integrationID = Integration.ID.make(ClaudeProvider.ID)
const haiku = Model.Ref.make({ providerID: ClaudeProvider.ID, id: Model.ID.make("haiku") })

// The registry outlives the plugin's scope in opencode, so each test closes its own, as an exiting opencode would.
const addPlugin = Effect.fn(function* (io: ClaudeIO.Interface) {
  const registry = ClaudeSessions.registry()
  yield* Effect.addFinalizer(() => registry.close())
  const host = yield* PluginHost.make(yield* Plugin.Service, ID)
  yield* make(io, registry).effect(host)
  return registry
})

const storage = Effect.gen(function* () {
  return PluginHost.storage(yield* KV.Service, ID)
})

const connect = Effect.gen(function* () {
  const credentials = yield* Credential.Service
  return yield* credentials.create({
    integrationID,
    value: Credential.External.make({
      type: "external",
      methodID: Integration.MethodID.make(ClaudeIntegration.METHOD_ID),
    }),
  })
})

const claudeModels = Effect.gen(function* () {
  const result: Model.Info[] = []
  const models = yield* Model.Service
  for (const model of yield* models.all()) {
    if (model.providerID === ClaudeProvider.ID) result.push(model)
  }
  return result
})

const connectionStatus = Effect.gen(function* () {
  const integrations = yield* Integration.Service
  const integration = yield* integrations.get(integrationID)
  return integration?.connections[0]?.status
})

function find(models: readonly Model.Info[], id: string) {
  const model = models.find((model) => model.id === id)
  if (!model) throw new Error(`Expected model ${id}`)
  return model
}

const price = [
  {
    input: Money.USDPerMillionTokens.make(3),
    output: Money.USDPerMillionTokens.make(15),
    cache: { read: Money.USDPerMillionTokens.make(0.3), write: Money.USDPerMillionTokens.make(3.75) },
  },
]

const apiKey: AccountInfo = { apiKeySource: "ANTHROPIC_API_KEY", apiProvider: "firstParty" }

// Stands in for models.dev, which lists prices before the plugin runs
const listPrice = Effect.fn(function* (providerID: Provider.ID, modelID: string) {
  const providers = yield* Provider.Service
  yield* providers.transform((editor) => {
    editor.add({
      info: Provider.Info.empty(providerID),
      models: [{ ...Model.Info.default(providerID, Model.ID.make(modelID)), cost: price }],
    })
  })
})

const sonnetCost = Effect.fn(function* (account: AccountInfo, env?: Record<string, string>) {
  const onConnect = FakeClaude.expectStartup({ account })
  const claude = FakeClaude.make([onConnect])
  yield* addPlugin(FakeIO.make({ claude, env }))
  yield* connect
  yield* Effect.promise(() => claude.reached(onConnect))
  const models = yield* eventually(claudeModels, (models) => models.length > 0)
  claude.check()
  return find(models, "sonnet").cost
})

describe("ClaudeAgentPlugin", () => {
  it.live("skips where opencode cannot start local processes", () =>
    Effect.gen(function* () {
      const claude = FakeClaude.make([])
      yield* addPlugin(FakeIO.make({ claude })).pipe(Effect.provideService(Environment.Service, Environment.bare()))
      const providers = yield* Provider.Service
      const integrations = yield* Integration.Service
      expect(yield* providers.get(ClaudeProvider.ID)).toBeUndefined()
      expect(yield* integrations.get(integrationID)).toBeUndefined()
    }),
  )
})

describe("ClaudeAgentPlugin models", () => {
  it.live("starts without models or a claude run, and connecting fills and saves the list", () =>
    Effect.gen(function* () {
      const onConnect = FakeClaude.expectStartup()
      const claude = FakeClaude.make([onConnect])
      yield* addPlugin(FakeIO.make({ claude }))
      expect(yield* claudeModels).toEqual([])
      expect(claude.runs).toHaveLength(0)

      yield* connect
      yield* Effect.promise(() => claude.reached(onConnect))
      const models = yield* eventually(claudeModels, (models) => models.length > 0)
      expect(models.map((model) => model.id)).not.toContain("default")
      const sonnet = find(models, "sonnet")
      expect(sonnet.variants).toContainEqual({ id: Model.VariantID.make("high"), settings: { effort: "high" } })
      expect(sonnet.limit).toEqual({ context: 1_000_000, output: 0 })
      expect(find(models, "haiku").family).toBe(Model.Family.make("claude-haiku"))
      for (const model of models) {
        expect(model.cost).toEqual([])
        expect(model.capabilities.input).toEqual(["text", "image", "pdf"])
      }
      const store = yield* storage
      expect(yield* store.get("models")).toHaveProperty("models.length", models.length)
      claude.check()
    }),
  )

  it.live("keeps every saved model ID usable when Claude Code lists a model under another name", () =>
    Effect.gen(function* () {
      const store = yield* storage
      yield* store.set("models", {
        models: [
          // The recorded list calls this model `fable`
          { id: "claude-fable-5-1", name: "Fable 5.1", efforts: [], resolvedModel: "claude-fable-5-1" },
          // and lists Sonnet 5 under its own ID, next to a `sonnet` that has moved to a newer version
          { id: "sonnet", name: "Sonnet 5", efforts: [], resolvedModel: "claude-sonnet-5" },
          { id: "claude-retired", name: "Retired", efforts: [] },
        ],
      })
      const claude = FakeClaude.make([FakeClaude.expectStartup()])
      yield* addPlugin(FakeIO.make({ claude }))
      yield* connect
      const models = yield* eventually(claudeModels, (models) => models.some((model) => model.id === "haiku"))
      expect(find(models, "claude-fable-5-1").status).toBe("active")
      expect(find(models, "fable").status).toBe("deprecated")
      expect(find(models, "claude-sonnet-5").status).toBe("active")
      expect(find(models, "claude-retired").status).toBe("deprecated")
      claude.check()
    }),
  )

  it.live("keeps the IDs another project folder saved after this one loaded", () =>
    Effect.gen(function* () {
      const store = yield* storage
      const haiku = { id: "haiku", name: "Haiku", efforts: [] }
      yield* store.set("models", { models: [haiku] })
      const claude = FakeClaude.make([FakeClaude.expectStartup()])
      yield* addPlugin(FakeIO.make({ claude }))
      yield* store.set("models", { models: [haiku, { id: "claude-elsewhere", name: "Elsewhere", efforts: [] }] })
      yield* connect
      const models = yield* eventually(claudeModels, (models) => models.some((model) => model.id === "sonnet"))
      expect(find(models, "claude-elsewhere").status).toBe("deprecated")
      claude.check()
    }),
  )

  it.live("starts with the saved list and its prices without running claude", () =>
    Effect.gen(function* () {
      const store = yield* storage
      const opus = "us.anthropic.claude-opus-4-6-v1[1m]"
      yield* store.set("models", {
        priceSource: "amazon-bedrock",
        models: [{ id: opus, name: "Opus", efforts: ["high"], contextWindow: 1_000_000, resolvedModel: opus }],
      })
      yield* listPrice(Provider.ID.amazonBedrock, "us.anthropic.claude-opus-4-6-v1")
      yield* connect
      const claude = FakeClaude.make([])
      yield* addPlugin(FakeIO.make({ claude }))
      const models = yield* claudeModels
      expect(models.map((model) => String(model.id))).toEqual([opus])
      expect(find(models, opus).limit.context).toBe(1_000_000)
      expect(find(models, opus).cost).toEqual(price)
      expect(claude.runs).toHaveLength(0)
    }),
  )

  it.live("names a model the way other providers do, and leaves raw IDs and custom names alone", () =>
    Effect.gen(function* () {
      const store = yield* storage
      const bedrock = "us.anthropic.claude-opus-4-6-v1"
      yield* store.set("models", {
        models: [
          { id: "opus", name: "Opus 5.5", efforts: [] },
          { id: "fable", name: "Fable", efforts: [] },
          { id: "sonnet[1m]", name: "Sonnet 4.6 (1M context)", efforts: [] },
          { id: bedrock, name: bedrock, efforts: [] },
          { id: "work", name: "Work model", efforts: [] },
        ],
      })
      yield* connect
      yield* addPlugin(FakeIO.make({ claude: FakeClaude.make([]) }))
      const models = yield* claudeModels
      expect(find(models, "opus").name).toBe("Claude Opus 5.5")
      expect(find(models, "fable").name).toBe("Claude Fable")
      expect(find(models, "sonnet[1m]").name).toBe("Claude Sonnet 4.6 (1M context)")
      expect(find(models, bedrock).family).toBe(Model.Family.make("claude-opus"))
      expect(find(models, bedrock).name).toBe(bedrock)
      expect(find(models, "work").name).toBe("Work model")
    }),
  )

  it.live("applies Claude context caps to subscription aliases and resolved IDs without prices", () =>
    Effect.gen(function* () {
      const plugin = yield* Plugin.Service
      yield* ClaudeContextCapsPlugin.effect(yield* PluginHost.make(plugin, ClaudeContextCapsPlugin.id))
      const store = yield* storage
      const providers = yield* Provider.Service
      yield* providers.transform((editor) => {
        editor.models.update(Provider.ID.anthropic, Model.ID.make("claude-next-1"), (model) => {
          model.family = Model.Family.make("claude-next")
          model.cost = price
        })
      })
      const large = { efforts: [], contextWindow: 1_000_000 }
      yield* store.set("models", {
        models: [
          { ...large, id: "opus", name: "Opus" },
          { ...large, id: "sonnet[1m]", name: "Sonnet 4.6" },
          { ...large, id: "work", name: "Work", resolvedModel: "claude-fable-5-1" },
          { id: "custom", name: "Opus", efforts: [] },
          { ...large, id: "preview", name: "Preview", resolvedModel: "claude-next-1" },
          { id: "haiku", name: "Custom", efforts: [], resolvedModel: "my-gateway-model" },
          { id: "us.anthropic.claude-3-5-haiku-20241022", name: "Legacy", efforts: [] },
        ],
      })
      yield* connect
      yield* addPlugin(FakeIO.make({ claude: FakeClaude.make([]) }))
      const models = yield* claudeModels
      expect(find(models, "opus").family).toBe(Model.Family.make("claude-opus"))
      expect(find(models, "sonnet[1m]").family).toBe(Model.Family.make("claude-sonnet"))
      expect(find(models, "work").family).toBe(Model.Family.make("claude-fable"))
      expect(find(models, "haiku").family).toBe(Model.Family.make("claude-haiku"))
      expect(find(models, "us.anthropic.claude-3-5-haiku-20241022").family).toBe(Model.Family.make("claude-haiku"))
      expect(find(models, "preview").family).toBe(Model.Family.make("claude-next"))
      expect(find(models, "preview").cost).toEqual([])
      expect(find(models, "preview").limit.context).toBe(432_000)
      expect(find(models, "work").limit.context).toBe(432_000)
      expect(find(models, "haiku").limit.context).toBe(432_000)
      expect(find(models, "custom").limit.context).toBe(1_000_000)
    }),
  )

  it.live("shows no cost for a subscription", () =>
    Effect.gen(function* () {
      yield* listPrice(Provider.ID.anthropic, "claude-sonnet-5-5")
      expect(yield* sonnetCost({ subscriptionType: "Claude Team", apiProvider: "firstParty" })).toEqual([])
    }),
  )

  it.live("shows Anthropic's prices for an API key login", () =>
    Effect.gen(function* () {
      yield* listPrice(Provider.ID.anthropic, "claude-sonnet-5-5")
      expect(yield* sonnetCost(apiKey)).toEqual(price)
    }),
  )

  it.live("shows no cost through a custom base URL, which bills in its own way", () =>
    Effect.gen(function* () {
      yield* listPrice(Provider.ID.anthropic, "claude-sonnet-5-5")
      expect(yield* sonnetCost(apiKey, { ANTHROPIC_BASE_URL: "https://gateway.example" })).toEqual([])
    }),
  )

  it.live("shows a cloud account its cloud's prices", () =>
    Effect.gen(function* () {
      yield* listPrice(Provider.ID.googleVertex, "claude-sonnet-5-5@default")
      expect(yield* sonnetCost({ apiProvider: "vertex" })).toEqual(price)
    }),
  )

  it.live("ignores a malformed saved list and checks claude when already connected", () =>
    Effect.gen(function* () {
      const store = yield* storage
      yield* store.set("models", [{ id: 1 }])
      yield* connect
      const atStart = FakeClaude.expectStartup()
      const claude = FakeClaude.make([atStart])
      yield* addPlugin(FakeIO.make({ claude }))
      yield* Effect.promise(() => claude.reached(atStart))
      yield* eventually(claudeModels, (models) => models.some((model) => model.id === "sonnet"))
      claude.check()
    }),
  )

  it.live("refreshes stale context windows on chat start and model switch without another process", () =>
    Effect.gen(function* () {
      const store = yield* storage
      const fable = { name: "Fable", efforts: [], resolvedModel: "claude-fable-5-1", contextWindow: 200_000 }
      const sonnet = { id: "sonnet", name: "Sonnet", efforts: [], contextWindow: 200_000 }
      const models = [{ ...fable, id: fable.resolvedModel }, { ...fable, id: "fable", hidden: true }, sonnet]
      yield* store.set("models", { models })
      yield* connect
      const startup = FakeClaude.expectStartup()
      startup.reply.models = startup.reply.models.filter((model) => model.value === "fable" || model.value === "sonnet")
      const change = FakeClaude.replay("controls").find(
        (step) => step.type === "exchange" && step.input.request?.subtype === "set_model",
      )
      if (!change) throw new Error("Missing model switch")
      const summary = FakeClaude.replay("startup").find(
        (step) => step.type === "exchange" && step.replies[0]?.response?.response?.model === "claude-sonnet-5-5",
      )
      if (!summary) throw new Error("Missing context summary")
      const followup = FakeClaude.expectTurn({ index: 1 })
      const claude = FakeClaude.make([
        startup,
        FakeClaude.expectTurn(),
        change,
        // The prompt must reach Claude before we release the context summary.
        { ...summary, hold: followup.started.promise },
        followup,
        FakeClaude.expectInterrupt(),
      ])
      const registry = yield* addPlugin(FakeIO.make({ claude, env: { CLAUDE_CODE_AUTO_COMPACT_WINDOW: "400000" } }))
      const aisdk = yield* AISDK.Service
      const sdk = yield* aisdk.runSDK({
        model: find(yield* claudeModels, "fable"),
        package: ClaudeProvider.PACKAGE,
        options: {},
      })
      const headers = { [RequestKind.SESSION_HEADER]: "session-a", [RequestKind.HEADER]: "primary" }
      const send = Effect.fn(function* (id: string, prompt: LanguageModelV3Prompt) {
        const model: LanguageModelV3 = sdk.sdk.languageModel(id)
        const result = yield* Effect.promise(() => model.doStream({ prompt, headers }))
        yield* Effect.promise(() => TestSessions.collect(result.stream))
      })
      yield* send("fable", TestSessions.prompt("Remember the marker COPPER-OTTER. Reply only with that marker."))
      const started = yield* eventually(claudeModels, (all) => find(all, "fable").limit.context === 1_000_000)

      // Another project refreshed the saved list while this process was running.
      yield* store.set("models", {
        models: models.map((model) =>
          model.id === "sonnet" ? { ...model, name: "Sonnet updated" } : { ...model, contextWindow: 1_000_000 },
        ),
      })
      yield* send("sonnet", TestSessions.followup())
      yield* registry.close()
      claude.check()
      expect(find(started, fable.resolvedModel).limit.context).toBe(1_000_000)
      yield* eventually(claudeModels, (all) => find(all, "sonnet").limit.context === 1_000_000)
      expect(yield* store.get("models")).toMatchObject({
        models: [
          { contextWindow: 1_000_000 },
          { contextWindow: 1_000_000 },
          { name: "Sonnet updated", contextWindow: 1_000_000 },
        ],
      })
      expect(claude.runs).toHaveLength(1)
      expect(claude.runs[0]!.env.CLAUDE_CODE_AUTO_COMPACT_WINDOW).toBeUndefined()
    }),
  )

  it.live("binds chats to plugin storage, and checks context sizes for models a chat reports without one", () =>
    Effect.gen(function* () {
      const store = yield* storage
      yield* store.set("models", { models: [{ id: "haiku", name: "Haiku", efforts: [], contextWindow: 123_456 }] })
      yield* connect
      const claude = FakeClaude.make(
        [FakeClaude.expectStartup(), FakeClaude.expectTurn(), FakeClaude.expectInterrupt()],
        { probes: true },
      )
      const registry = yield* addPlugin(FakeIO.make({ claude }))

      const aisdk = yield* AISDK.Service
      const sdk = yield* aisdk.runSDK({
        model: Model.Info.make({
          ...Model.Info.default(ClaudeProvider.ID, haiku.id),
          modelID: haiku.id,
          package: Provider.aisdk(ClaudeProvider.PACKAGE),
        }),
        package: ClaudeProvider.PACKAGE,
        options: {},
      })
      const model: LanguageModelV3 = sdk.sdk.languageModel("haiku")
      const result = yield* Effect.promise(() =>
        model.doStream({
          prompt: TestSessions.prompt("Remember the marker COPPER-OTTER. Reply only with that marker."),
          headers: { [RequestKind.SESSION_HEADER]: "session-a", [RequestKind.HEADER]: "primary" },
        }),
      )
      expect(TestSessions.text(yield* Effect.promise(() => TestSessions.collect(result.stream)))).toBe("COPPER-OTTER")
      expect(yield* store.get("sessions/session-a")).toMatchObject({ claudeSessionID: expect.any(String) })

      yield* eventually(claudeModels, (models) =>
        models.some((model) => model.id === "claude-sonnet-4-6" && model.limit.context === 200_000),
      )
      yield* registry.close()
      claude.check()
    }),
  )
})

describe("ClaudeAgentPlugin deleted sessions", () => {
  it.live("deleting a session stops its process and removes what was saved for it", () =>
    Effect.gen(function* () {
      const store = yield* storage
      const claude = FakeClaude.make(
        [FakeClaude.expectStartup(), FakeClaude.expectTurn(), FakeClaude.expectInterrupt()],
        { probes: true },
      )
      yield* addPlugin(FakeIO.make({ claude }))
      const location = yield* Location.Service
      const sessions = yield* Session.Service
      const session = yield* sessions.create({ location: { directory: location.directory } })
      const aisdk = yield* AISDK.Service
      const sdk = yield* aisdk.runSDK({
        model: Model.Info.make({
          ...Model.Info.default(ClaudeProvider.ID, haiku.id),
          modelID: haiku.id,
          package: Provider.aisdk(ClaudeProvider.PACKAGE),
        }),
        package: ClaudeProvider.PACKAGE,
        options: {},
      })
      const model: LanguageModelV3 = sdk.sdk.languageModel("haiku")
      const result = yield* Effect.promise(() =>
        model.doStream({
          prompt: TestSessions.prompt("Remember the marker COPPER-OTTER. Reply only with that marker."),
          headers: { [RequestKind.SESSION_HEADER]: session.id, [RequestKind.HEADER]: "primary" },
        }),
      )
      yield* Effect.promise(() => TestSessions.collect(result.stream))
      yield* store.set(`sessions/${session.id}:/claude-work`, { claudeSessionID: "other-folder" })
      yield* store.set(`accounts/${session.id}`, "/claude-work")

      yield* sessions.remove(session.id)
      yield* Effect.promise(() => claude.runs[0]!.closed)
      yield* eventually(store.scan({ prefix: "" }), (saved) => saved.entries.every((entry) => entry.key === "models"))
      claude.check()
    }),
  )
})

describe("ClaudeAgentPlugin idle subagents", () => {
  it.live("a subagent's process stops once it goes idle with no background work left", () =>
    Effect.gen(function* () {
      const claude = FakeClaude.make(
        [
          FakeClaude.expectStartup(),
          FakeClaude.expectTurn(),
          FakeClaude.expectTurn({ index: 1 }),
          FakeClaude.expectInterrupt(),
        ],
        { probes: true },
      )
      yield* addPlugin(FakeIO.make({ claude }))
      const location = yield* Location.Service
      const sessions = yield* Session.Service
      const hooks = yield* PluginHooks.Service
      const parent = yield* sessions.create({ location: { directory: location.directory } })
      const child = yield* sessions.create({ parentID: parent.id })
      const aisdk = yield* AISDK.Service
      const sdk = yield* aisdk.runSDK({
        model: Model.Info.make({
          ...Model.Info.default(ClaudeProvider.ID, haiku.id),
          modelID: haiku.id,
          package: Provider.aisdk(ClaudeProvider.PACKAGE),
        }),
        package: ClaudeProvider.PACKAGE,
        options: {},
      })
      const model: LanguageModelV3 = sdk.sdk.languageModel("haiku")
      const reply = (prompt: LanguageModelV3Prompt) =>
        Effect.promise(() =>
          model
            .doStream({ prompt, headers: { [RequestKind.SESSION_HEADER]: child.id, [RequestKind.HEADER]: "primary" } })
            .then((result) => TestSessions.collect(result.stream)),
        )
      yield* reply(TestSessions.prompt("Remember the marker COPPER-OTTER. Reply only with that marker."))

      // Its shell will wake it again, so the next request reaches the same process.
      yield* hooks.trigger("session", "experimental.idle", {
        sessionID: child.id,
        background: [{ kind: "shell", sessionID: child.id, shellID: "shell-a", command: "sleep 60" }],
      })
      yield* reply(TestSessions.followup())
      expect(claude.runs).toHaveLength(1)

      // The idle timeout is minutes away, so only the idle hook can have stopped it.
      yield* hooks.trigger("session", "experimental.idle", { sessionID: child.id, background: [] })
      yield* Effect.promise(() => claude.runs[0]!.closed)
      claude.check()
    }),
  )
})

describe("ClaudeAgentPlugin connection", () => {
  const login = Effect.fn(function* (credentialID?: string) {
    const integrations = yield* Integration.Service
    yield* integrations.connection.external({
      integrationID,
      methodID: Integration.MethodID.make(ClaudeIntegration.METHOD_ID),
      answer: credentialID ? { credentialID } : {},
    })
  })

  it.live("rejects a missing Claude Code before saving a login", () =>
    Effect.gen(function* () {
      yield* addPlugin({ ...FakeIO.make({ claude: FakeClaude.make([]) }), which: () => undefined })
      expect((yield* Effect.flip(login())).message).toContain("Claude Code is not installed")
      const credentials = yield* Credential.Service
      expect(yield* credentials.list(integrationID)).toHaveLength(0)
    }),
  )

  it.live("checks the current Claude Code login even with saved models and reports startup and version errors", () =>
    Effect.gen(function* () {
      const old = FakeClaude.expectStartup()
      old.reply.claude_code_version = "2.1.247"
      const claude = FakeClaude.make([
        FakeClaude.expectStartup({ recording: "startup-logged-out" }),
        FakeClaude.expectStartup({ exitCode: 1 }),
        old,
        FakeClaude.expectStartup(),
      ])
      const store = yield* storage
      yield* store.set("models", { models: [{ id: "sonnet", name: "Sonnet", efforts: [] }] })
      yield* addPlugin(FakeIO.make({ claude }))
      expect((yield* Effect.flip(login())).message).toContain("claude auth login")
      expect((yield* Effect.flip(login())).message).toContain("code 1")
      expect((yield* Effect.flip(login())).message).toContain("claude update")
      yield* login()
      const credentials = yield* Credential.Service
      expect(yield* credentials.list(integrationID)).toHaveLength(1)
      expect(yield* connectionStatus).toBeUndefined()
      claude.check()
    }),
  )

  it.live("rechecks only the selected login without replacing or relabeling any credentials", () =>
    Effect.gen(function* () {
      const release = Promise.withResolvers<void>()
      const delayed = FakeClaude.expectStartup({ recording: "startup-logged-out", hold: release.promise })
      const back = FakeClaude.expectStartup()
      const claude = FakeClaude.make([
        FakeClaude.expectStartup(),
        FakeClaude.expectStartup(),
        FakeClaude.expectStartup({ recording: "startup-logged-out" }),
        FakeClaude.expectStartup(),
        FakeClaude.expectStartup(),
        delayed,
        back,
      ])
      yield* addPlugin(FakeIO.make({ claude }))
      const credentials = yield* Credential.Service
      const integrations = yield* Integration.Service
      yield* login()
      const [work] = yield* credentials.list(integrationID)
      yield* credentials.update(work.id, { label: "Work" })
      yield* login()
      const personal = (yield* credentials.list(integrationID)).find((item) => item.id !== work.id)
      if (!personal) throw new Error("Expected a separate Claude Agent login")
      expect(personal.label).not.toBe("Work")
      yield* credentials.update(personal.id, { label: "Personal" })
      const before = yield* credentials.list(integrationID)
      const problem = { status: "needs_auth" as const, message: "Sign in again" }
      yield* integrations.connection.status({
        integrationID,
        connection: { type: "credential", method: "external", id: work.id, label: "Work" },
        status: problem,
      })
      expect((yield* Effect.flip(login(work.id))).message).toContain("claude auth login")
      expect(yield* credentials.list(integrationID)).toEqual(before)
      expect(yield* connectionStatus).toBeUndefined()
      expect((yield* integrations.get(integrationID))?.connections).toContainEqual(
        expect.objectContaining({ id: work.id, status: problem }),
      )
      yield* login(work.id)
      yield* login(work.id)
      expect(yield* credentials.list(integrationID)).toMatchObject([
        { id: personal.id, label: "Personal" },
        { id: work.id, label: "Work" },
      ])
      expect(yield* connectionStatus).toBeUndefined()
      yield* credentials.activate(personal.id)
      yield* Effect.promise(() => claude.started(delayed))
      yield* credentials.activate(work.id)
      release.resolve()
      yield* Effect.promise(() => claude.reached(back))
      expect(yield* connectionStatus).toBeUndefined()
      claude.check()
    }),
  )

  it.live("does not report a late startup probe against a newly activated login", () =>
    Effect.gen(function* () {
      const first = yield* connect
      yield* connect
      const release = Promise.withResolvers<void>()
      const startup = FakeClaude.expectStartup({ recording: "startup-logged-out", hold: release.promise })
      const resume = Promise.withResolvers<void>()
      const switched = FakeClaude.expectStartup({ hold: resume.promise })
      const claude = FakeClaude.make([startup, switched])
      yield* addPlugin(FakeIO.make({ claude }))
      yield* Effect.promise(() => claude.started(startup))
      const credentials = yield* Credential.Service
      yield* credentials.activate(first.id)
      release.resolve()
      yield* Effect.promise(() => claude.started(switched))
      const status = yield* connectionStatus
      resume.resolve()
      yield* Effect.promise(() => claude.reached(switched))
      expect(status).toBeUndefined()
      claude.check()
    }),
  )

  it.live("uses the configured login folder for setup and the probe", () =>
    Effect.gen(function* () {
      const claude = FakeClaude.make([FakeClaude.expectStartup({ recording: "startup-logged-out" })])
      yield* addPlugin(FakeIO.make({ claude }))
      const providers = yield* Provider.Service
      const integrations = yield* Integration.Service
      const configDir = path.join(os.homedir(), "Claude Work")
      yield* providers.transform((editor) => {
        editor.update(ClaudeProvider.ID, (provider) => {
          provider.settings = { configDir: ["~/Claude Work", "~/other"] }
        })
      })
      const setup = yield* eventually(integrations.get(integrationID), (info) => info?.metadata?.configDir === configDir)
      expect(setup?.metadata?.shell).toBe(process.platform === "win32" ? "powershell" : "posix")
      expect((yield* Effect.flip(login())).message).toContain(configDir)
      expect(claude.runs[0]?.env.CLAUDE_CONFIG_DIR).toBe(configDir)
      claude.check()
    }),
  )

  it.live("rejects an unrelated or missing credential without creating a new login", () =>
    Effect.gen(function* () {
      const credentials = yield* Credential.Service
      const other = yield* credentials.create({
        integrationID: Integration.ID.make("azure"),
        value: Credential.External.make({
          type: "external",
          methodID: Integration.MethodID.make(ClaudeIntegration.METHOD_ID),
        }),
      })
      yield* addPlugin(FakeIO.make({ claude: FakeClaude.make([]) }))
      for (const id of [other.id, Credential.ID.create()]) {
        expect((yield* Effect.flip(login(id))).message).toContain("Credential not found")
      }
      expect(yield* credentials.list(integrationID)).toHaveLength(0)
      expect(yield* credentials.get(other.id)).toEqual(other)
    }),
  )

  it.live("connecting without claude installed asks the user to install it", () =>
    Effect.gen(function* () {
      const claude = FakeClaude.make([])
      yield* addPlugin({ ...FakeIO.make({ claude }), which: () => undefined })
      yield* connect
      const status = yield* eventually(connectionStatus, (status) => status !== undefined)
      expect(status).toMatchObject({ status: "needs_auth", url: "https://code.claude.com/docs/en/setup" })
      expect(yield* claudeModels).toEqual([])
      expect(claude.runs).toHaveLength(0)
    }),
  )

  it.live("connecting while logged out of claude asks the user to sign in", () =>
    Effect.gen(function* () {
      const onConnect = FakeClaude.expectStartup({ recording: "startup-logged-out" })
      const claude = FakeClaude.make([onConnect])
      yield* addPlugin(FakeIO.make({ claude }))
      yield* connect
      yield* Effect.promise(() => claude.reached(onConnect))
      const status = yield* eventually(connectionStatus, (status) => status !== undefined)
      expect(status).toMatchObject({ status: "needs_auth", message: expect.stringContaining("claude auth login") })
      claude.check()
    }),
  )

  it.live("connecting with an old claude still lists its models", () =>
    Effect.gen(function* () {
      const onConnect = FakeClaude.expectStartup()
      onConnect.reply.claude_code_version = "2.1.247"
      const claude = FakeClaude.make([onConnect])
      yield* addPlugin(FakeIO.make({ claude }))
      yield* connect
      yield* eventually(claudeModels, (models) => models.length > 0)
      expect(yield* connectionStatus).toBeUndefined()
      claude.check()
    }),
  )
})

describe("ClaudeAgentPlugin session hooks", () => {
  const hookEvent = (sessionID: Session.ID, agent = "build") => ({
    sessionID,
    agent: Agent.ID.make(agent),
    model: haiku,
    system: [] as SystemPart[],
    messages: [] as Message[],
    options: { maxTokens: 32_000 } as Record<string, unknown>,
    tools: {},
  })

  const newSession = Effect.gen(function* () {
    const location = yield* Location.Service
    const sessions = yield* Session.Service
    return yield* sessions.create({ location: { directory: location.directory } })
  })

  const addAgents = Effect.gen(function* () {
    const agents = yield* Agent.Service
    yield* agents.transform((editor) => {
      editor.update(Agent.ID.make("reviewer"), (info) => {
        info.system = "You review code."
      })
      // The test layer has no built-in agents, so add a build agent without a system prompt.
      editor.update(Agent.ID.make("build"), () => {})
    })
  })

  it.live("tags requests by kind, and marks a fork's primary requests with its source", () =>
    Effect.gen(function* () {
      yield* addPlugin(FakeIO.make({ claude: FakeClaude.make([]) }))
      const sessions = yield* Session.Service
      const hooks = yield* PluginHooks.Service
      const source = yield* newSession
      yield* sessions.prompt({ sessionID: source.id, text: "Fork context", resume: false })
      yield* SessionInbox.promote((yield* Database.Service).db, yield* Bus.Service, source.id, "steer")
      const fork = yield* sessions.fork({ sessionID: source.id })

      const request = (sessionID: Session.ID, kind: "primary" | "title") =>
        hooks.trigger("session", "model.request", {
          sessionID,
          agent: Agent.ID.make("build"),
          model: haiku,
          kind,
          headers: {},
        })
      expect((yield* request(source.id, "primary")).headers).toEqual({ [RequestKind.HEADER]: "primary" })
      expect((yield* request(fork.id, "primary")).headers).toEqual({
        [RequestKind.HEADER]: "primary",
        [RequestKind.FORK_HEADER]: source.id,
      })
      expect((yield* request(fork.id, "title")).headers).toEqual({ [RequestKind.HEADER]: "title" })
    }),
  )

  it.live("leaves the output budget to Claude and keeps tool error flags", () =>
    Effect.gen(function* () {
      yield* addPlugin(FakeIO.make({ claude: FakeClaude.make([]) }))
      yield* addAgents
      const hooks = yield* PluginHooks.Service
      const session = yield* newSession
      const event = hookEvent(session.id)
      event.messages = [
        Message.tool({ id: "call-1", name: "bash", result: { error: { type: "aborted" } }, resultType: "error" }),
        Message.tool({ id: "call-2", name: "bash", result: "exit 1", resultType: "error" }),
        Message.tool({ id: "call-3", name: "bash", result: "ok" }),
      ]
      const context = yield* hooks.trigger("session", "context", event)
      expect(context.options.maxTokens).toBeUndefined()
      const flags: unknown[] = []
      for (const message of context.messages) {
        const part = message.content[0]
        flags.push(part && "providerMetadata" in part ? part.providerMetadata?.[ClaudeProvider.ID] : undefined)
      }
      expect(flags).toEqual([
        { toolError: true, toolAborted: true },
        { toolError: true, toolAborted: false },
        undefined,
      ])

      const compaction = yield* hooks.trigger("session", "compaction", hookEvent(session.id))
      expect(compaction.options.maxTokens).toBeUndefined()
    }),
  )

  it.live("keeps the configured output budget for chat and compaction even when it matches the fallback", () =>
    Effect.gen(function* () {
      const config = yield* Config.Test
      const document = Config.parseInline(
        '{"providers":{"claude-agent":{"models":{"haiku":{"limit":{"output":32000}}}}}}',
      )
      yield* config.setEntries([Option.getOrThrow(document)])
      yield* addPlugin(FakeIO.make({ claude: FakeClaude.make([]) }))
      yield* addAgents
      const hooks = yield* PluginHooks.Service
      const session = yield* newSession
      for (const kind of ["context", "compaction"] as const) {
        const event = yield* hooks.trigger("session", kind, hookEvent(session.id))
        expect(event.options.maxTokens).toBe(32_000)
      }
    }),
  )

  it.live("passes the agent's role to Claude on every kind of request", () =>
    Effect.gen(function* () {
      yield* addPlugin(FakeIO.make({ claude: FakeClaude.make([]) }))
      yield* addAgents
      const hooks = yield* PluginHooks.Service
      const session = yield* newSession
      for (const kind of ["context", "generate", "compaction"] as const) {
        const reviewer = yield* hooks.trigger("session", kind, hookEvent(session.id, "reviewer"))
        expect(reviewer.options[ClaudeSystemPrompt.AGENT_OPTION]).toBe("You review code.")
        const build = yield* hooks.trigger("session", kind, hookEvent(session.id, "build"))
        expect(build.options[ClaudeSystemPrompt.AGENT_OPTION]).toBe("")
      }
    }),
  )

  it.live("passes opencode's instructions to Claude, except the date and environment Claude Code writes itself", () =>
    Effect.gen(function* () {
      yield* addPlugin(FakeIO.make({ claude: FakeClaude.make([]) }))
      yield* addAgents
      const hooks = yield* PluginHooks.Service
      const event = hookEvent((yield* newSession).id)
      event.system = [
        SystemPart.make("OPENCODE-PROMPT"),
        {
          ...SystemPart.make("JOINED-INSTRUCTIONS"),
          metadata: {
            experimental: {
              instructions: [
                { key: "core/skill-guidance", text: "SKILLS" },
                { key: "core/date", text: "DATE" },
                { key: "core/environment", text: "ENVIRONMENT" },
                { key: "core/temp-dir", text: "TEMPORARY" },
                { key: "api/deploy-target", text: "ENTRY" },
              ],
            },
          },
        },
        SystemPart.make("PLUGIN-PART"),
      ]
      const context = yield* hooks.trigger("session", "context", event)
      expect(context.options[ClaudeSystemPrompt.INSTRUCTIONS_OPTION]).toBe("SKILLS\n\nTEMPORARY\n\nENTRY\n\nPLUGIN-PART")
    }),
  )

  it.live("never retries a turn, since Claude Code already retries API failures", () =>
    Effect.gen(function* () {
      yield* addPlugin(FakeIO.make({ claude: FakeClaude.make([]) }))
      const hooks = yield* PluginHooks.Service
      const session = yield* newSession
      const event = yield* hooks.trigger("session", "retry", {
        sessionID: session.id,
        agent: Agent.ID.make("build"),
        model: haiku,
        error: { type: "provider", message: "Anthropic is overloaded (529)" },
        attempt: 1,
        decision: { retry: true, delay: 1000 },
      })
      expect(event.decision).toEqual({ retry: false })
    }),
  )
})

describe("ClaudeAgentPlugin provider config", () => {
  it.live("passes the configured connection to Claude Code, for the login check and for chats", () =>
    Effect.gen(function* () {
      // The login check is answered by `probes`, so the script is only the chat
      const claude = FakeClaude.make(
        [FakeClaude.expectStartup(), FakeClaude.expectTurn(), FakeClaude.expectInterrupt()],
        { probes: true },
      )
      const registry = yield* addPlugin(
        FakeIO.make({ claude, env: { ANTHROPIC_BASE_URL: "https://from-shell.example" } }),
      )
      const providers = yield* Provider.Service
      yield* providers.transform((editor) => {
        editor.update(ClaudeProvider.ID, (provider) => {
          provider.settings = {
            baseURL: "https://gateway.example",
            authToken: "config-token",
            headerTimeout: 60000,
            chunkTimeout: 600000,
          }
          provider.headers = { "X-Team": "core" }
          provider.body = { metadata: { user_id: "dan" } }
        })
        editor.models.update(ClaudeProvider.ID, haiku.id, (model) => {
          model.settings = { baseURL: "https://haiku-gateway.example", configDir: "~/.claude-work" }
          model.headers = { "X-Model": "haiku" }
        })
      })
      yield* connect
      yield* eventually(claudeModels, (models) => models.some((model) => model.id === "sonnet"))

      const check = claude.runs[0]!.env
      expect(check.ANTHROPIC_BASE_URL).toBe("https://gateway.example")
      expect(check.ANTHROPIC_AUTH_TOKEN).toBe("config-token")
      expect(check.API_TIMEOUT_MS).toBe("60000")
      expect(check.CLAUDE_STREAM_IDLE_TIMEOUT_MS).toBe("600000")
      expect(check.ANTHROPIC_CUSTOM_HEADERS).toBe("X-Team: core")
      expect(check.CLAUDE_CODE_EXTRA_BODY).toBe(JSON.stringify({ metadata: { user_id: "dan" } }))

      const models = yield* Model.Service
      const aisdk = yield* AISDK.Service
      const model = yield* models.get(ClaudeProvider.ID, haiku.id)
      if (!model) throw new Error("Expected the haiku model")
      const language = yield* aisdk.language(model)
      const result = yield* Effect.promise(() =>
        language.doStream({
          prompt: TestSessions.prompt("Remember the marker COPPER-OTTER. Reply only with that marker."),
          headers: { [RequestKind.SESSION_HEADER]: "session-a", [RequestKind.HEADER]: "primary" },
        }),
      )
      expect(TestSessions.text(yield* Effect.promise(() => TestSessions.collect(result.stream)))).toBe("COPPER-OTTER")

      // Model settings override the provider's, and only configured headers are sent, not opencode's own
      const chat = claude.runs.find((run) => run.args.includes("--include-partial-messages"))!.env
      expect(chat.ANTHROPIC_BASE_URL).toBe("https://haiku-gateway.example")
      expect(chat.CLAUDE_CONFIG_DIR).toBe(path.join(os.homedir(), ".claude-work"))
      expect(chat.ANTHROPIC_AUTH_TOKEN).toBe("config-token")
      expect(chat.ANTHROPIC_CUSTOM_HEADERS).toBe("X-Team: core\nX-Model: haiku")
      expect(chat.CLAUDE_CODE_EXTRA_BODY).toBe(JSON.stringify({ metadata: { user_id: "dan" } }))
      expect(chat.CLAUDE_CODE_DISABLE_ARTIFACT).toBe("1")
      yield* registry.close()
      claude.check()
    }),
  )

  it.live("runs the default folder without naming it, so Claude Code keeps its usual state file", () =>
    Effect.gen(function* () {
      const claude = FakeClaude.make(
        [FakeClaude.expectStartup(), FakeClaude.expectTurn(), FakeClaude.expectInterrupt()],
        { probes: true },
      )
      const registry = yield* addPlugin(FakeIO.make({ claude }))
      const providers = yield* Provider.Service
      yield* providers.transform((editor) => {
        editor.update(ClaudeProvider.ID, (provider) => {
          provider.settings = { configDir: "~/.claude" }
        })
      })
      yield* connect
      yield* eventually(claudeModels, (models) => models.some((model) => model.id === "sonnet"))
      const models = yield* Model.Service
      const aisdk = yield* AISDK.Service
      const model = yield* models.get(ClaudeProvider.ID, haiku.id)
      if (!model) throw new Error("Expected the haiku model")
      const language = yield* aisdk.language(model)
      const result = yield* Effect.promise(() =>
        language.doStream({
          prompt: TestSessions.prompt("Remember the marker COPPER-OTTER. Reply only with that marker."),
          headers: { [RequestKind.SESSION_HEADER]: "session-a", [RequestKind.HEADER]: "primary" },
        }),
      )
      expect(TestSessions.text(yield* Effect.promise(() => TestSessions.collect(result.stream)))).toBe("COPPER-OTTER")
      expect(claude.runs.map((run) => run.env.CLAUDE_CONFIG_DIR)).toEqual([undefined, undefined])
      yield* registry.close()
      claude.check()
    }),
  )

  it.live("leaves the user's environment alone when nothing is configured", () =>
    Effect.gen(function* () {
      const onConnect = FakeClaude.expectStartup()
      const claude = FakeClaude.make([onConnect])
      yield* addPlugin(FakeIO.make({ claude, env: { ANTHROPIC_BASE_URL: "https://from-shell.example" } }))
      yield* connect
      yield* Effect.promise(() => claude.reached(onConnect))
      const env = claude.runs[0]!.env
      expect(env.ANTHROPIC_BASE_URL).toBe("https://from-shell.example")
      expect(env.ANTHROPIC_CUSTOM_HEADERS).toBeUndefined()
      expect(env.CLAUDE_CODE_EXTRA_BODY).toBeUndefined()
      claude.check()
    }),
  )
})
