import { AIError, LanguageModel, LLMEvent, InvalidRequestError } from "@opencode/ai/effect"
import type { LLMClientService } from "@opencode/ai/effect"
import { OpenAIChat } from "@opencode/ai/protocols"
import { TestLLM } from "@opencode/ai/testing"
import { Money } from "@opencode/schema/money"
import { Hive } from "@opencode/schema/hive"
import { Agent } from "@opencode/core/agent"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { LayerNodePlatform } from "@opencode/core/effect/app-node-platform"
import { Bus } from "@opencode/core/bus"
import { Config } from "@opencode/core/config"
import { ConfigAgentPlugin } from "@opencode/core/config/plugin/agent"
import { Database } from "@opencode/core/database/database"
import { Flag } from "@opencode/core/flag"
import { HiveHarness } from "@opencode/core/hive/harness"
import { HivePaths } from "@opencode/core/hive/paths"
import { HivePlugin } from "@opencode/core/hive/plugin"
import { HiveQueue } from "@opencode/core/hive/queue"
import { HiveService } from "@opencode/core/hive/service"
import { Job } from "@opencode/core/job"
import { KV } from "@opencode/core/kv"
import { Location } from "@opencode/core/location"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { Model } from "@opencode/core/model"
import { Permission } from "@opencode/core/permission"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { PluginSupervisor } from "@opencode/core/plugin/supervisor"
import { Provider } from "@opencode/core/provider"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionExecution } from "@opencode/core/session/execution"
import { SessionRestart } from "@opencode/core/session/execution/restart"
import { SessionRunnerModel } from "@opencode/core/session/runner/model"
import { SessionStore } from "@opencode/core/session/store"
import { SubagentJob } from "@opencode/core/session/subagent-job"
import { Tool } from "@opencode/core/tool"
import { SubagentTool } from "@opencode/core/tool/plugin/subagent"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { FSUtil } from "@opencode/util/fs-util"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { Context, Effect, Layer, Stream } from "effect"
import path from "path"
import { tempGlobalLayer } from "../fixture/global"
import { offlineModels } from "../fixture/models"
import { tmpdirScoped } from "../fixture/tmpdir"
import { host } from "../plugin/host"

/** Polls (real time) until the effect returns a defined value. */
export const eventually = <A, E, R>(effect: Effect.Effect<A | undefined, E, R>, remaining = 500, label = ""): Effect.Effect<A, E, R> =>
  Effect.gen(function* () {
    const value = yield* effect
    if (value !== undefined) return value
    if (remaining === 0) return yield* Effect.die(new Error(`condition not reached ${label}`))
    yield* Effect.promise(() => Bun.sleep(10))
    return yield* eventually(effect, remaining - 1, label)
  })

/** Models of one fake maker plus a second provider that can serve as a reroute target. */
export const models = [
  { providerID: "anthropic", id: "claude-opus-5", name: "Claude Opus 5", family: "claude-opus", cost: 75 },
  { providerID: "anthropic", id: "claude-sonnet-5", name: "Claude Sonnet 5", family: "claude-sonnet", cost: 15 },
  { providerID: "anthropic", id: "claude-haiku-5", name: "Claude Haiku 5", family: "claude-haiku", cost: 5 },
  { providerID: "alt", id: "rescue", name: "Rescue", family: "rescue", cost: 1 },
] as const

// HiveService and the services plugins need are Location-internal (Instance.Services does not export them), so this
// stand-in supervisor hands them to the test from inside the Location graph.
const captureNode = (captured: Captured) =>
  makeLocationNode({
    name: "test/hive-plugins",
    layer: Layer.effectDiscard(
      Effect.gen(function* () {
        captured.value = {
          context: yield* Effect.context<Needed>(),
          hive: yield* HiveService.Service,
          agents: yield* Agent.Service,
          hooks: yield* PluginHooks.Service,
          tools: yield* Tool.Service,
          harness: yield* HiveHarness.Service,
          providers: yield* Provider.Service,
          sessions: yield* Session.Service,
        }
      }),
    ),
    deps: [
      Agent.node,
      Bus.node,
      Config.node,
      Flag.node,
      FSUtil.node,
      Global.node,
      HiveHarness.node,
      HiveQueue.node,
      HiveService.node,
      Job.node,
      Model.node,
      Permission.node,
      PluginHooks.node,
      Provider.node,
      Session.node,
      SubagentJob.node,
      Tool.node,
    ],
  })

