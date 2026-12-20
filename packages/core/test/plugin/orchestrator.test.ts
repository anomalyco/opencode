import { describe, expect } from "bun:test"
import { CacheHint, Message, SystemPart } from "@opencode/ai/effect"
import type { SessionHooks } from "@opencode/plugin/effect/session"
import { Agent } from "@opencode/core/agent"
import { App } from "@opencode/core/app"
import { Bus } from "@opencode/core/bus"
import { Config } from "@opencode/core/config"
import { ConfigAgentPlugin } from "@opencode/core/config/plugin/agent"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Flag } from "@opencode/core/flag"
import { Location } from "@opencode/core/location"
import { Permission } from "@opencode/core/permission"
import { Plugin } from "@opencode/core/plugin"
import { PluginHost } from "@opencode/core/plugin/host"
import { PluginInternal } from "@opencode/core/plugin/internal"
import { OrchestratorPlugin } from "@opencode/core/plugin/orchestrator"
import { Provider } from "@opencode/core/provider"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { Document, Event, Info } from "@opencode/schema/config"
import { Money } from "@opencode/schema/money"
import { Model } from "@opencode/schema/model"
import { FSUtil } from "@opencode/util/fs-util"
import { Global } from "@opencode/util/global"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Effect, Layer, Schema } from "effect"
import { location } from "../fixture/location"
import { eventually } from "../lib/eventually"
import { testEffect } from "../lib/effect"
import { makePluginTestLayer } from "./fixture"
import { agentHost, host } from "./host"

const testLocation = location({ directory: AbsolutePath.make("/project") })
const locationLayer = Layer.succeed(Location.Service, Location.Service.of(testLocation))
const globalLayer = Layer.succeed(
  Global.Service,
  Global.Service.of(Global.make({ data: "/data", config: "/config", tmp: "/tmp/opencode" })),
)

let testChannel = "dev"
const appLayer = Layer.succeed(
  App.Service,
  App.Service.of({
    name: "test",
    version: "test",
    get channel() {
      return testChannel
    },
  }),
)
const configLayer = Config.testLayer()
const it = testEffect(
  AppNodeBuilder.build(LayerNode.group([Agent.node, Bus.node, FSUtil.node, Global.node, Flag.node]), [
    App.node.replace(appLayer),
    Config.node.replace(configLayer),
    Global.node.replace(globalLayer),
    Location.node.replace(locationLayer),
  ]).pipe(
    Layer.provideMerge(configLayer),
    Layer.provide(Layer.succeed(Flag.Overrides, "")),
  ),
)
const realIt = testEffect(
  makePluginTestLayer(undefined, undefined, [App.node.replace(App.configured({ channel: "dev" }))]),
)

const decode = Schema.decodeUnknownSync(Info)
const orchestrator = Agent.ID.make("orchestrator")
const paid = [
  {
    input: Money.USDPerMillionTokens.make(1),
    output: Money.USDPerMillionTokens.make(2),
    cache: { read: Money.USDPerMillionTokens.zero, write: Money.USDPerMillionTokens.zero },
  },
]

const modelInfo = (
  providerID: string,
  id: string,
  input?: {
    enabled?: boolean
    free?: boolean
    package?: string
    family?: string
    canonical?: string
    settings?: Model.Info["settings"]
  },
) =>
  ({
    ...Model.Info.default(Provider.ID.make(providerID), Model.ID.make(id)),
    ...(input?.free === true ? {} : { cost: paid }),
    enabled: input?.enabled ?? true,
    ...(input?.package === undefined ? {} : { package: input.package }),
    ...(input?.family === undefined ? {} : { family: Model.Family.make(input.family) }),
    ...(input?.canonical === undefined ? {} : { canonical: Provider.ID.make(input.canonical) }),
    ...(input?.settings === undefined ? {} : { settings: input.settings }),
  }) satisfies Model.Info