type Needed =
  | Agent.Service
  | Config.Service
  | FSUtil.Service
  | Flag.Service
  | Global.Service
  | HiveQueue.Service
  | HiveService.Service
  | Job.Service
  | Model.Service
  | Permission.Service
  | Session.Service
  | SubagentJob.Service

interface Captured {
  value:
    | {
        readonly context: Context.Context<Needed>
        readonly hive: HiveService.Interface
        readonly agents: Agent.Interface
        readonly hooks: PluginHooks.Interface
        readonly tools: Tool.Interface
        readonly harness: HiveHarness.Interface
        readonly providers: Provider.Interface
        readonly sessions: Session.Interface
      }
    | undefined
}

const nodes = LayerNode.group([
  Database.node,
  Bus.node,
  Job.node,
  Session.node,
  SessionExecution.node,
  SessionRestart.node,
  LocationServiceMap.node,
  SessionStore.node,
  KV.node,
  HiveQueue.node,
])

// The session's own model is what runs, so a test can tell routes apart by the model ID in each request.
const modelLayer = Layer.succeed(
  SessionRunnerModel.Service,
  SessionRunnerModel.Service.of({
    select: (session) => Effect.fail(new SessionRunnerModel.ModelNotSelectedError({ sessionID: session.id })),
    resolve: (session) =>
      Effect.succeed(
        SessionRunnerModel.resolved(
          LanguageModel.make({
            id: session.model?.id ?? "unset",
            provider: session.model?.providerID ?? "unset",
            route: OpenAIChat.route,
          }),
          {
            capabilities: { tools: true, input: ["text"], output: ["text"] },
            cost: [],
            limit: { context: 200_000, output: 32_000 },
          },
        ),
      ),
  }),
)

export const invalidRequest = () => new AIError({ reason: new InvalidRequestError({ message: "model not allowed" }) })

export const toolCalls = (...calls: ReadonlyArray<{ id: string; name: string; input: unknown }>) =>
  TestLLM.toolCalls(...calls.map((call) => LLMEvent.toolCall(call)))

export interface Options {
  /** Swarm files copied to `<tmp>/<name>.json` and added before the plugins load. */
  readonly swarms?: ReadonlyArray<unknown>
  readonly responder?: TestLLM.Responder
  /** Select this swarm and the `Anthropic` stack before plugins load. */
  readonly active?: string
  /** Replaces the default fake models. */
  readonly models?: ReadonlyArray<(typeof models)[number]>
  /** Written to `state.json` before anything reads it. */
  readonly state?: Hive.State
  /** Fake harness list; `"hang"` never answers, like a harness probe that is stuck. */
  readonly harnesses?: ReadonlyArray<Hive.Harness> | "hang"
}

const harnessLayer = (harnesses: ReadonlyArray<Hive.Harness> | "hang") =>
  Layer.succeed(
    HiveHarness.Service,
    HiveHarness.Service.of({
      list: () => (harnesses === "hang" ? Effect.never : Effect.succeed(harnesses)),
      refresh: () => (harnesses === "hang" ? Effect.never : Effect.succeed(harnesses)),
      changes: Stream.empty,
    }),
  )

/** A full app graph with a fake provider, the real config agent loader, Hive plugin and subagent tool. */
export const boot = Effect.fnUntraced(function* (options: Options = {}) {
  const captured: Captured = { value: undefined }
  const dir = yield* tmpdirScoped()
  yield* Effect.promise(() => Bun.write(path.join(dir.path, "opencode.json"), JSON.stringify({ experimental: { hive: true } })))
  const location = Location.Ref.make({ directory: AbsolutePath.make(dir.path) })
  const scope = yield* Effect.scope
  const global = yield* Layer.buildWithScope(tempGlobalLayer, scope)
  const llmContext = yield* Layer.buildWithScope(
    TestLLM.testLayer({ fallback: TestLLM.text("fallback", "fallback") }),
    scope,
  )
  const context = yield* Layer.buildWithScope(
    AppNodeBuilder.build(nodes, [
      Database.node.replace(Database.configured({ path: ":memory:" })),
      Global.node.replace(Layer.succeedContext(global)),
      offlineModels,
      PluginSupervisor.node.replace(captureNode(captured)),
      ...(options.harnesses ? [HiveHarness.node.replace(harnessLayer(options.harnesses))] : []),
      LayerNodePlatform.llmClient.replace(Layer.succeedContext(llmContext as Context.Context<LLMClientService>)),
      SessionRunnerModel.node.replace(modelLayer),
    ]),
    scope,
  )
  const locations = Context.get(context, LocationServiceMap.Service)
  const inLocation = <A, E, R>(effect: Effect.Effect<A, E, R>) => effect.pipe(Effect.provide(locations.get(location)))
  const config = Context.get(global, Global.Service).config
  const llm = Context.get(llmContext, TestLLM.Test)
  if (options.state) {
    yield* Effect.promise(async () => {
      await Bun.write(HivePaths.dirs(config).state, JSON.stringify(options.state))
    })
  }
  // Every toast the core asked for, from the first moment on.
  const notices: Array<{ variant: string; message: string }> = []
  yield* Context.get(context, Bus.Service)
    .subscribe(Hive.Event.Notice)
    .pipe(
      Stream.runForEach((event) => Effect.sync(() => void notices.push(event.data))),
      Effect.forkScoped({ startImmediately: true }),
    )
  if (options.responder) yield* llm.serve(options.responder)

  yield* inLocation(Effect.void)
  if (captured.value === undefined) throw new Error("Location services were not captured")
  const services = captured.value
  yield* inLocation(
    Effect.gen(function* () {
      const providers = services.providers
      yield* providers.transform((editor) =>
        (options.models ?? models).forEach((entry) =>
          editor.models.update(Provider.ID.make(entry.providerID), Model.ID.make(entry.id), (model) => {
            model.name = entry.name
            model.family = Model.Family.make(entry.family)
            model.cost = [
              {
                input: Money.USDPerMillionTokens.make(entry.cost / 5),
                output: Money.USDPerMillionTokens.make(entry.cost),
                cache: { read: Money.USDPerMillionTokens.make(0), write: Money.USDPerMillionTokens.make(0) },
              },
            ]
          }),
        ),
      )
      const hive = services.hive
      yield* Effect.forEach(options.swarms ?? [], (swarm, index) =>
        Effect.gen(function* () {
          const file = path.join(dir.path, `swarm-${index}.json`)
          yield* Effect.promise(() => Bun.write(file, JSON.stringify(swarm)))
          yield* hive.addSwarm(file, true)
        }),
      ).pipe(Effect.orDie)
      if (options.active) {
        yield* hive.selectStack("Anthropic").pipe(Effect.orDie)
        yield* hive.selectSwarm(options.active).pipe(Effect.orDie)
      }
    }),
  )

  // Plugins register after the swarm files exist so the config agent loader reads them at once.
  yield* inLocation(
    Effect.gen(function* () {
      const agents = services.agents
      const hooks = services.hooks
      const tools = services.tools
      const sessions = services.sessions
      const ctx = host({
        agent: {
          get: () => Effect.die("unused agent.get"),
          list: () => Effect.die("unused agent.list"),
          transform: agents.transform,
          reload: agents.reload,
        },
        session: {
          hook: (name, callback, hookOptions) => hooks.register("session", name, callback, hookOptions),
          switchModel: sessions.switchModel,
        },
        tool: {
          transform: tools.transform,
          reload: tools.reload,
          list: tools.list,
          hook: (name, callback) => hooks.register("tool", name, callback),
        },
        event: { subscribe: () => Stream.empty },
      })
      // Registered first so Hive's rules come after them.
      yield* agents.transform((editor) => {
        editor.update(Agent.ID.make("build"), (agent) => {
          agent.mode = "primary"
        })
        editor.update(Agent.ID.make("general"), (agent) => {
          agent.mode = "subagent"
          agent.description = "General agent"
        })
      })
      yield* ConfigAgentPlugin.Plugin.effect(ctx).pipe(Effect.provide(services.context))
      yield* HivePlugin.Plugin.effect(ctx).pipe(Effect.provide(services.context))
      yield* SubagentTool.Plugin.effect(ctx).pipe(Effect.provide(services.context))
    }),
  )

  return {
    dir: dir.path,
    config,
    location,
    llm,
    inLocation,
    sessions: Context.get(context, Session.Service),
    bus: Context.get(context, Bus.Service),
    hive: services.hive,
    notices,
    agents: services.agents,
    harness: services.harness,
  }
})

export const swarm = (name: string, maxParallel: number): Hive.SwarmFile => ({
  name,
  maxParallel,
  orchestrator: {
    name: "lead",
    tier: "$$$",
    role: "Leads",
    permissions: { read: "allow", edit: "deny", bash: "deny", webfetch: "deny" },
  },
  agents: [
    {
      name: "worker",
      tier: "$",
      role: "Works",
      permissions: { read: "allow", edit: "deny", bash: "deny", webfetch: "deny" },
    },
  ],
})