const goKimi = () => modelInfo("opencode-go", "kimi-k3.1-pro")
const goWorker = () => modelInfo("opencode-go", "deepseek-v4.1-flash")
const zenWorker = () => modelInfo("opencode", "deepseek-v4.1-flash")
const zenFree = () => modelInfo("opencode", "deepseek-v4.1-flash-free", { free: true })

const configDocument = (info: unknown) => new Document({ type: "document", info: decode(info) })

const anthropicClaude = (settings?: Model.Info["settings"]) =>
  modelInfo("anthropic", "claude-sonnet-5", {
    package: "@opencode/ai/providers/anthropic",
    family: "claude",
    ...(settings === undefined ? {} : { settings }),
  })

const cacheContext = (agent: Agent.ID, model: Model.Ref): SessionHooks["context"] => ({
  sessionID: Session.ID.make("ses_orchestrator_cache"),
  agent,
  model,
  system: [
    SystemPart.make("system one"),
    SystemPart.make("system two"),
    SystemPart.make("system three"),
    SystemPart.make("system four"),
  ],
  messages: [
    Message.user("one"),
    Message.assistant("two"),
    Message.tool({
      id: "call_1",
      name: "read",
      result: { type: "content", value: [{ type: "text", text: "three" }] },
    }),
  ],
  tools: {},
  options: {},
})

const cacheHints = (event: SessionHooks["context"]) =>
  event.system.flatMap((part) => (part.cache === undefined ? [] : [part.cache])).length +
  event.messages.reduce(
    (count, message) =>
      count + message.content.filter((part) => "cache" in part && part.cache !== undefined).length,
    0,
  )

const run = Effect.fnUntraced(function* (input: {
  models: () => readonly Model.Info[]
  config?: readonly Document[]
  channel?: string
  withConfigAgent?: boolean
}) {
  testChannel = input.channel ?? "dev"
  const agents = yield* Agent.Service
  const bus = yield* Bus.Service
  const configTest = yield* Config.Test
  yield* configTest.setEntries([...(input.config ?? [])])
  const sessionHooks = new Map<string, (event: SessionHooks["context"]) => Effect.Effect<void>>()
  // SAFETY: the plugin host only filters the stream by event type.
  const subscribe = () => bus.subscribe() as never
  yield* OrchestratorPlugin.Plugin.effect(
    host({
      agent: agentHost(agents),
      event: { subscribe },
      model: {
        list: () =>
          Effect.succeed({
            location: { directory: AbsolutePath.make("/project") },
            data: input.models(),
          }),
        default: () => Effect.die("unused model.default"),
        transform: () => Effect.die("unused model.transform"),
        reload: () => Effect.die("unused model.reload"),
      },
      session: {
        hook: (name, callback) => {
          sessionHooks.set(name, callback as unknown as (event: SessionHooks["context"]) => Effect.Effect<void>)
          return Effect.succeed({ dispose: Effect.void })
        },
      },
    }),
  )
  if (input.withConfigAgent === true)
    yield* ConfigAgentPlugin.Plugin.effect(host({ agent: agentHost(agents), event: { subscribe } }))
  return { agents, bus, sessionHooks }
})

describe("OrchestratorPlugin", () => {
  it.effect("enables Orchestrator for covered Go users with Kimi and DeepSeek defaults", () =>
    Effect.gen(function* () {
      const { agents } = yield* run({ models: () => [goKimi(), goWorker(), zenWorker(), zenFree()] })
      const agent = yield* agents.get(orchestrator)
      if (agent === undefined) return yield* Effect.die("expected Orchestrator agent")
      expect(String(agent.name)).toBe("Orchestrator")
      expect(agent.description).toBe("Coordinates the work and hands most of it to subagents.")
      expect(agent.mode).toBe("primary")
      expect(agent.model).toEqual(Model.Ref.parse("opencode-go/kimi-k3.1-pro"))
      expect(agent.experimental?.subagent_model).toEqual(Model.Ref.parse("opencode-go/deepseek-v4.1-flash"))
      expect(Permission.evaluate("question", "*", agent.permissions).effect).toBe("allow")
      const instructions = agent.instructions
      if (typeof instructions !== "string") return yield* Effect.die("expected string instructions")
      expect(instructions).toContain("You are Orchestrator")
      expect(instructions).toContain(
        "Unless the user names a model, leave `model` unset: OpenCode runs subagents on this agent's worker model.",
      )
      expect(instructions).toContain(
        "Subagents always run in the background. After launching one, tell the user what you started and end your turn. Do not wait, sleep, or poll; you are notified when the subagent finishes.",
      )
      expect(instructions).toContain(
        "If a subagent fails because of its model or provider (limits, balance, region), stop, tell the user the reason in one line, and say they can change the worker model in Orchestrator settings. Do not retry with other agents.",
      )
      expect(instructions).not.toContain("Run every subagent on `opencode/deepseek-v4.1-flash#max`")
      expect(instructions).not.toContain("background: true")
    }),
  )

  it.effect("stays absent without Go coverage", () =>
    Effect.gen(function* () {
      const { agents } = yield* run({ models: () => [zenWorker(), zenFree()] })
      expect(yield* agents.get(orchestrator)).toBeUndefined()
    }),
  )

  it.effect("stays off by default on stable builds even with Go coverage", () =>
    Effect.gen(function* () {
      const { agents } = yield* run({
        channel: "latest",
        models: () => [goKimi(), goWorker(), zenWorker()],
      })
      expect(yield* agents.get(orchestrator)).toBeUndefined()
    }),
  )

  it.effect("enables by default on dev builds with Go coverage", () =>
    Effect.gen(function* () {
      const { agents } = yield* run({
        channel: "dev",
        models: () => [goKimi(), goWorker(), zenWorker()],
      })
      const agent = yield* agents.get(orchestrator)
      expect(agent?.model).toEqual(Model.Ref.parse("opencode-go/kimi-k3.1-pro"))
      expect(agent?.experimental?.subagent_model).toEqual(Model.Ref.parse("opencode-go/deepseek-v4.1-flash"))
    }),
  )

  it.effect("enables on stable builds when experimental.orchestrator is explicitly true", () =>
    Effect.gen(function* () {
      const { agents } = yield* run({
        channel: "latest",
        config: [configDocument({ experimental: { orchestrator: true } })],
        models: () => [goKimi(), goWorker()],
      })
      const agent = yield* agents.get(orchestrator)
      expect(agent?.model).toEqual(Model.Ref.parse("opencode-go/kimi-k3.1-pro"))
      expect(agent?.experimental?.subagent_model).toEqual(Model.Ref.parse("opencode-go/deepseek-v4.1-flash"))
    }),
  )

  it.effect("stays off on dev builds when experimental.orchestrator is explicitly false", () =>
    Effect.gen(function* () {
      const { agents } = yield* run({
        channel: "dev",
        config: [configDocument({ experimental: { orchestrator: false } })],
        models: () => [goKimi(), goWorker()],
      })
      expect(yield* agents.get(orchestrator)).toBeUndefined()
    }),
  )

  it.effect("registers when explicitly enabled without Go and picks an enabled paid Zen worker", () =>
    Effect.gen(function* () {
      const config = [configDocument({ experimental: { orchestrator: true } })]
      const { agents } = yield* run({ models: () => [zenWorker(), zenFree()], config })
      const agent = yield* agents.get(orchestrator)
      if (agent === undefined) return yield* Effect.die("expected Orchestrator agent")
      expect(agent.model).toBeUndefined()
      expect(agent.experimental?.subagent_model).toEqual(Model.Ref.parse("opencode/deepseek-v4.1-flash"))
    }),
  )

  it.effect("leaves the worker unset when the only fallback is disabled or free", () =>
    Effect.gen(function* () {
      const config = [configDocument({ experimental: { orchestrator: true } })]
      const { agents } = yield* run({
        models: () => [modelInfo("opencode", "deepseek-v4.1-flash", { enabled: false }), zenFree()],
        config,
      })
      const agent = yield* agents.get(orchestrator)
      if (agent === undefined) return yield* Effect.die("expected Orchestrator agent")
      expect(agent.model).toBeUndefined()
      expect(agent.experimental?.subagent_model).toBeUndefined()
    }),
  )

  it.effect("never auto-picks a free model for the worker default", () =>
    Effect.gen(function* () {
      const { agents } = yield* run({ models: () => [goKimi(), zenFree()] })
      const agent = yield* agents.get(orchestrator)
      if (agent === undefined) return yield* Effect.die("expected Orchestrator agent")
      expect(agent.model).toEqual(Model.Ref.parse("opencode-go/kimi-k3.1-pro"))
      expect(agent.experimental?.subagent_model).toBeUndefined()
    }),
  )

  it.effect("never registers when experimental.orchestrator is false, even with Go coverage", () =>
    Effect.gen(function* () {
      const { agents } = yield* run({
        models: () => [goKimi(), goWorker()],
        config: [configDocument({ experimental: { orchestrator: false } })],
      })
      expect(yield* agents.get(orchestrator)).toBeUndefined()
    }),
  )

  it.effect("re-evaluates experimental.orchestrator on config.updated", () =>
    Effect.gen(function* () {
      const enabledConfig = configDocument({ experimental: { orchestrator: true } })
      const disabledConfig = configDocument({ experimental: { orchestrator: false } })
      const configTest = yield* Config.Test
      const { agents, bus } = yield* run({ models: () => [zenWorker()], config: [enabledConfig] })
      expect(yield* agents.get(orchestrator)).toBeDefined()

      yield* configTest.setEntries([disabledConfig])
      yield* bus.publish(Event.Updated, {})
      yield* eventually(agents.get(orchestrator).pipe(Effect.map((value) => value === undefined)), (value) => value)
      expect(yield* agents.get(orchestrator)).toBeUndefined()

      yield* configTest.setEntries([enabledConfig])
      yield* bus.publish(Event.Updated, {})
      yield* eventually(agents.get(orchestrator), (value) => value !== undefined)
      expect(yield* agents.get(orchestrator)).toBeDefined()
    }),
  )

  it.effect("appears and disappears as Go coverage changes on model.updated", () =>
    Effect.gen(function* () {
      let available: readonly Model.Info[] = [zenWorker()]
      const { agents, bus } = yield* run({ models: () => available })
      expect(yield* agents.get(orchestrator)).toBeUndefined()

      available = [goKimi(), goWorker(), zenWorker()]
      yield* bus.publish(Model.Event.Updated, {})
      const agent = yield* eventually(agents.get(orchestrator), (value) => value !== undefined)
      expect(agent?.model).toEqual(Model.Ref.parse("opencode-go/kimi-k3.1-pro"))
      expect(agent?.experimental?.subagent_model).toEqual(Model.Ref.parse("opencode-go/deepseek-v4.1-flash"))

      available = [zenWorker()]
      yield* bus.publish(Model.Event.Updated, {})
      yield* eventually(agents.get(orchestrator).pipe(Effect.map((value) => value === undefined)), (value) => value)
      expect(yield* agents.get(orchestrator)).toBeUndefined()
    }),
  )

  it.effect("lets user config override the main and worker model defaults", () =>
    Effect.gen(function* () {
      const config = [
        configDocument({
          agents: {
            orchestrator: {
              model: "anthropic/claude-sonnet-5",
              experimental: { subagent_model: "opencode-go/glm-5.4" },
            },
          },
        }),
      ]
      const { agents } = yield* run({
        models: () => [goKimi(), goWorker(), modelInfo("anthropic", "claude-sonnet-5")],
        config,
        withConfigAgent: true,
      })
      const agent = yield* agents.get(orchestrator)
      if (agent === undefined) return yield* Effect.die("expected Orchestrator agent")
      expect(agent.model).toEqual(Model.Ref.parse("anthropic/claude-sonnet-5"))
      expect(agent.experimental?.subagent_model).toEqual(Model.Ref.parse("opencode-go/glm-5.4"))
      if (typeof agent.instructions !== "string") return yield* Effect.die("expected built-in instructions")
      expect(agent.instructions).toContain("You are Orchestrator: you coordinate work")
    }),
  )

  it.effect("does not create a disabled agent from experimental-only config", () =>
    Effect.gen(function* () {
      const config = [
        configDocument({
          experimental: { orchestrator: false },
          agents: { orchestrator: { experimental: { subagent_model: "opencode-go/glm-5.4" } } },
        }),
      ]
      const { agents } = yield* run({ models: () => [goKimi(), goWorker()], config, withConfigAgent: true })
      expect(yield* agents.get(orchestrator)).toBeUndefined()
    }),
  )

  it.effect("does not create an auto-disabled agent from experimental-only config without Go", () =>
    Effect.gen(function* () {
      const config = [
        configDocument({
          agents: { orchestrator: { experimental: { subagent_model: "opencode-go/glm-5.4" } } },
        }),
      ]
      const { agents } = yield* run({ models: () => [zenWorker()], config, withConfigAgent: true })
      expect(yield* agents.get(orchestrator)).toBeUndefined()
    }),
  )

  it.effect("removes the built-in Go worker default when config sets subagent_model to inherit", () =>
    Effect.gen(function* () {
      const config = [
        configDocument({
          agents: { orchestrator: { experimental: { subagent_model: "inherit" } } },
        }),
      ]
      const { agents } = yield* run({ models: () => [goKimi(), goWorker(), zenWorker()], config, withConfigAgent: true })
      const agent = yield* agents.get(orchestrator)
      if (agent === undefined) return yield* Effect.die("expected Orchestrator agent")
      expect(agent.model).toEqual(Model.Ref.parse("opencode-go/kimi-k3.1-pro"))
      expect(agent.experimental).toBeUndefined()
    }),
  )

  it.effect("lets experimental-only config adjust an existing built-in Orchestrator", () =>
    Effect.gen(function* () {
      const config = [
        configDocument({
          agents: { orchestrator: { experimental: { subagent_model: "opencode-go/glm-5.4" } } },
        }),
      ]
      const { agents } = yield* run({ models: () => [goKimi(), goWorker()], config, withConfigAgent: true })
      const agent = yield* agents.get(orchestrator)
      if (agent === undefined) return yield* Effect.die("expected Orchestrator agent")
      expect(agent.model).toEqual(Model.Ref.parse("opencode-go/kimi-k3.1-pro"))
      expect(agent.experimental?.subagent_model).toEqual(Model.Ref.parse("opencode-go/glm-5.4"))
    }),
  )

  it.effect("applies experimental-only config defined before real fields in another document", () =>
    Effect.gen(function* () {
      const config = [
        configDocument({
          experimental: { orchestrator: false },
          agents: { orchestrator: { experimental: { subagent_model: "opencode-go/glm-5.4" } } },
        }),
        configDocument({
          agents: {
            orchestrator: {
              system: "Custom orchestrator prompt",
              model: "anthropic/claude-sonnet-5",
            },
          },
        }),
      ]
      const { agents } = yield* run({
        models: () => [goKimi(), goWorker(), modelInfo("anthropic", "claude-sonnet-5")],
        config,
        withConfigAgent: true,
      })
      const agent = yield* agents.get(orchestrator)
      if (agent === undefined) return yield* Effect.die("expected configured Orchestrator agent")
      expect(agent.system).toBe("Custom orchestrator prompt")
      expect(agent.model).toEqual(Model.Ref.parse("anthropic/claude-sonnet-5"))
      expect(agent.experimental?.subagent_model).toEqual(Model.Ref.parse("opencode-go/glm-5.4"))
    }),
  )

  it.effect("keeps real config fields for a disabled Orchestrator agent", () =>
    Effect.gen(function* () {
      const config = [
        configDocument({
          experimental: { orchestrator: false },
          agents: {
            orchestrator: {
              system: "Custom orchestrator prompt",
              model: "anthropic/claude-sonnet-5",
            },
          },
        }),
      ]
      const { agents } = yield* run({
        models: () => [goKimi(), goWorker(), modelInfo("anthropic", "claude-sonnet-5")],
        config,
        withConfigAgent: true,
      })
      const agent = yield* agents.get(orchestrator)
      if (agent === undefined) return yield* Effect.die("expected configured Orchestrator agent")
      expect(agent.system).toBe("Custom orchestrator prompt")
      expect(agent.model).toEqual(Model.Ref.parse("anthropic/claude-sonnet-5"))
      expect(agent.experimental?.subagent_model).toBeUndefined()
    }),
  )

  it.effect("lets an external plugin override the built-in instructions", () =>
    Effect.gen(function* () {
      const { agents } = yield* run({ models: () => [goKimi(), goWorker()] })
      yield* agents.transform((editor) => {
        editor.update(orchestrator, (agent) => {
          agent.instructions = "External orchestrator instructions"
        })
      })
      const agent = yield* agents.get(orchestrator)
      expect(agent?.instructions).toBe("External orchestrator instructions")
    }),
  )

  it.effect("marks four breakpoints with a one-hour cache hint for Anthropic Claude models, or none at all", () =>
    Effect.gen(function* () {
      const { sessionHooks } = yield* run({
        models: () => [
          goKimi(),
          goWorker(),
          modelInfo("anthropic", "claude-sonnet-5", {
            package: "@opencode/ai/providers/anthropic",
            family: "claude",
          }),
        ],
      })
      const hook = sessionHooks.get("context")
      if (hook === undefined) return yield* Effect.die("expected context hook registered")

      const event = (messages: SessionHooks["context"]["messages"]): SessionHooks["context"] => ({
        sessionID: Session.ID.make("ses_orchestrator_cache"),
        agent: orchestrator,
        model: Model.Ref.parse("anthropic/claude-sonnet-5"),
        system: [
          SystemPart.make("system one"),
          SystemPart.make(" "),
          SystemPart.make("system two"),
          SystemPart.make("system three"),
        ],
        messages,
        tools: {},
        options: {},
      })

      const full = event([
        Message.user("one"),
        Message.assistant("two"),
        Message.tool({
          id: "call_1",
          name: "read",
          result: { type: "content", value: [{ type: "text", text: "three" }] },
        }),
      ])
      yield* hook(full)
      const systemHints = full.system.flatMap((part) => (part.cache === undefined ? [] : [part.cache]))
      const messageHints = full.messages.flatMap((message) =>
        message.content.flatMap((part) => ("cache" in part && part.cache !== undefined ? [part.cache] : [])),
      )
      expect(systemHints).toHaveLength(1)
      expect(messageHints).toHaveLength(3)
      for (const hint of [...systemHints, ...messageHints]) expect(hint).toMatchObject({ type: "ephemeral", ttl: "1h" })

      const short = {
        ...event([Message.user("one"), Message.assistant("two")]),
        system: [SystemPart.make("only system part")],
      }
      yield* hook(short)
      expect(short.system.some((part) => part.cache !== undefined)).toBe(false)
      expect(
        short.messages.some((message) => message.content.some((part) => "cache" in part && part.cache !== undefined)),
      ).toBe(false)
    }),
  )

  it.effect("leaves a custom orchestrator agent untouched when the built-in is disabled", () =>
    Effect.gen(function* () {
      const config = [
        configDocument({
          experimental: { orchestrator: false },
          agents: { orchestrator: { model: "anthropic/claude-sonnet-5" } },
        }),
      ]
      const { agents, sessionHooks } = yield* run({
        models: () => [anthropicClaude()],
        config,
        withConfigAgent: true,
      })
      expect(yield* agents.get(orchestrator)).toBeDefined()
      const hook = sessionHooks.get("context")
      if (hook === undefined) return yield* Effect.die("expected context hook registered")
      const event = cacheContext(orchestrator, Model.Ref.parse("anthropic/claude-sonnet-5"))
      const system = event.system
      const messages = event.messages
      yield* hook(event)
      expect(event.system).toBe(system)
      expect(event.messages).toBe(messages)
      expect(cacheHints(event)).toBe(0)
    }),
  )

  it.effect("leaves non-Anthropic models and other agents untouched", () =>
    Effect.gen(function* () {
      const { sessionHooks } = yield* run({
        models: () => [
          goKimi(),
          goWorker(),
          modelInfo("openrouter", "anthropic/claude-sonnet-5", { family: "claude" }),
        ],
      })
      const hook = sessionHooks.get("context")
      if (hook === undefined) return yield* Effect.die("expected context hook registered")
      for (const [agent, model] of [
        [orchestrator, Model.Ref.parse("openrouter/anthropic/claude-sonnet-5")],
        [Agent.defaultID, Model.Ref.parse("anthropic/claude-sonnet-5")],
      ] as const) {
        const event = cacheContext(agent, model)
        const system = event.system
        const messages = event.messages
        yield* hook(event)
        expect(event.system).toBe(system)
        expect(event.messages).toBe(messages)
        expect(cacheHints(event)).toBe(0)
      }
    }),
  )

  it.effect("leaves the request untouched when the model configures a prompt-cache TTL", () =>
    Effect.gen(function* () {
      const { sessionHooks } = yield* run({ models: () => [goKimi(), anthropicClaude({ cache: { ttl: "5m" } })] })
      const hook = sessionHooks.get("context")
      if (hook === undefined) return yield* Effect.die("expected context hook registered")
      const event = cacheContext(orchestrator, Model.Ref.parse("anthropic/claude-sonnet-5"))
      const system = event.system
      const messages = event.messages
      yield* hook(event)
      expect(event.system).toBe(system)
      expect(event.messages).toBe(messages)
      expect(cacheHints(event)).toBe(0)
    }),
  )

  it.effect("is not guarded from plugin removal", () =>
    Effect.sync(() => expect(PluginInternal.guarded.has(OrchestratorPlugin.Plugin.id)).toBe(false)),
  )

  realIt.effect("reads Go coverage from real Provider and Model services through the plugin host", () =>
    Effect.gen(function* () {
      const catalog = yield* Provider.Service
      const plugins = yield* Plugin.Service
      const agents = yield* Agent.Service
      const go = Provider.ID.make("opencode-go")
      yield* catalog.transform((editor) => {
        editor.add({
          info: { ...Provider.Info.empty(go), activation: "enabled", package: "@opencode/ai/providers/openai-compatible" },
          models: [
            { ...Model.Info.default(go, Model.ID.make("kimi-k3.1-pro")), cost: paid },
            { ...Model.Info.default(go, Model.ID.make("deepseek-v4.1-flash")), cost: paid },
          ],
        })
      })
      const pluginHost = yield* PluginHost.make(plugins, "test")
      yield* OrchestratorPlugin.Plugin.effect(pluginHost)
      const agent = yield* agents.get(orchestrator)
      expect(agent?.model).toEqual(Model.Ref.parse("opencode-go/kimi-k3.1-pro"))
      expect(agent?.experimental?.subagent_model).toEqual(Model.Ref.parse("opencode-go/deepseek-v4.1-flash"))
    }),
  )

  it.effect("leaves a request with an existing cache hint untouched", () =>
    Effect.gen(function* () {
      const { sessionHooks } = yield* run({ models: () => [goKimi(), anthropicClaude()] })
      const hook = sessionHooks.get("context")
      if (hook === undefined) return yield* Effect.die("expected context hook registered")
      const event = cacheContext(orchestrator, Model.Ref.parse("anthropic/claude-sonnet-5"))
      const existing = new CacheHint({ type: "ephemeral", ttl: "5m" })
      event.system[0] = { ...event.system[0]!, cache: existing }
      yield* hook(event)
      expect(cacheHints(event)).toBe(1)
    }),
  )
})
