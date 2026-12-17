import { describe, expect, test } from "bun:test"
import {
  AIError,
  CompactionPart,
  CompactionCheckpointResponse,
  HttpContext,
  StreamEvent,
  type LLMRequest,
  Message,
  SystemPart,
  type LanguageModel,
  ToolFailure,
  type UserMessage,
  TextPart,
} from "@opencode/ai/effect"
import { ChatCompletions, Messages } from "@opencode/ai/apis"
import { openai } from "@opencode/ai/providers/openai"
import { TestLLM, compileRequest } from "@opencode/ai/testing"
import type { SessionHooks } from "@opencode/plugin/effect/session"
import { Database } from "@opencode/core/database/database"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { LayerNodePlatform } from "@opencode/core/effect/app-node-platform"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Bus } from "@opencode/core/bus"
import { Event } from "@opencode/schema/event"
import { App } from "@opencode/core/app"
import { Permission } from "@opencode/core/permission"
import { EventTable } from "@opencode/core/event/sql"
import { Project } from "@opencode/core/project"
import { ProjectTable } from "@opencode/core/project/sql"
import { Form } from "@opencode/core/form"
import { Job } from "@opencode/core/job"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { Snapshot } from "@opencode/core/snapshot"
import { StepFailedError } from "@opencode/core/session/error"
import { SessionEvent } from "@opencode/core/session/event"
import { SessionCompaction } from "@opencode/core/session/compaction"
import { SessionInbox } from "@opencode/core/session/inbox"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionModelTransport } from "@opencode/core/session/model-transport"
import { Money } from "@opencode/schema/money"
import { SessionProjector } from "@opencode/core/session/projector"
import { SessionExecution } from "@opencode/core/session/execution"
import { SessionRunCoordinator } from "@opencode/core/session/run-coordinator"
import { SessionRunner } from "@opencode/core/session/runner/index"
import { SessionRunnerLLM } from "@opencode/core/session/runner/llm"
import { SessionRunnerModel } from "@opencode/core/session/runner/model"
import { SessionUsage } from "@opencode/core/session/usage"
import { PluginSupervisor } from "@opencode/core/plugin/supervisor"
import { Plugin } from "@opencode/core/plugin"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { PluginPromise } from "@opencode/core/plugin/promise"
import { OptimizePlugin } from "@opencode/core/plugin/optimize"
import { IdentityPlugin } from "@opencode/core/plugin/identity"
import { QuestionTool } from "@opencode/core/tool/plugin/question"
import { Agent } from "@opencode/core/agent"
import { Config } from "@opencode/core/config"
import { Document, Info } from "@opencode/schema/config"
import { ConfigCompaction } from "@opencode/schema/config/compaction"
import { ConfigExperimental } from "@opencode/schema/config/experimental"
import { Tool } from "@opencode/core/tool"
import type { Info as ToolInfo } from "@opencode/schema/tool"
import {
  InstructionStateTable,
  SessionInboxTable,
  SessionMessageTable,
  SessionPartTable,
  SessionTable,
} from "@opencode/core/session/sql"
import { InstructionEntry } from "@opencode/core/session/instruction-entry"
import { SessionStore } from "@opencode/core/session/store"
import { Instructions } from "@opencode/core/instructions/index"
import { InstructionBuiltIns } from "@opencode/core/instructions/builtins"
import { InstructionDiscovery } from "@opencode/core/instruction-discovery"
import { SkillInstructions } from "@opencode/core/skill/instructions"
import { ReferenceInstructions } from "@opencode/core/reference/instructions"
import { McpInstructions } from "@opencode/core/mcp/instructions"
import { SessionSystemPrompt } from "@opencode/core/session/system-prompt"
import { ID, Model } from "@opencode/core/model"
import { Credential } from "@opencode/schema/credential"
import { Location } from "@opencode/core/location"
import { Provider } from "@opencode/core/provider"
import {
  Cause,
  Context,
  DateTime,
  Deferred,
  Effect,
  Exit,
  Fiber,
  Layer,
  Queue,
  Schema,
  Scope,
  Stream,
  Tracer,
} from "effect"
import { TestClock } from "effect/testing"
import { and, asc, desc, eq, sql } from "drizzle-orm"
import { TestDatabase } from "./lib/database"
import { testEffect } from "./lib/effect"
import { promptLocationNode } from "./fixture/prompt-location"
import { httpFailure } from "./fixture/provider-failure"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { Expected } from "./lib/session-message"
import { permissionLayer } from "./lib/permission"
import { agentHost, modelHost, host, noProviders } from "./plugin/host"
import { CodeModeAgents } from "@opencode/core/codemode/agents"
import { CodeModeCatalog } from "@opencode/core/codemode/catalog"
import { CodeModeInstructions } from "@opencode/core/codemode/instructions"
import { languageModel } from "../../ai/test/lib/model"

const emptyCodeMode = `${CodeModeInstructions.render(CodeModeCatalog.build({ tools: [] }))}\n\n`
type ToolBarrier = {
  readonly count: number
  readonly started: Deferred.Deferred<void>
  readonly release: Deferred.Deferred<void>
  active: number
  maxActive: number
}
class LLMRequests extends Context.Service<LLMRequests, LLMRequest[]>()("test/LLMRequests") {}
const testLLM = Layer.unwrap(
  Effect.sync(() => {
    const requests: LLMRequest[] = []
    return TestLLM.layer({
      fallback: [],
      transformRequest: (request) => {
        const transformed = {
          ...request,
          system: request.system.map((part) => ({
            ...part,
            text: part.text.replace(emptyCodeMode, ""),
          })),
          tools: request.tools.filter((tool) => tool.name !== "execute"),
        }
        requests.push(transformed)
        return transformed
      },
    }).pipe(Layer.merge(Layer.succeed(LLMRequests, requests)))
  }),
)
type ModelLimit = { readonly context: number; readonly input?: number; readonly output: number }
const defaultModelLimit = { context: 200_000, output: 32_000 }
const modelLimits = new Map<string, ModelLimit>()
const testModel = (id: string, limit: ModelLimit = defaultModelLimit): LanguageModel => {
  modelLimits.set(id, limit)
  return languageModel({
    id,
    provider: "fake",
    api: ChatCompletions.with({ baseURL: "https://api.openai.com/v1", metadataKey: "openai" }),
  })
}
const model = testModel("fake-model")
const defaultSystem = SessionSystemPrompt.make([])
const identity = (providerID: string, id: string) =>
  ["# Your Model", `- Name: ${id}`, `- Provider ID: ${providerID}`, `- Model ID: ${id}`].join("\n")
const fakeIdentity = identity("fake", "fake-model")
const replacementIdentity = identity("fake", "replacement")
const gptIdentity = identity("openai", "gpt-5")
const replacementModel = testModel("replacement")
const compactModel = testModel("compact", { context: 4_000, output: 50 })
const fullOutputModel = testModel("full-output", { context: 262_144, output: 262_144 })
const unknownContextModel = testModel("unknown-context", { context: 0, output: 32_000 })
const undersizedContextModel = testModel("undersized-context", { context: 1, output: 1_000 })
const recoveryModel = testModel("recovery", { context: 200_000, output: 1_000 })
const fittedOutputModel = testModel("fitted-output", { context: 100_000, output: 64_000 })
const smallWindowModel = testModel("small-window", { context: 64_000, output: 16_000 })
const largeOutputModel = testModel("large-output", { context: 1_000_000, output: 1_000_000 })

test("calculates step cost using the matching context tier", () => {
  expect(
    SessionUsage.calculateCost(
      [
        {
          input: Money.USDPerMillionTokens.make(1),
          output: Money.USDPerMillionTokens.make(2),
          cache: {
            read: Money.USDPerMillionTokens.make(0.1),
            write: Money.USDPerMillionTokens.make(0.5),
          },
        },
        {
          tier: { type: "context", size: 100 },
          input: Money.USDPerMillionTokens.make(3),
          output: Money.USDPerMillionTokens.make(4),
          cache: {
            read: Money.USDPerMillionTokens.make(0.2),
            write: Money.USDPerMillionTokens.make(0.6),
          },
        },
      ],
      { input: 80, output: 10, reasoning: 2, cache: { read: 20, write: 1 } },
    ),
  ).toBeCloseTo(0.0002926)
})

test("ignores malformed model cost fields", () => {
  const costs = [
    {
      input: Money.USDPerMillionTokens.make(3),
      output: Money.USDPerMillionTokens.make(15),
      cache: {
        read: Money.USDPerMillionTokens.make(0.3),
        write: Money.USDPerMillionTokens.make(3.75),
      },
    },
  ]
  Object.assign(costs[0], { input: {} })

  expect(
    SessionUsage.calculateCost(costs, {
      input: 1_000_000,
      output: 100_000,
      reasoning: 0,
      cache: { read: 0, write: 0 },
    }),
  ).toBe(Money.USD.make(1.5))
})

test("does not apply an ineligible tier without base pricing", () => {
  expect(
    SessionUsage.calculateCost(
      [
        {
          tier: { type: "context", size: 100 },
          input: Money.USDPerMillionTokens.make(3),
          output: Money.USDPerMillionTokens.make(4),
          cache: {
            read: Money.USDPerMillionTokens.make(0.2),
            write: Money.USDPerMillionTokens.make(0.6),
          },
        },
      ],
      { input: 80, output: 10, reasoning: 2, cache: { read: 20, write: 0 } },
    ),
  ).toBe(Money.USD.zero)
})

const resolvesModel: Effect.Effect<void, SessionRunnerModel.Error> = Effect.void

const makeRunnerState = (compaction?: SessionRunnerModel.Resolved["compaction"]) => {
  let toolBarrier: ToolBarrier | undefined
  const releaseTools = (barrier: ToolBarrier) =>
    Effect.sync(() => {
      if (toolBarrier === barrier) toolBarrier = undefined
    }).pipe(Effect.andThen(Deferred.succeed(barrier.release, undefined)), Effect.asVoid)
  return {
    currentModel: model,
    credentialID: undefined as Credential.ID | undefined,
    compaction,
    experimental: undefined as ConfigExperimental.Info | undefined,
    modelResolveHook: resolvesModel,
    selectionError: undefined as SessionRunnerModel.ModelUnavailableError | undefined,
    systemBaseline: "Initial context",
    systemRemoved: false,
    systemUnavailable: false,
    systemLoadHook: Effect.void,
    activationHook: Effect.void,
    skillBaselines: new Map<Agent.ID, string>(),
    authorizations: new Array<Tool.Context>(),
    executions: new Array<string>(),
    settlements: new Array<{
      readonly sessionID: Session.ID
      readonly exit: Exit.Exit<void, SessionRunner.RunError>
      readonly reason?: "user"
    }>(),
    closedTransports: new Array<Session.ID>(),
    spans: new Array<Tracer.NativeSpan>(),
    blockTools: (count = 1) =>
      Effect.acquireRelease(
        Effect.all({ started: Deferred.make<void>(), release: Deferred.make<void>() }).pipe(
          Effect.map((deferreds) => {
            const barrier = { count, ...deferreds, active: 0, maxActive: 0 }
            toolBarrier = barrier
            return barrier
          }),
        ),
        releaseTools,
      ).pipe(
        Effect.map((barrier) => ({
          started: Deferred.await(barrier.started),
          release: releaseTools(barrier),
          maxActive: Effect.sync(() => barrier.maxActive),
        })),
      ),
    awaitToolBarrier: Effect.suspend(() => {
      const barrier = toolBarrier
      if (!barrier) return Effect.void
      barrier.active++
      barrier.maxActive = Math.max(barrier.maxActive, barrier.active)
      return (barrier.active === barrier.count ? Deferred.succeed(barrier.started, undefined) : Effect.void).pipe(
        Effect.andThen(Deferred.await(barrier.release)),
        Effect.ensuring(Effect.sync(() => barrier.active--)),
      )
    }),
  }
}

class RunnerState extends Context.Service<RunnerState, ReturnType<typeof makeRunnerState>>()("test/SessionRunner") {}

const permissionFail = {
  name: "permission_fail",
  description: "Reject a permission",
  input: Schema.Struct({}),
  output: Schema.Struct({}),
  execute: () =>
    new ToolFailure({
      message: "Permission denied: edit",
      error: new Permission.BlockedError({
        rules: [],
        permission: "edit",
        resources: ["src/index.ts"],
      }),
    }),
}
const permission = permissionLayer()
const transformTools = (registry: Tool.Interface, tools: Readonly<Record<string, ToolInfo>>, options?: Tool.Options) =>
  registry.transform((editor) =>
    Object.entries(tools).forEach(([name, tool]) => editor.add({ ...tool, name, options: options ?? tool.options })),
  )
const layer = Layer.unwrap(
  Effect.map(RunnerState, (state) => {
    const modelTransport = Layer.succeed(
      SessionModelTransport.Service,
      SessionModelTransport.Service.of({
        context: () => Context.empty(),
        close: (sessionID) => Effect.sync(() => state.closedTransports.push(sessionID)),
        closeAll: Effect.void,
      }),
    )
    const echo = Layer.effectDiscard(
      Tool.Service.use((registry) =>
        transformTools(
          registry,
          {
            echo: {
              name: "echo",
              description: "Echo text",
              input: Schema.Struct({ text: Schema.String }),
              output: Schema.Struct({ text: Schema.String }),
              execute: ({ text }, context) =>
                Effect.gen(function* () {
                  state.authorizations.push(context)
                  state.executions.push(text)
                  yield* state.awaitToolBarrier
                  return { output: { text }, content: text }
                }),
            },
            defect: {
              name: "defect",
              description: "Fail unexpectedly",
              input: Schema.Struct({}),
              output: Schema.Struct({}),
              execute: () => state.awaitToolBarrier.pipe(Effect.andThen(Effect.die("unexpected tool defect"))),
            },
            storefail: {
              name: "storefail",
              description: "Produce output that cannot be persisted",
              input: Schema.Struct({}),
              output: Schema.Struct({}),
              execute: () => Effect.succeed({ output: {} }),
            },
          },
          { codemode: false },
        ),
      ),
    )
    const echoNode = makeLocationNode({ name: "test/session-runner-tools", layer: echo, deps: [Tool.node] })
    const models = Layer.mock(SessionRunnerModel.Service)({
      select: (session) =>
        Effect.gen(function* () {
          if (state.selectionError) return yield* state.selectionError
          const selected = session.model?.id === "replacement" ? replacementModel : state.currentModel
          return {
            info: Model.Info.default(Provider.ID.make(selected.provider), Model.ID.make(selected.id)),
            variant: session.model?.variant,
          }
        }),
      resolve: (session) =>
        state.modelResolveHook.pipe(
          Effect.map(() => {
            const selected = session.model?.id === "replacement" ? replacementModel : state.currentModel
            return SessionRunnerModel.resolved(selected, {
              capabilities: { tools: true, input: ["text", "image"], output: ["text"] },
              cost: [],
              limit: modelLimits.get(String(selected.id)) ?? defaultModelLimit,
              variant: session.model?.variant,
              credentialID: state.credentialID,
              compaction: state.compaction,
            })
          }),
        ),
    })
    const systemContextKey = Instructions.Key.make("test/context")
    const systemContext = Layer.mock(InstructionBuiltIns.Service, {
      load: () =>
        Effect.sync(() =>
          Instructions.make({
            key: systemContextKey,
            codec: Schema.toCodecJson(Schema.String),
            read: state.systemLoadHook.pipe(
              Effect.andThen(
                Effect.sync(() =>
                  state.systemUnavailable
                    ? Instructions.unavailable
                    : state.systemRemoved
                      ? Instructions.removed
                      : state.systemBaseline,
                ),
              ),
            ),
            render: {
              initial: String,
              changed: (_previous, current) => current,
              removed: () => "System context source removed: test/context",
            },
          }),
        ),
    })
    const instructionContext = Layer.mock(InstructionDiscovery.Service, {
      project: true,
      global: true,
      claude: true,
      load: () => Effect.succeed(Instructions.empty),
    })
    const skillInstructions = Layer.mock(SkillInstructions.Service, {
      load: (policy) => {
        // `setup` tags each agent's ruleset with a `skill` rule naming that agent.
        const baseline = Permission.Policy.relevant(policy, "skill")
          .map((rule) => state.skillBaselines.get(Agent.ID.make(rule.resource)))
          .findLast((text) => text !== undefined)
        return Effect.succeed(
          baseline === undefined
            ? Instructions.empty
            : Instructions.make({
                key: Instructions.Key.make("test/skill-guidance"),
                codec: Schema.toCodecJson(Schema.String),
                read: Effect.succeed(baseline),
                render: {
                  initial: String,
                  changed: (_previous, current) => current,
                  removed: () => "Skill guidance removed",
                },
              }),
        )
      },
    })
    const referenceInstructions = Layer.mock(ReferenceInstructions.Service, {
      load: () => Effect.succeed(Instructions.empty),
    })
    const mcpInstructions = Layer.mock(McpInstructions.Service, { load: () => Effect.succeed(Instructions.empty) })
    const config = Layer.mock(Config.Service, {
      entries: () =>
        Effect.sync(() => [
          new Document({
            type: "document",
            info: new Info({
              compaction: new ConfigCompaction.Info({
                buffer: 3_000,
                keep: new ConfigCompaction.Keep({ tokens: 1_000 }),
              }),
              ...(state.experimental === undefined ? {} : { experimental: state.experimental }),
            }),
          }),
        ]),
      compatibility: () => Effect.succeed({ claude: [], agents: [] }),
      changes: () => Stream.never,
    })
    const promptModels = Layer.mock(Model.Service, {
      get: () => Effect.undefined,
      all: () => Effect.succeed([]),
      available: () => Effect.succeed([]),
      default: () => Effect.undefined,
      small: () => Effect.undefined,
    })
    const replacements: LayerNode.Replacements = [
      Snapshot.node.replace(Snapshot.noopLayer),
      LayerNodePlatform.aiClient.replace(testLLM),
      SessionRunnerModel.node.replace(models),
      InstructionBuiltIns.node.replace(systemContext),
      InstructionDiscovery.node.replace(instructionContext),
      Location.node.replace(Location.boundNode({ directory: AbsolutePath.make("/project") })),
      SkillInstructions.node.replace(skillInstructions),
      ReferenceInstructions.node.replace(referenceInstructions),
      Permission.node.replace(permission),
      Config.node.replace(config),
      PluginSupervisor.node.replace(Layer.empty),
      Plugin.node.replace(Layer.mock(Plugin.Service, { awaitActivation: Effect.suspend(() => state.activationHook) })),
      SessionModelTransport.node.replace(modelTransport),
    ]
    const runnerLayer = AppNodeBuilder.build(SessionRunnerLLM.node, [
      ...replacements,
      McpInstructions.node.replace(mcpInstructions),
    ])
    const execution = Layer.effect(
      SessionExecution.Service,
      Effect.gen(function* () {
        const sessionRunner = yield* SessionRunner.Service
        function drain(
          sessionID: Session.ID,
          at: SessionRunner.Position,
          stopReason: ((reason: "user") => Effect.Effect<void>) | undefined,
        ): Effect.Effect<void, SessionRunner.RunError> {
          return sessionRunner
            .drain({ sessionID, at, stopReason })
            .pipe(
              Effect.flatMap((result) =>
                result._tag === "Complete" ? Effect.void : drain(sessionID, result.at, stopReason),
              ),
            )
        }
        let coordinator: SessionRunCoordinator.Coordinator<Session.ID, SessionRunner.RunError, "user">
        coordinator = yield* SessionRunCoordinator.make<Session.ID, SessionRunner.RunError, "user">({
          drain: (sessionID, force) =>
            drain(sessionID, { _tag: "Fresh", forced: force }, (reason) =>
              coordinator.interrupt(sessionID, reason).pipe(Effect.asVoid),
            ),
          settled: (sessionID, exit, reason) =>
            Effect.sync(() => void state.settlements.push({ sessionID, exit, reason })),
        })
        return SessionExecution.Service.of({
          active: coordinator.active,
          isActive: coordinator.isActive,
          resume: coordinator.run,
          wake: coordinator.wake,
          interrupt: (sessionID) => coordinator.interrupt(sessionID),
          awaitIdle: coordinator.awaitIdle,
        })
      }),
    ).pipe(
      Layer.provide(runnerLayer),
      Layer.provide(
        Layer.succeed(
          Tracer.Tracer,
          Tracer.make({
            span(options) {
              const span = new Tracer.NativeSpan(options)
              state.spans.push(span)
              return span
            },
          }),
        ),
      ),
      Layer.orDie,
    )
    return AppNodeBuilder.build(
      LayerNode.group([
        Database.node,
        Bus.node,
        Form.node,
        SessionProjector.node,
        SessionStore.node,
        SessionInbox.node,
        Agent.node,
        Model.node,
        Tool.node,
        PluginHooks.node,
        Job.node,
        echoNode,
        SessionRunnerModel.node,
        InstructionBuiltIns.node,
        InstructionDiscovery.node,
        InstructionEntry.node,
        SkillInstructions.node,
        ReferenceInstructions.node,
        Config.node,
        Snapshot.node,
        SessionCompaction.node,
        LayerNodePlatform.aiClient,
        SessionRunnerLLM.node,
        SessionExecution.node,
        Session.node,
      ]),
      [
        TestDatabase.replacement,
        ...replacements,
        Bus.node.replace(Bus.configured({ persist: true })),
        LocationServiceMap.node.replace(promptLocationNode),
        Model.node.replace(promptModels),
        SessionExecution.node.replace(execution),
      ],
    )
  }),
).pipe(Layer.provideMerge(Layer.sync(RunnerState, makeRunnerState)), Layer.provideMerge(testLLM))
const it = testEffect(layer)
const sessionID = Session.ID.make("ses_runner_test")
const otherSessionID = Session.ID.make("ses_runner_other")

const insertSession = (id: Session.ID, parentID?: Session.ID) =>
  Effect.gen(function* () {
    const { db } = yield* Database.Service
    yield* db
      .insert(SessionTable)
      .values({
        id,
        parent_id: parentID,
        project_id: Project.ID.global,
        slug: id,
        directory: "/project",
        title: "test",
        version: "test",
      })
      .onConflictDoNothing()
      .run()
      .pipe(Effect.orDie)
  })

const setup = Effect.gen(function* () {
  const { db } = yield* Database.Service
  const bus = yield* Bus.Service
  const sessionInbox = yield* SessionInbox.Service
  const agents = yield* Agent.Service
  const models = yield* Model.Service
  const hooks = yield* PluginHooks.Service
  const pluginHost = host({
    agent: agentHost(agents),
    model: modelHost(models),
    provider: noProviders,
    session: { hook: (name, callback) => hooks.register("session", name, callback) },
  })
  yield* Effect.forEach(OptimizePlugin.Plugins, (plugin) => plugin.effect(pluginHost), {
    discard: true,
  })
  yield* IdentityPlugin.Plugin.effect(pluginHost)
  yield* agents.transform((editor) => {
    editor.update(Agent.ID.make("build"), (agent) => {
      agent.mode = "primary"
    })
    // Skill instructions receive only a ruleset, so tag each agent with a rule naming itself for the mock.
    for (const id of ["build", "reviewer"]) {
      editor.update(Agent.ID.make(id), (agent) => {
        agent.permissions.push({ action: "skill", resource: id, effect: "allow" })
      })
    }
  })
  yield* db
    .insert(ProjectTable)
    .values({ id: Project.ID.global, worktree: AbsolutePath.make("/project"), sandboxes: [] })
    .onConflictDoNothing()
    .run()
    .pipe(Effect.orDie)
  yield* insertSession(sessionID)
  const state = yield* RunnerState
  const session = yield* Session.Service
  const llm = yield* TestLLM.Test
  const requests = yield* LLMRequests
  const admit = (text: string) => session.prompt({ sessionID, text, resume: false })
  const resume = session.resume(sessionID)
  return Object.assign(state, {
    db,
    bus,
    sessionInbox,
    session,
    llm,
    requests,
    admit,
    resume,
    context: session.context(sessionID),
    messages: session.messages({ sessionID }),
    inbox: session.inbox(sessionID),
    runPrompt: Effect.fnUntraced(function* (text: string) {
      const message = yield* admit(text)
      yield* resume
      return message
    }),
    // Pause coordinated Session.resume at its first model request, not a direct runner drain.
    resumePaused: Effect.gen(function* () {
      const gate = yield* llm.gate()
      const run = yield* resume.pipe(Effect.forkChild)
      yield* gate.started
      return { finish: gate.release.pipe(Effect.andThen(Fiber.join(run))) }
    }),
  })
})

type Scenario = Effect.Success<typeof setup>
const scenario = (
  name: string,
  body: (s: Scenario) => Effect.gen.Return<void, unknown, Layer.Success<typeof layer> | Scope.Scope>,
) =>
  it.effect(
    name,
    Effect.gen(function* () {
      const s = yield* setup
      return yield* body(s)
    }),
  )

// Nominal retry gaps: exponential from 2s capped at 10s, for 10 retries.
const RETRY_GAPS = [2_000, 4_000, 8_000, ...Array<number>(7).fill(10_000)]
// Longest possible gap per retry (+20% jitter); advancing the clock by these always fires the retry.
const RETRY_GAPS_MAX = RETRY_GAPS.map((gap) => gap * 1.2)
const RETRY_ATTEMPTS = RETRY_GAPS.map((_, index) => index + 2)

// Subscribe before resuming; model requests can arrive before retry backoff is scheduled.
const subscribeRetries = (s: Scenario) =>
  Effect.gen(function* () {
    const scheduled = yield* Queue.unbounded<SessionMessage.ID>()
    yield* s.bus.subscribe(SessionEvent.RetryScheduled).pipe(
      Stream.filter((event) => event.data.sessionID === sessionID),
      Stream.runForEach((event) => Queue.offer(scheduled, event.data.assistantMessageID)),
      Effect.forkScoped({ startImmediately: true }),
    )
    return scheduled
  })

const providerUnavailable = () =>
  new AIError({
    reason: new AIError.Network({
      message: "Provider unavailable",
      transport: "http",
      operation: "request",
    }),
  })

const streamDisconnected = () =>
  new AIError({
    reason: new AIError.Network({
      message: "The socket connection was closed unexpectedly",
      transport: "http",
      operation: "read",
    }),
  })

const continuationRejected = (recovery: "retry-full" | "rotate-and-retry-full") =>
  new AIError({
    reason: new AIError.Network({
      message: "Continuation rejected",
      transport: "websocket",
      operation: "read",
      phase: "receive",
      delivery: "rejected",
      recovery,
    }),
  })

const websocketDisconnected = () =>
  new AIError({
    reason: new AIError.Network({
      message: "WebSocket closed with code 1006",
      transport: "websocket",
      operation: "read",
      phase: "close",
      code: "1006",
      delivery: "accepted",
    }),
  })

const incompleteStream = () =>
  new AIError({
    reason: new AIError.Provider({
      problem: "incomplete-stream",
      message: "The provider response ended unexpectedly.",
    }),
  })

const providerRejected = (input: { readonly message: string }) =>
  new AIError({ reason: new AIError.InvalidRequest(input) })

const contextOverflow = (message: string) => new AIError({ reason: new AIError.ContextOverflow({ message }) })

const invalidRequest = () =>
  new AIError({
    reason: new AIError.InvalidRequest({ message: "Invalid request" }),
  })

const payloadTooLarge = () =>
  new AIError({
    reason: new AIError.PayloadTooLarge({ message: "Too large" }),
  })

const rateLimited = (retryAfterMs?: number) =>
  new AIError({
    reason: new AIError.RateLimit({ message: "Rate limited", retryAfterMs }),
  })

const setupOverflowRecovery = Effect.fnUntraced(function* (s: Scenario) {
  yield* s.llm.push(TestLLM.text("Earlier answer", "text-earlier"))
  yield* s.runPrompt("Earlier question ".repeat(700))
  s.currentModel = recoveryModel
  s.requests.length = 0
})

const messageTexts = (request: LLMRequest, role: "user" | "system") =>
  request.messages.flatMap((message) =>
    message.role === role ? message.content.flatMap((content) => (content.type === "text" ? [content.text] : [])) : [],
  )
const userTexts = (request: LLMRequest) => messageTexts(request, "user")
const systemTexts = (request: LLMRequest) => messageTexts(request, "system")
const messageRoles = (request: LLMRequest | undefined) => request?.messages.map((message) => message.role)

const recordedEventTypes = (id: Session.ID) =>
  Effect.gen(function* () {
    const { db } = yield* Database.Service
    return yield* db
      .select({ type: EventTable.type })
      .from(EventTable)
      .where(eq(EventTable.aggregate_id, id))
      .orderBy(asc(EventTable.seq))
      .all()
      .pipe(
        Effect.orDie,
        Effect.map((rows) => rows.map((row) => row.type)),
      )
  })

const recordedStepSettlementEvents = (id: Session.ID, assistantMessageID: SessionMessage.ID) =>
  Effect.gen(function* () {
    const { db } = yield* Database.Service
    const settlementTypes = new Set([
      "session.step.started.1",
      "session.tool.called.1",
      "session.tool.success.2",
      "session.tool.failed.2",
      "session.step.ended.1",
      "session.step.failed.1",
    ])
    return (yield* db
      .select({ type: EventTable.type, data: EventTable.data })
      .from(EventTable)
      .where(eq(EventTable.aggregate_id, id))
      .orderBy(asc(EventTable.seq))
      .all()
      .pipe(Effect.orDie)).filter(
      (event) => settlementTypes.has(event.type) && event.data.assistantMessageID === assistantMessageID,
    )
  })

const recordedStepSettlementTypes = (id: Session.ID, assistantMessageID: SessionMessage.ID) =>
  recordedStepSettlementEvents(id, assistantMessageID).pipe(Effect.map((events) => events.map((event) => event.type)))

const hostedCall = (id: string, query: string) =>
  StreamEvent.toolCall({ id, name: "web_search", input: { query }, providerExecuted: true })

const requireAssistant = (messages: readonly SessionMessage.Info[]) => {
  const assistant = messages.find((message) => message.type === "assistant")
  if (!assistant) throw new Error("Assistant message missing")
  return assistant
}

const replaySessionProjection = (id: Session.ID) =>
  Effect.gen(function* () {
    const { db } = yield* Database.Service
    const bus = yield* Bus.Service
    const recorded = yield* db
      .select()
      .from(EventTable)
      .where(eq(EventTable.aggregate_id, id))
      .orderBy(asc(EventTable.seq))
      .all()
      .pipe(Effect.orDie)

    yield* bus.remove(id)
    yield* db.delete(InstructionStateTable).where(eq(InstructionStateTable.session_id, id)).run().pipe(Effect.orDie)
    yield* db.delete(SessionInboxTable).where(eq(SessionInboxTable.session_id, id)).run().pipe(Effect.orDie)
    yield* db.delete(SessionMessageTable).where(eq(SessionMessageTable.session_id, id)).run().pipe(Effect.orDie)
    yield* Effect.forEach(
      recorded.map((event) => ({
        id: event.id,
        created: event.created,
        aggregateID: event.aggregate_id,
        seq: event.seq,
        type: event.type,
        data: event.data,
      })),
      (event) => bus.replay(event),
      { discard: true },
    )
  })

type FragmentKind = "text" | "reasoning" | "tool input"

type FragmentFixture = {
  readonly delta?: Event.Definition
  readonly completeEvents: StreamEvent[]
  readonly partialEvents: StreamEvent[]
  readonly expectedAssistant: unknown
  readonly expectedContent: unknown
}

const fragmentKinds: readonly FragmentKind[] = ["text", "reasoning", "tool input"]

const fragmentID = (kind: FragmentKind, suffix: string) => `${kind === "tool input" ? "call" : kind}-${suffix}`

const fragmentFixture = (kind: FragmentKind, id: string, chunks: readonly string[]): FragmentFixture => {
  const text = chunks.join("")
  switch (kind) {
    case "text": {
      const partialEvents = [
        StreamEvent.textStart({ id }),
        ...chunks.map((text) => StreamEvent.textDelta({ id, text })),
      ]
      const expectedContent = { type: "text", text }
      return {
        delta: SessionEvent.Text.Delta,
        partialEvents,
        completeEvents: [...partialEvents, StreamEvent.textEnd({ id }), StreamEvent.finish({ reason: "stop" })],
        expectedAssistant: { type: "assistant", finish: "stop", content: [expectedContent] },
        expectedContent,
      }
    }
    case "reasoning": {
      const partialEvents = [
        StreamEvent.reasoningStart({ id }),
        ...chunks.map((text) => StreamEvent.reasoningDelta({ id, text })),
      ]
      const expectedContent = { type: "reasoning", text }
      return {
        delta: SessionEvent.Reasoning.Delta,
        partialEvents,
        completeEvents: [...partialEvents, StreamEvent.reasoningEnd({ id }), StreamEvent.finish({ reason: "stop" })],
        expectedAssistant: { type: "assistant", finish: "stop", content: [expectedContent] },
        expectedContent,
      }
    }
    case "tool input": {
      const partialEvents = [
        StreamEvent.toolInputStart({ id, name: "echo" }),
        ...chunks.map((text) => StreamEvent.toolInputDelta({ id, name: "echo", text })),
      ]
      const expectedContent = { type: "tool", id, state: { status: "streaming", input: text } }
      return {
        partialEvents,
        completeEvents: [...partialEvents, StreamEvent.toolInputEnd({ id, name: "echo" })],
        expectedAssistant: {
          type: "assistant",
          content: [
            {
              type: "tool",
              id,
              state: { status: "error", input: {}, error: { type: "tool.input-incomplete" } },
            },
          ],
        },
        expectedContent,
      }
    }
  }
}

function* verifyEphemeralDeltas(s: Scenario, kind: FragmentKind) {
  const prompt = `Stream ${kind}`
  const chunks = Array.from({ length: 32 }, (_, index) => `${index},`)
  const fixture = fragmentFixture(kind, fragmentID(kind, "many"), chunks)
  const expectedContext = [{ type: "user", text: prompt }, fixture.expectedAssistant]
  yield* s.admit(prompt)
  const live = fixture.delta
    ? yield* s.bus.subscribe(fixture.delta).pipe(Stream.take(1), Stream.runCollect, Effect.forkScoped)
    : undefined
  yield* Effect.yieldNow
  yield* s.llm.push(fixture.completeEvents)

  yield* s.resume

  const deltas = fixture.delta
    ? yield* s.db
        .select({ type: EventTable.type })
        .from(EventTable)
        .where(eq(EventTable.type, Bus.versionedType(fixture.delta.type, 1)))
        .all()
        .pipe(Effect.orDie)
    : []
  if (live) {
    const streamed = Array.from(yield* Fiber.join(live))
    expect(streamed).toHaveLength(1)
    expect(
      streamed
        .map((event) => {
          if (!event.data || typeof event.data !== "object" || !("delta" in event.data))
            throw new Error("Expected delta event")
          if (typeof event.data.delta !== "string") throw new Error("Expected string delta")
          return event.data.delta
        })
        .join(""),
    ).toBe(chunks.join(""))
  }
  expect(deltas).toHaveLength(0)
  expect(yield* s.context).toMatchObject(expectedContext)

  yield* replaySessionProjection(sessionID)

  expect(yield* s.context).toMatchObject(expectedContext)
}

function* verifyPartialFlushOnFailure(s: Scenario, kind: FragmentKind) {
  const prompt = `Fail after ${kind}`
  const fixture = fragmentFixture(kind, fragmentID(kind, "partial"), ["Partial"])
  // A non-retryable failure keeps the step terminal so the flushed fragments settle durably.
  const failure = invalidRequest()
  yield* s.admit(prompt)
  yield* s.llm.push(TestLLM.failAfter(failure, ...fixture.partialEvents))

  expect(yield* s.resume.pipe(Effect.flip)).toBe(failure)
  expect(yield* s.context).toMatchObject([
    Expected.user(prompt),
    Expected.assistant({ finish: "error", error: { type: "provider.invalid-request", message: "Invalid request" } }, [
      kind === "tool input"
        ? Expected.failedTool(
            { id: fragmentID(kind, "partial") },
            { error: { type: "provider.invalid-request", message: "Invalid request" } },
          )
        : fixture.expectedContent,
    ]),
  ])
  expect(s.requests).toHaveLength(1)
}

function* verifyPartialFlushOnInterruption(s: Scenario, kind: FragmentKind) {
  const prompt = `Interrupt after ${kind}`
  const fixture = fragmentFixture(kind, fragmentID(kind, "interrupted"), ["Partial"])
  const streamed = yield* Deferred.make<void>()
  yield* s.admit(prompt)
  yield* s.llm.push(
    Stream.concat(
      Stream.fromIterable(fixture.partialEvents),
      Stream.fromEffect(Deferred.succeed(streamed, undefined)).pipe(Stream.flatMap(() => Stream.never)),
    ),
  )

  const runner = yield* SessionRunner.Service
  const fiber = yield* runner.drain({ sessionID, at: { _tag: "Fresh", forced: true } }).pipe(Effect.forkChild)
  yield* Deferred.await(streamed)
  yield* Fiber.interrupt(fiber)
  expect(yield* s.context).toMatchObject([
    Expected.user(prompt),
    Expected.assistant({ finish: "error", error: { type: "aborted", message: "Step interrupted" } }, [
      kind === "tool input"
        ? Expected.failedTool({ id: fragmentID(kind, "interrupted") }, {})
        : fixture.expectedContent,
    ]),
  ])
}

const prepareTitleGeneration = Effect.gen(function* () {
  const agents = yield* Agent.Service
  const { db } = yield* Database.Service
  yield* db.update(SessionTable).set({ title: null }).where(eq(SessionTable.id, sessionID)).run().pipe(Effect.orDie)
  yield* agents.transform((editor) =>
    editor.update(Agent.ID.make("title"), (agent) => {
      agent.mode = "primary"
      agent.hidden = true
      agent.system = "Generate a title."
    }),
  )
})

const watchRename = Effect.fnUntraced(function* (sessionID: Session.ID) {
  const bus = yield* Bus.Service
  return yield* bus.subscribe(SessionEvent.Renamed).pipe(
    Stream.filter((event) => event.data.sessionID === sessionID),
    Stream.take(1),
    Stream.runDrain,
    Effect.forkScoped({ startImmediately: true }),
  )
})

describe("SessionRunnerLLM", () => {
  scenario("generates the title while the first model step is still running", function* (s) {
    yield* prepareTitleGeneration

    yield* s.admit("First prompt")
    yield* s.llm.push(TestLLM.text("Generated title", "text-title"), Stream.never)
    const renamed = yield* watchRename(sessionID)
    const runner = yield* SessionRunner.Service
    const fiber = yield* runner.drain({ sessionID, at: { _tag: "Fresh", forced: true } }).pipe(Effect.forkChild)
    yield* Fiber.join(renamed)

    expect((yield* s.session.get(sessionID)).title).toBe("Generated title")
    yield* Fiber.interrupt(fiber)
  })

  scenario("does not automatically replace an existing session title", function* (s) {
    yield* prepareTitleGeneration
    yield* s.session.rename({ sessionID, title: "Manual title" })
    yield* s.admit("Follow-up prompt")
    yield* s.llm.push(TestLLM.text("Assistant response", "text-response"))

    yield* s.resume

    expect(s.requests).toHaveLength(1)
    expect((yield* s.session.get(sessionID)).title).toBe("Manual title")
  })

  scenario("coalesces title generation while a request is active", function* (s) {
    yield* prepareTitleGeneration

    const titleStarted = yield* Deferred.make<void>()
    const releaseTitle = yield* Deferred.make<void>()
    yield* Effect.gen(function* () {
      yield* s.admit("First prompt")
      yield* s.llm.push(
        Stream.unwrap(
          Deferred.succeed(titleStarted, undefined).pipe(
            Effect.andThen(Deferred.await(releaseTitle)),
            Effect.as(Stream.fromIterable(TestLLM.text("Generated title", "text-title"))),
          ),
        ),
        TestLLM.text("First response", "text-first"),
        TestLLM.text("Second response", "text-second"),
      )

      const first = yield* s.resume.pipe(Effect.forkChild)
      yield* Deferred.await(titleStarted).pipe(Effect.timeout("5 seconds"))
      expect(s.requests[0]?.system.map((part) => part.text)).toContain("Generate a title.")
      yield* Fiber.join(first)
      yield* s.admit("Second prompt")
      yield* s.resume

      expect(s.requests).toHaveLength(3)
      const renamed = yield* watchRename(sessionID)
      yield* Deferred.succeed(releaseTitle, undefined)
      yield* Fiber.join(renamed)
      expect((yield* s.session.get(sessionID)).title).toBe("Generated title")
    }).pipe(Effect.ensuring(Deferred.succeed(releaseTitle, undefined)))
  })

  scenario("retries title generation from the first prompt after title and execution failures", function* (s) {
    yield* prepareTitleGeneration

    yield* s.admit("First prompt")
    yield* s.llm.push(Stream.fail(invalidRequest()), Stream.fail(invalidRequest()))
    expect((yield* s.resume.pipe(Effect.exit))._tag).toBe("Failure")

    yield* s.admit("Second prompt")
    const titleFailed = yield* Deferred.make<void>()
    yield* s.llm.push(
      Stream.fail(providerRejected({ message: "Title provider unavailable" })).pipe(
        Stream.ensuring(Deferred.succeed(titleFailed, undefined)),
      ),
      TestLLM.text("Recovered", "text-recovered"),
    )
    yield* s.resume
    yield* Deferred.await(titleFailed)
    yield* Effect.yieldNow
    expect((yield* s.session.get(sessionID)).title).toBeUndefined()

    const renamed = yield* watchRename(sessionID)
    yield* s.admit("Third prompt")
    yield* s.llm.push(
      TestLLM.text("Generated title", "text-title"),
      TestLLM.text("Recovered again", "text-recovered-again"),
    )
    yield* s.resume
    yield* Fiber.join(renamed)

    expect(s.requests).toHaveLength(6)
    expect(JSON.stringify(s.requests[2]?.messages)).toContain("First prompt")
    expect(JSON.stringify(s.requests[2]?.messages)).not.toContain("Second prompt")
    expect(JSON.stringify(s.requests[4]?.messages)).toContain("First prompt")
    expect(JSON.stringify(s.requests[4]?.messages)).not.toContain("Third prompt")
    expect((yield* s.session.get(sessionID)).title).toBe("Generated title")
  })

  scenario("advertises and executes a location registered tool", function* (s) {
    const registry = yield* Tool.Service
    const contexts: Tool.Context[] = []
    yield* transformTools(
      registry,
      {
        location_context: {
          name: "location_context",
          description: "Read application context",
          input: Schema.Struct({ query: Schema.String }),
          output: Schema.Struct({ answer: Schema.String }),
          execute: ({ query }, context) =>
            Effect.gen(function* () {
              contexts.push(context)
              yield* context.progress({ phase: "reading" })
              return { output: { answer: query.toUpperCase() } }
            }),
        },
      },
      { codemode: false },
    )
    yield* s.admit("Use application context")
    yield* s.llm.push(TestLLM.toolCall("call-location", "location_context", { query: "hello" }), [])

    const progressFiber = yield* s.bus.subscribe(SessionEvent.Tool.Progress).pipe(
      Stream.filter((event) => event.data.sessionID === sessionID && event.data.id === "call-location"),
      Stream.take(1),
      Stream.runCollect,
      Effect.forkScoped({ startImmediately: true }),
    )

    yield* s.resume

    expect(s.requests[0]?.tools.map((tool) => tool.name)).toContain("location_context")
    expect(contexts).toEqual([
      {
        sessionID,
        agent: Agent.ID.make("build"),
        messageID: expect.stringMatching(/^msg_/),
        id: Tool.CallID.make("call-location"),
        progress: expect.any(Function),
        cancel: expect.anything(),
        tool: { call: expect.any(Function) },
      },
    ])
    expect(Array.from(yield* Fiber.join(progressFiber))[0]?.data.metadata).toEqual({ phase: "reading" })
    expect(yield* s.context).toMatchObject([
      Expected.user("Use application context"),
      Expected.assistant({}, [
        Expected.completedTool({ id: "call-location" }, { content: [Expected.text('{"answer":"HELLO"}')] }),
      ]),
    ])
  })

  scenario("executes a tool renamed by a session context hook", function* (s) {
    const hooks = yield* PluginHooks.Service
    yield* hooks.register("session", "context", (event) =>
      Effect.sync(() => {
        event.tools.renamed_echo = event.tools.echo!
        delete event.tools.echo
      }),
    )
    yield* s.admit("Use the renamed tool")
    yield* s.llm.push(TestLLM.toolCall("call-renamed", "renamed_echo", { text: "renamed" }), [])

    yield* s.resume

    expect(s.requests[0]?.tools.map((tool) => tool.name)).toContain("renamed_echo")
    expect(s.requests[0]?.tools.map((tool) => tool.name)).not.toContain("echo")
    expect(s.executions).toEqual(["renamed"])
  })

  scenario("passes stored message metadata to the context hook but not to the model request", function* (s) {
    const hooks = yield* PluginHooks.Service
    yield* hooks.register("session", "prompt", (event) =>
      Effect.sync(() => {
        event.metadata = { canary: { context: ["CANARY-TOKEN"] } }
      }),
    )
    yield* hooks.register("session", "context", (event) =>
      Effect.sync(() => {
        // Mirrors JavaScript plugins, which edit the payload in place.
        for (const message of event.messages) {
          const canary = message.metadata?.canary as { context: string[] } | undefined
          if (message.role !== "user" || canary === undefined) continue
          ;(message.content as Array<UserMessage["content"][number]>).unshift(TextPart.make(canary.context.join("\n")))
        }
      }),
    )
    yield* s.llm.push(TestLLM.text("Done", "text-done"))

    yield* s.runPrompt("Start")

    expect(s.requests[0]?.messages.at(-1)?.content).toEqual([TextPart.make("CANARY-TOKEN"), TextPart.make("Start")])
    expect(s.requests[0]?.messages.some((message) => Object.hasOwn(message, "metadata"))).toBe(false)
    const compiled = yield* compileRequest(s.requests[0]!)
    expect(JSON.stringify(compiled.body)).toContain("CANARY-TOKEN")
    expect(JSON.stringify(compiled.body)).not.toContain('"metadata"')
  })

  scenario("keeps context hook edits to messages without stored metadata", function* (s) {
    const hooks = yield* PluginHooks.Service
    yield* hooks.register("session", "context", (event) =>
      Effect.sync(() => {
        for (const message of event.messages) {
          if (message.role !== "user" || message.metadata !== undefined) continue
          ;(message.content as Array<UserMessage["content"][number]>).unshift(TextPart.make("EDITED"))
        }
      }),
    )
    yield* s.llm.push(TestLLM.text("Done", "text-done"))

    yield* s.runPrompt("Start")

    expect(s.requests[0]?.messages.at(-1)?.content).toEqual([TextPart.make("EDITED"), TextPart.make("Start")])
  })

  for (const resume of [false, true]) {
    scenario(
      `continues instead of going idle when a session idle hook admits input (resume: ${resume})`,
      function* (s) {
        const hooks = yield* PluginHooks.Service
        const idles: Session.ID[] = []
        yield* hooks.register("session", "experimental.idle", (event) =>
          Effect.gen(function* () {
            idles.push(event.sessionID)
            if (idles.length > 1) return
            yield* s.session
              .synthetic({
                sessionID: event.sessionID,
                text: "Keep going",
                description: "Continuing",
                metadata: { source: "test" },
                resume,
              })
              .pipe(Effect.orDie)
          }),
        )
        yield* s.llm.push(TestLLM.text("First answer", "text-first"), TestLLM.text("Second answer", "text-second"))

        yield* s.runPrompt("Start")

        expect(idles).toEqual([sessionID, sessionID])
        expect(s.requests).toHaveLength(2)
        expect(s.requests[1]?.messages.at(-1)).toMatchObject({
          role: "user",
          content: [{ type: "text", text: "Keep going" }],
        })
        expect(yield* s.context).toMatchObject([
          Expected.user("Start"),
          Expected.assistant({}, [Expected.text("First answer")]),
          { type: "synthetic", text: "Keep going", description: "Continuing", metadata: { source: "test" } },
          Expected.assistant({}, [Expected.text("Second answer")]),
        ])
      },
    )
  }

  scenario("runs the session idle hook only once the session would go idle", function* (s) {
    const hooks = yield* PluginHooks.Service
    const idles: number[] = []
    yield* hooks.register("session", "experimental.idle", () => Effect.sync(() => idles.push(s.requests.length)))
    yield* s.admit("First")
    yield* s.llm.push(TestLLM.toolCall("call-echo", "echo", { text: "hello" }), TestLLM.text("Done", "text-done"))

    yield* s.resume

    expect(s.requests).toHaveLength(2)
    expect(idles).toEqual([2])
  })

  scenario("records step hook messages ahead of the step's prompt, once per step and not per retry", function* (s) {
    const hooks = yield* PluginHooks.Service
    const firsts: boolean[] = []
    yield* hooks.register("session", "experimental.step", (event) =>
      Effect.sync(() => {
        firsts.push(event.first)
        event.messages.push({ text: `Reminder ${firsts.length}`, metadata: { reminder: true } })
      }),
    )
    yield* hooks.register("session", "retry", (event) =>
      Effect.sync(() => {
        event.decision = { retry: true, delay: 0 }
      }),
    )
    yield* s.llm.push(
      TestLLM.complete({ reason: "content-filter", raw: "refusal", detail: "Output flagged by safety filter." }),
      TestLLM.toolCall("call-echo", "echo", { text: "hello" }),
      TestLLM.text("Done", "text-done"),
    )

    yield* s.runPrompt("Start")

    expect(s.requests).toHaveLength(3)
    expect(firsts).toEqual([true, false])
    const context = yield* s.context
    expect(context.map((message) => message.type)).toEqual(["synthetic", "user", "assistant", "synthetic", "assistant"])
    expect(context[0]).toMatchObject({ type: "synthetic", text: "Reminder 1", metadata: { reminder: true } })
    expect(context[3]).toMatchObject({ type: "synthetic", text: "Reminder 2" })
    expect(s.requests[0]?.messages.map((message) => message.role)).toEqual(["user", "user"])
  })
  scenario("passes background work of the session and its descendants to the idle hook", function* (s) {
    const jobs = yield* Job.Service
    const hooks = yield* PluginHooks.Service
    const childID = Session.ID.make("ses_runner_child")
    yield* insertSession(childID, sessionID)
    yield* insertSession(otherSessionID)
    const background = (recovery: Job.Recovery, id: string) =>
      jobs.start({ id, type: recovery.kind, recovery, run: Effect.never }).pipe(Effect.andThen(jobs.background(id)))
    yield* background({ kind: "shell", sessionID, shellID: "shell-own", command: "bun dev" }, "shell-own")
    yield* background(
      {
        kind: "subagent",
        parentSessionID: sessionID,
        childSessionID: childID,
        agent: "explore",
        description: "Find callers",
      },
      childID,
    )
    yield* background({ kind: "shell", sessionID: childID, shellID: "shell-child", command: "bun test" }, "shell-child")
    yield* background(
      { kind: "shell", sessionID: otherSessionID, shellID: "shell-other", command: "bun build" },
      "shell-other",
    )
    // Blocking work is not background work: only jobs moved to the background count.
    yield* jobs.start({
      id: "shell-blocking",
      type: "shell",
      recovery: { kind: "shell", sessionID, shellID: "shell-blocking", command: "sleep 10" },
      run: Effect.never,
    })
    const events: SessionHooks["experimental.idle"][] = []
    yield* hooks.register("session", "experimental.idle", (event) => Effect.sync(() => events.push(event)))
    yield* s.llm.push(TestLLM.text("Waiting on background work", "text-waiting"))

    yield* s.runPrompt("Start")

    expect(events).toHaveLength(1)
    expect(events[0]?.background).toEqual([
      { kind: "shell", sessionID, shellID: "shell-own", command: "bun dev" },
      { kind: "subagent", sessionID, childSessionID: childID, agent: "explore", description: "Find callers" },
      { kind: "shell", sessionID: childID, shellID: "shell-child", command: "bun test" },
    ])
  })

  scenario("runs the idle hook again when a background notice wakes the session", function* (s) {
    const jobs = yield* Job.Service
    const hooks = yield* PluginHooks.Service
    const done = yield* Deferred.make<string>()
    yield* jobs.start({
      id: "shell-own",
      type: "shell",
      recovery: { kind: "shell", sessionID, shellID: "shell-own", command: "bun test" },
      run: Deferred.await(done),
    })
    yield* jobs.background("shell-own")
    const background: number[] = []
    yield* hooks.register("session", "experimental.idle", (event) =>
      Effect.sync(() => background.push(event.background.length)),
    )
    yield* s.llm.push(
      TestLLM.text("Waiting for the tests", "text-waiting"),
      TestLLM.text("Tests passed", "text-passed"),
    )

    yield* s.runPrompt("Start")
    yield* Deferred.succeed(done, "ok")
    yield* jobs.wait({ id: "shell-own" })
    // Admitted the way the shell tool delivers a background notice: the default resume wakes the Session.
    yield* s.session.synthetic({ sessionID, text: "Command finished" }).pipe(Effect.orDie)
    yield* s.session.wait(sessionID)

    expect(background).toEqual([1, 0])
    expect(s.requests).toHaveLength(2)
  })

  scenario("runs the idle hook after a move delivered at the idle boundary", function* (s) {
    const runner = yield* SessionRunner.Service
    const hooks = yield* PluginHooks.Service
    const idles: Session.ID[] = []
    yield* hooks.register("session", "experimental.idle", (event) => Effect.sync(() => idles.push(event.sessionID)))
    yield* s.admit("Before moving")
    yield* s.llm.push(TestLLM.text("Done", "text-done"))
    const stream = yield* s.llm.gate()
    const run = yield* runner.drain({ sessionID }).pipe(Effect.forkChild)
    yield* stream.started
    yield* s.sessionInbox.admit({
      id: SessionMessage.ID.create(),
      sessionID,
      item: {
        type: "move",
        payload: {
          location: Location.Ref.make({ directory: AbsolutePath.make("/project") }),
          projectID: Project.ID.global,
        },
        delivery: "queue",
      },
    })
    yield* stream.release
    const moved = yield* Fiber.join(run)

    expect(moved).toEqual(SessionRunner.DrainResult.Moved({ at: { _tag: "BetweenTurns" } }))
    expect(idles).toEqual([])
    if (moved._tag !== "Moved") throw new Error("Expected a Location handoff")

    // The destination drain has nothing to promote but still owes the idle hook for the step before the move.
    yield* runner.drain({ sessionID, at: moved.at })

    expect(idles).toEqual([sessionID])
    expect(s.requests).toHaveLength(1)
  })

  scenario("keeps idle hook input pending across a compaction admitted with it", function* (s) {
    const hooks = yield* PluginHooks.Service
    const idles: Session.ID[] = []
    yield* hooks.register("session", "experimental.idle", (event) =>
      Effect.gen(function* () {
        idles.push(event.sessionID)
        if (idles.length > 1) return
        yield* s.session.synthetic({ sessionID, text: "Keep going", resume: false }).pipe(Effect.orDie)
        yield* s.session.compact({ sessionID }).pipe(Effect.orDie)
      }),
    )
    yield* s.llm.push(
      TestLLM.text("First answer", "text-first"),
      TestLLM.text("## Objective\n- summary", "hook-summary"),
      TestLLM.text("Second answer", "text-second"),
    )

    yield* s.runPrompt("Start")

    expect(idles).toEqual([sessionID, sessionID])
    expect(s.requests).toHaveLength(3)
    expect(userTexts(s.requests[2])).toContain("Keep going")
    expect((yield* s.context).filter((message) => message.type === "synthetic")).toHaveLength(1)
    expect(yield* s.inbox).toEqual([])
  })

  scenario("does not run the session idle hook after manual compaction of an idle session", function* (s) {
    yield* s.runPrompt("First")
    const hooks = yield* PluginHooks.Service
    const idles: Session.ID[] = []
    yield* hooks.register("session", "experimental.idle", (event) => Effect.sync(() => idles.push(event.sessionID)))
    yield* s.llm.push(TestLLM.text("## Objective\n- summary", "idle-summary"))

    yield* s.session.compact({ sessionID })
    yield* s.resume

    expect(s.requests).toHaveLength(2)
    expect(idles).toEqual([])
  })

  scenario("executes the tool advertised before a registry reload", function* (s) {
    const registry = yield* Tool.Service
    const scope = yield* Scope.make()
    const executions: string[] = []
    yield* transformTools(
      registry,
      {
        reloaded: {
          name: "reloaded",
          description: "Record the advertised tool",
          input: Schema.Struct({}),
          output: Schema.Struct({ value: Schema.String }),
          execute: () =>
            Effect.sync(() => executions.push("advertised")).pipe(Effect.as({ output: { value: "advertised" } })),
        },
      },
      { codemode: false },
    ).pipe(Scope.provide(scope))
    yield* s.admit("Use the reloaded tool")
    yield* s.llm.push(TestLLM.toolCall("call-reloaded", "reloaded", {}), [])

    const run = yield* s.resumePaused
    yield* Scope.close(scope, Exit.void)
    yield* transformTools(
      registry,
      {
        reloaded: {
          name: "reloaded",
          description: "Record the replacement tool",
          input: Schema.Struct({}),
          output: Schema.Struct({ value: Schema.String }),
          execute: () =>
            Effect.sync(() => executions.push("replacement")).pipe(Effect.as({ output: { value: "replacement" } })),
        },
      },
      { codemode: false },
    )
    yield* run.finish

    expect(executions).toEqual(["advertised"])
    expect(yield* s.context).toMatchObject([
      Expected.user("Use the reloaded tool"),
      Expected.assistant({}, [
        Expected.completedTool({ id: "call-reloaded" }, { content: [Expected.text('{"value":"advertised"}')] }),
      ]),
    ])
  })

  scenario("starts a real runner step after default prompt recording", function* (s) {
    const message = yield* s.session.prompt({
      sessionID,
      text: "Run automatically",
    })
    yield* s.session.wait(sessionID)

    expect(s.requests).toHaveLength(1)
    expect(yield* s.messages).toMatchObject([{ id: message.id, type: "user", text: "Run automatically" }])
  })

  scenario("runs a follow-up when synthetic input arrives during an active continuation", function* (s) {
    const secondStarted = yield* Deferred.make<void>()
    const releaseSecond = yield* Deferred.make<void>()
    yield* s.llm.push(
      Stream.fromIterable(TestLLM.toolCall("call-echo", "echo", { text: "background started" })),
      Stream.unwrap(
        Deferred.succeed(secondStarted, undefined).pipe(
          Effect.andThen(Deferred.await(releaseSecond)),
          Effect.as(Stream.fromIterable(TestLLM.stop())),
        ),
      ),
      Stream.fromIterable(TestLLM.text("Handled completion", "text-completion")),
    )
    yield* s.admit("Start background work")
    const running = yield* s.resume.pipe(Effect.forkChild({ startImmediately: true }))
    yield* Deferred.await(secondStarted)

    yield* s.session.synthetic({ sessionID, text: "Background work completed" })
    yield* Deferred.succeed(releaseSecond, undefined)
    yield* Fiber.join(running)

    expect(s.requests).toHaveLength(3)
    expect(userTexts(s.requests[2])).toContain("Background work completed")
  })

  scenario("streams one request with registry definitions from chronological user history", function* (s) {
    yield* s.admit("First")
    yield* s.runPrompt("Second")

    expect(s.requests).toHaveLength(1)
    expect(s.requests[0]?.model).toBe(model)
    expect(s.requests[0]?.tools.map((tool) => tool.name)).toEqual(["defect", "echo", "storefail"])
    expect(s.requests[0]?.messages.map((message) => ({ role: message.role, content: message.content }))).toEqual([
      { role: "user", content: [{ type: "text", text: "First" }] },
      { role: "user", content: [{ type: "text", text: "Second" }] },
    ])
    expect(yield* s.messages).toHaveLength(2)
  })

  scenario("marks the initial instruction sync as baseline metadata", function* (s) {
    const instructionEvents: Event.Payload[] = []
    const unsubscribe = yield* s.bus.listen((event) =>
      Effect.sync(() => {
        if (event.type === "session.instructions.updated") instructionEvents.push(event)
      }),
    )
    yield* s.runPrompt("First")
    s.systemBaseline = "Changed context"
    yield* s.runPrompt("Second")
    yield* unsubscribe

    expect(instructionEvents).toHaveLength(2)
    expect(instructionEvents[0]?.metadata).toEqual({ instructions: { initial: true } })
    expect(instructionEvents[1]?.metadata).toBeUndefined()
  })

  scenario("retries the first request after system context becomes available", function* (s) {
    const messageID = SessionMessage.ID.create()
    s.systemUnavailable = true
    yield* s.session.prompt({
      id: messageID,
      sessionID,
      text: "First",
      resume: false,
    })

    const exit = yield* s.resume.pipe(Effect.exit)

    expect(Exit.isFailure(exit)).toBe(true)
    if (Exit.isFailure(exit)) expect(Cause.squash(exit.cause)).toBeInstanceOf(Instructions.InitializationBlocked)
    expect(s.requests).toHaveLength(0)
    expect(yield* SessionInbox.has(s.db, sessionID, "steer")).toBe(true)
    expect(
      yield* s.db.select().from(InstructionStateTable).where(eq(InstructionStateTable.session_id, sessionID)).get(),
    ).toBeUndefined()

    s.systemUnavailable = false
    yield* s.session.prompt({ id: messageID, sessionID, text: "First" })
    yield* s.session.wait(sessionID)

    expect(s.requests).toHaveLength(1)
    expect(messageRoles(s.requests[0])).toEqual(["user"])
  })

  scenario(
    "preserves instruction state and interrupts the source Location runner after a Session moves",
    function* (s) {
      yield* s.runPrompt("First")
      const instructionState = yield* s.db
        .select()
        .from(InstructionStateTable)
        .where(eq(InstructionStateTable.session_id, sessionID))
        .get()

      yield* s.bus.publish(SessionEvent.Moved, {
        sessionID,
        location: Location.Ref.make({ directory: AbsolutePath.make("/moved") }),
        projectID: Project.ID.global,
      })
      expect(
        yield* s.db.select().from(InstructionStateTable).where(eq(InstructionStateTable.session_id, sessionID)).get(),
      ).toEqual(instructionState)

      yield* s.admit("Second")
      const exit = yield* s.resume.pipe(Effect.exit)

      expect(Exit.isFailure(exit) && Cause.hasInterruptsOnly(exit.cause)).toBe(true)
      expect(s.requests).toHaveLength(1)
      expect(yield* SessionInbox.has(s.db, sessionID, "steer")).toBe(true)
    },
  )

  scenario("settles compaction and delivers a move while initial instructions are unavailable", function* (s) {
    const runner = yield* SessionRunner.Service
    s.systemUnavailable = true
    let reads = 0
    s.systemLoadHook = Effect.sync(() => {
      reads++
    })
    const compaction = yield* s.sessionInbox.admitCompaction({
      id: SessionMessage.ID.create(),
      sessionID,
      delivery: "queue",
    })
    yield* s.sessionInbox.admit({
      id: SessionMessage.ID.create(),
      sessionID,
      item: {
        type: "move",
        payload: {
          location: Location.Ref.make({ directory: AbsolutePath.make("/moved") }),
          projectID: Project.ID.global,
        },
        delivery: "queue",
      },
    })

    expect(yield* runner.drain({ sessionID })).toEqual(
      SessionRunner.DrainResult.Moved({ at: { _tag: "Fresh", forced: false } }),
    )

    // Compaction needs the model and instructions, so it reads them and fails; the move does not.
    expect(reads).toBe(1)
    expect(s.requests).toHaveLength(0)
    expect(yield* s.inbox).toEqual([])
    expect((yield* s.session.get(sessionID)).location.directory).toBe(AbsolutePath.make("/moved"))
    expect((yield* s.messages).find((message) => message.id === compaction.id)).toMatchObject({
      type: "compaction",
      status: "failed",
      error: { message: "Instruction initialization blocked by unavailable sources: test/context" },
    })
  })

  scenario("delivers a queued move atomically at the idle boundary", function* (s) {
    const inboxID = SessionMessage.ID.create()
    yield* s.sessionInbox.admit({
      id: inboxID,
      sessionID,
      item: {
        type: "move",
        payload: {
          location: Location.Ref.make({ directory: AbsolutePath.make("/moved") }),
          projectID: Project.ID.global,
        },
        delivery: "queue",
      },
    })

    yield* s.resume

    expect((yield* s.session.get(sessionID)).location.directory).toBe(AbsolutePath.make("/moved"))
    expect(yield* s.inbox).toEqual([])
    expect(s.requests).toEqual([])
    expect(s.closedTransports).toEqual([sessionID])
    expect(
      (yield* s.db
        .select({ type: EventTable.type })
        .from(EventTable)
        .where(eq(EventTable.aggregate_id, sessionID))
        .orderBy(desc(EventTable.seq))
        .limit(2)
        .all()).map((event) => event.type),
    ).toEqual([Bus.versionedType(SessionEvent.Moved.type, 1), Bus.versionedType(SessionEvent.InboxDelivered.type, 1)])
  })

  for (const delivery of ["steer", "queue"] as const) {
    scenario(`preserves a tool continuation and step allowance across chained moves (${delivery})`, function* (s) {
      const agents = yield* Agent.Service
      yield* agents.transform((editor) =>
        editor.update(Agent.ID.make("build"), (agent) => {
          agent.steps = 2
        }),
      )
      yield* s.admit("Echo before moving")
      yield* s.llm.push(
        TestLLM.toolCall("call-move", "echo", { text: "moving" }),
        TestLLM.text("Done", "text-after-move"),
      )
      const tools = yield* s.blockTools()
      const run = yield* s.resume.pipe(Effect.forkChild)
      yield* tools.started
      yield* Effect.forEach(["steer", delivery] as const, (delivery) =>
        s.sessionInbox.admit({
          id: SessionMessage.ID.create(),
          sessionID,
          item: {
            type: "move",
            payload: {
              location: Location.Ref.make({ directory: AbsolutePath.make("/project") }),
              projectID: Project.ID.global,
            },
            delivery,
          },
        }),
      )

      yield* tools.release
      yield* Fiber.join(run)

      expect(s.requests).toHaveLength(2)
      expect(messageRoles(s.requests[1])?.slice(0, 3)).toEqual(["user", "assistant", "tool"])
      expect(s.requests[0]?.toolChoice).toBeUndefined()
      expect(s.requests[1]?.toolChoice).toBeUndefined()
      expect(s.requests[1]?.messages.at(-1)).toMatchObject({
        role: "assistant",
        content: [{ type: "text", text: expect.stringContaining("last step") }],
      })
      expect(
        (yield* recordedEventTypes(sessionID)).filter(
          (type) => type === "session.step.started.1" || type === "session.moved.1",
        ),
      ).toEqual(["session.step.started.1", "session.moved.1", "session.moved.1", "session.step.started.1"])
      expect(yield* s.inbox).toEqual([])
    })
  }

  scenario("keeps queued input parked across a mid-turn move", function* (s) {
    yield* s.admit("Echo before moving")
    yield* s.llm.push(
      TestLLM.toolCall("call-move", "echo", { text: "moving" }),
      TestLLM.text("Done", "text-after-move"),
      TestLLM.text("Handled queue", "text-after-queue"),
    )
    const tools = yield* s.blockTools()
    const run = yield* s.resume.pipe(Effect.forkChild)
    yield* tools.started
    yield* s.session.prompt({ sessionID, text: "Queued for later", delivery: "queue", resume: false })
    yield* s.sessionInbox.admit({
      id: SessionMessage.ID.create(),
      sessionID,
      item: {
        type: "move",
        payload: {
          location: Location.Ref.make({ directory: AbsolutePath.make("/project") }),
          projectID: Project.ID.global,
        },
        delivery: "steer",
      },
    })

    yield* tools.release
    yield* Fiber.join(run)

    // The resumed turn absorbs steers only; queued input waits for the turn to end.
    expect(s.requests).toHaveLength(3)
    expect(userTexts(s.requests[1])).not.toContain("Queued for later")
    expect(userTexts(s.requests[2])).toContain("Queued for later")
  })

  scenario("runs a queued control on Location entry before a carried continuation", function* (s) {
    const runner = yield* SessionRunner.Service
    yield* s.admit("Echo before moving")
    yield* s.llm.push(
      TestLLM.toolCall("call-entry", "echo", { text: "moving" }),
      TestLLM.text("## Objective\n- Entry summary", "entry-summary"),
      TestLLM.text("Continued", "entry-continuation"),
    )
    const stream = yield* s.llm.gate()
    const run = yield* runner.drain({ sessionID }).pipe(Effect.forkChild)
    yield* stream.started
    const compaction = yield* s.sessionInbox.admitCompaction({
      id: SessionMessage.ID.create(),
      sessionID,
      delivery: "queue",
    })
    yield* s.sessionInbox.admit({
      id: SessionMessage.ID.create(),
      sessionID,
      item: {
        type: "move",
        payload: {
          location: Location.Ref.make({ directory: AbsolutePath.make("/project") }),
          projectID: Project.ID.global,
        },
        delivery: "steer",
      },
    })
    yield* stream.release
    const moved = yield* Fiber.join(run)

    expect(moved).toEqual(SessionRunner.DrainResult.Moved({ at: { _tag: "Continue", step: 2 } }))
    expect(s.requests).toHaveLength(1)
    expect(yield* SessionInbox.find(s.db, compaction.id)).toMatchObject({ id: compaction.id })
    if (moved._tag !== "Moved") throw new Error("Expected a Location handoff")

    // Location entry considers queued controls even when model work carries across the move.
    yield* runner.drain({ sessionID, at: moved.at })

    expect(s.requests).toHaveLength(3)
    expect(userTexts(s.requests[2])[0]).toContain("<summary>\n## Objective\n- Entry summary\n</summary>")
    expect(yield* s.inbox).toEqual([])
  })

  scenario(
    "restores installed native context with auto disabled and preserves it across fork and revert",
    function* (s) {
      const compaction = yield* SessionCompaction.Service
      yield* compaction.transform((editor) => editor.configure({ auto: false }))
      yield* s.runPrompt("Original request")
      s.systemBaseline = "Checkpoint instructions"
      yield* s.runPrompt("Before checkpoint")
      const replacement = [
        Message.assistant(CompactionPart.make({ provider: s.currentModel.provider, encrypted: "checkpoint" })),
      ]
      const native = { messages: JSON.parse(JSON.stringify(replacement)) }
      yield* s.bus.publish(SessionEvent.Compaction.Ended, {
        sessionID,
        reason: "manual",
        model: Model.Ref.make({
          id: Model.ID.make(s.currentModel.id),
          providerID: Provider.ID.make(s.currentModel.provider),
        }),
        text: "",
        native,
      })
      const checkpoint = (yield* s.messages).find((message) => message.type === "compaction")
      if (!checkpoint) throw new Error("Expected checkpoint")

      s.systemBaseline = "Newest instructions"
      const after = yield* s.runPrompt("After checkpoint")
      const continued = s.requests.at(-1)
      if (!continued) throw new Error("Expected continuation request")
      expect(continued.messages[0]).toEqual(replacement[0])
      expect(continued.system.map((part) => part.text)).toContain("Checkpoint instructions")
      expect(systemTexts(continued)).toEqual(["Newest instructions"])

      const forked = yield* s.session.fork({ sessionID, before: after.id })
      yield* s.session.prompt({ sessionID: forked.id, text: "Fork prompt", resume: false })
      yield* s.session.resume(forked.id)
      expect(s.requests.at(-1)?.messages[0]).toEqual(replacement[0])
      // The fork keeps the parent's baseline and the copied update, as the parent's request had them.
      expect(s.requests.at(-1)?.system.map((part) => part.text)).toContain("Checkpoint instructions")
      expect(s.requests.at(-1)?.messages.filter((message) => message.role === "system")).toEqual([
        Message.system("Newest instructions"),
      ])
      expect(
        (yield* s.session.messages({ sessionID: forked.id })).find((message) => message.type === "compaction"),
      ).toMatchObject({ native })

      const original = s.currentModel
      s.currentModel = languageModel({ ...original, id: "different-deployment" })
      yield* s.session.prompt({ sessionID: forked.id, text: "Switched fork", resume: false })
      yield* s.session.resume(forked.id)
      expect(s.requests.at(-1)?.messages[0]?.content).toEqual([TextPart.make("Original request")])
      expect(s.requests.at(-1)?.messages.filter((message) => message.role === "system")).toEqual([
        Message.system("Newest instructions"),
      ])
      s.currentModel = original

      yield* s.bus.publish(SessionEvent.RevertEvent.Committed, { sessionID, to: checkpoint.id })
      yield* s.runPrompt("After revert")
      expect(
        s.requests
          .at(-1)
          ?.messages.flatMap((message) => [...message.content])
          .some((part) => part.type === "compaction"),
      ).toBe(false)
      expect(s.requests.at(-1)?.messages[0]?.content).toEqual([TextPart.make("Original request")])
      expect(
        (yield* s.session.messages({ sessionID: forked.id })).find((message) => message.type === "compaction"),
      ).toMatchObject({ native })
    },
  )

  scenario(
    "seeds a fork with the parent's instructions at the boundary, so its prompt starts as the parent's did",
    function* (s) {
      yield* s.runPrompt("First")
      s.systemBaseline = "Changed context"
      const second = yield* s.runPrompt("Second")
      const parent = s.requests.at(-1)!
      s.systemBaseline = "Latest context"
      yield* s.runPrompt("Third")

      const forked = yield* s.session.fork({ sessionID, before: second.id })
      expect(
        yield* s.db.select().from(InstructionStateTable).where(eq(InstructionStateTable.session_id, forked.id)).get(),
      ).toMatchObject({
        initial_values: { "test/context": Instructions.hash("Initial context") },
        current_values: { "test/context": Instructions.hash("Changed context") },
      })
      yield* s.session.prompt({ sessionID: forked.id, text: "Forked", resume: false })
      yield* s.session.resume(forked.id)

      // Everything the parent's request had before its prompt, then the change since, then the fork's prompt. Copied
      // messages get new IDs, which providers never see.
      const request = s.requests.at(-1)!
      const sent = (messages: typeof request.messages) => messages.map((message) => [message.role, message.content])
      expect(request.system).toEqual(parent.system)
      expect(sent(request.messages.slice(0, parent.messages.length - 1))).toEqual(sent(parent.messages.slice(0, -1)))
      expect(sent(request.messages.slice(parent.messages.length - 1))).toEqual(
        sent([Message.system("Latest context"), Message.user("Forked")]),
      )

      const recorded = yield* s.db
        .select()
        .from(EventTable)
        .where(eq(EventTable.aggregate_id, forked.id))
        .orderBy(asc(EventTable.seq))
        .all()
      yield* s.bus.remove(forked.id)
      yield* s.db.delete(SessionTable).where(eq(SessionTable.id, forked.id)).run()
      yield* Effect.forEach(
        recorded.map((event) => ({
          id: event.id,
          created: event.created,
          aggregateID: event.aggregate_id,
          seq: event.seq,
          type: event.type,
          data: event.data,
        })),
        (event) => s.bus.replay(event),
        { discard: true },
      )
      expect(
        yield* s.db.select().from(InstructionStateTable).where(eq(InstructionStateTable.session_id, forked.id)).get(),
      ).toMatchObject({ current_values: { "test/context": Instructions.hash("Latest context") } })
    },
  )

  scenario("rebuilds the same fork instructions when its fork event is projected again", function* (s) {
    yield* s.runPrompt("First")
    s.systemBaseline = "Changed context"
    const second = yield* s.runPrompt("Second")
    s.systemBaseline = "Latest context"
    const third = yield* s.runPrompt("Third")

    const forked = yield* s.session.fork({ sessionID, before: second.id })
    const forkEvent = yield* s.db
      .select()
      .from(EventTable)
      .where(and(eq(EventTable.aggregate_id, forked.id), eq(EventTable.type, "session.forked.2")))
      .get()
    if (!forkEvent) return yield* Effect.die(new Error("Fork event not recorded"))
    const state = s.db.select().from(InstructionStateTable).where(eq(InstructionStateTable.session_id, forked.id)).get()
    const reproject = Effect.gen(function* () {
      yield* s.bus.remove(forked.id)
      yield* s.db.delete(SessionTable).where(eq(SessionTable.id, forked.id)).run()
      yield* s.bus.replay({
        id: forkEvent.id,
        created: forkEvent.created,
        aggregateID: forkEvent.aggregate_id,
        seq: forkEvent.seq,
        type: forkEvent.type,
        data: forkEvent.data,
      })
      return yield* state
    })
    const projected = yield* state

    // The parent's history through the boundary doesn't change when it moves on or reverts past the boundary.
    s.systemBaseline = "Even newer context"
    yield* s.runPrompt("Fourth")
    expect(yield* reproject).toEqual(projected)
    yield* s.bus.publish(SessionEvent.RevertEvent.Committed, { sessionID, to: third.id })
    expect(yield* reproject).toEqual(projected)

    // After the parent compacts, its baseline from before is gone, so the fork falls back to the values its event
    // recorded, with the copied notices hidden: consistent, just not the parent's cached prefix.
    yield* s.llm.push(TestLLM.text("## Objective\n- summary", "reproject-summary"))
    yield* s.session.compact({ sessionID })
    yield* s.resume
    expect(yield* reproject).toMatchObject({
      initial_values: { "test/context": Instructions.hash("Latest context") },
      current_values: { "test/context": Instructions.hash("Latest context") },
    })
    return undefined
  })

  scenario("starts a fork from before the parent's last compaction from the newest instructions", function* (s) {
    yield* s.runPrompt("First")
    s.systemBaseline = "Changed context"
    const second = yield* s.runPrompt("Second")
    yield* s.llm.push(TestLLM.text("## Objective\n- summary", "fork-compaction-summary"))
    yield* s.session.compact({ sessionID })
    yield* s.resume
    s.systemBaseline = "Latest context"
    yield* s.runPrompt("Third")

    // The parent's state at the boundary predates its epoch, so the fork takes the newest values and hides the copied
    // notices, which that baseline already covers.
    const forked = yield* s.session.fork({ sessionID, before: second.id })
    yield* s.session.prompt({ sessionID: forked.id, text: "Forked", resume: false })
    yield* s.session.resume(forked.id)
    expect(s.requests.at(-1)?.system.map((part) => part.text)).toEqual([defaultSystem, fakeIdentity, "Latest context"])
    expect(systemTexts(s.requests.at(-1)!)).toEqual([])
  })

  scenario("keeps nested forks self-contained", function* (s) {
    yield* s.runPrompt("First")
    s.systemBaseline = "Changed context"
    const second = yield* s.runPrompt("Second")

    const child = yield* s.session.fork({ sessionID, before: second.id })
    const inheritedFirst = (yield* s.session.messages({ sessionID: child.id })).find(
      (message) => message.type === "user" && message.text === "First",
    )
    if (!inheritedFirst) return yield* Effect.die(new Error("Nested fork boundary message not found"))
    const grandchild = yield* s.session.fork({
      sessionID: child.id,
      before: inheritedFirst.id,
    })

    expect(
      yield* s.db.select().from(InstructionStateTable).where(eq(InstructionStateTable.session_id, grandchild.id)).get(),
    ).toMatchObject({
      initial_values: { "test/context": Instructions.hash("Changed context") },
      current_values: { "test/context": Instructions.hash("Changed context") },
    })
    return undefined
  })

  scenario("re-establishes a fresh baseline when instruction state is missing", function* (s) {
    yield* s.runPrompt("First")
    yield* s.db.delete(InstructionStateTable).where(eq(InstructionStateTable.session_id, sessionID)).run()
    yield* s.admit("Second")
    s.requests.length = 0

    yield* s.resume

    expect(s.requests).toHaveLength(1)
    expect(s.requests[0]?.system.map((part) => part.text)).toEqual([defaultSystem, fakeIdentity, "Initial context"])
    expect(messageRoles(s.requests[0])).toEqual(["user", "user"])
    // The projected row is authoritative: a missing row admits a fresh baseline
    // instead of rebuilding from durable events.
    expect(
      yield* s.db
        .select({ data: EventTable.data })
        .from(EventTable)
        .where(eq(EventTable.type, "session.instructions.updated.2"))
        .all(),
    ).toHaveLength(2)
    expect(yield* s.db.select().from(InstructionStateTable).get()).toMatchObject({
      initial_values: { "test/context": Instructions.hash("Initial context") },
      current_values: { "test/context": Instructions.hash("Initial context") },
    })
  })

  scenario("keeps the initial instructions stable and derives a chronological update from values", function* (s) {
    yield* s.runPrompt("First")
    s.systemBaseline = "Changed context"
    yield* s.runPrompt("Second")

    for (const field of [
      "model",
      "maxTokens",
      "temperature",
      "topP",
      "topK",
      "frequencyPenalty",
      "presencePenalty",
      "seed",
      "stop",
      "native",
      "http",
      "toolChoice",
      "cache",
      "tools",
      "system",
    ] as const)
      expect(s.requests[1][field]).toEqual(s.requests[0][field])
    expect(s.requests[0].messages).toHaveLength(1)
    expect(s.requests[1].messages.slice(0, 1)).toEqual([...s.requests[0].messages])
    expect(s.requests.map((request) => request.system.map((part) => part.text))).toEqual([
      [defaultSystem, fakeIdentity, "Initial context"],
      [defaultSystem, fakeIdentity, "Initial context"],
    ])
    expect(messageRoles(s.requests[1])).toEqual(["user", "system", "user"])
    expect(s.requests[1]?.messages.at(1)?.content).toEqual([Expected.text("Changed context")])
    // The chronological update is a durable client-visible system message.
    const messages = yield* s.messages
    expect(messages).toHaveLength(3)
    expect(messages[1]).toMatchObject({ type: "system", text: "Changed context" })

    const updates = yield* s.db
      .select({ data: EventTable.data })
      .from(EventTable)
      .where(eq(EventTable.type, "session.instructions.updated.2"))
      .orderBy(asc(EventTable.seq))
      .all()
      .pipe(Effect.orDie)
    expect(updates).toHaveLength(2)
    expect(updates[0]?.data).toMatchObject({
      sessionID,
      delta: { "test/context": Instructions.hash("Initial context") },
    })
    expect(updates[1]?.data).toEqual({
      sessionID,
      delta: { "test/context": Instructions.hash("Changed context") },
      text: "Changed context",
    })
    yield* replaySessionProjection(sessionID)
    expect(yield* s.messages).toHaveLength(3)
  })

  scenario("keeps the system prompt stable across a committed revert", function* (s) {
    yield* s.runPrompt("First")
    s.systemBaseline = "Changed context"
    yield* s.runPrompt("Second")
    const third = yield* s.runPrompt("Third")
    const before = s.requests.at(-1)?.system.map((part) => part.text)
    expect(before).toEqual([defaultSystem, fakeIdentity, "Initial context"])

    yield* s.bus.publish(SessionEvent.RevertEvent.Committed, { sessionID, to: third.id })
    yield* s.runPrompt("Fourth")

    expect(s.requests.at(-1)?.system.map((part) => part.text)).toEqual(before)
  })

  scenario(
    "keeps the baseline when a committed revert removes an update, and narrates the change again",
    function* (s) {
      yield* s.runPrompt("First")
      s.systemBaseline = "Changed context"
      const second = yield* s.runPrompt("Second")
      s.systemBaseline = "Latest context"
      yield* s.runPrompt("Third")

      // The "Latest context" update is delivered with "Third", after the boundary.
      yield* s.bus.publish(SessionEvent.RevertEvent.Committed, { sessionID, to: second.id })
      yield* s.runPrompt("Fourth")

      // The baseline, and so the prompt cache, survive; the surviving update stands and the removed one is sent again.
      expect(s.requests.at(-1)?.system.map((part) => part.text)).toEqual([
        defaultSystem,
        fakeIdentity,
        "Initial context",
      ])
      expect(systemTexts(s.requests.at(-1)!)).toEqual(["Changed context", "Latest context"])
    },
  )

  scenario("keeps an update a revert left behind and narrates the source's removal again", function* (s) {
    s.systemRemoved = true
    yield* s.runPrompt("First")
    s.systemRemoved = false
    s.systemBaseline = "Entered mode"
    const second = yield* s.runPrompt("Second")
    s.systemRemoved = true
    yield* s.runPrompt("Third")

    // The removal is delivered with "Third"; the "Entered mode" update survives before "Second".
    yield* s.bus.publish(SessionEvent.RevertEvent.Committed, { sessionID, to: second.id })
    yield* s.runPrompt("Fourth")

    const last = s.requests.at(-1)!
    expect(systemTexts(last)).toEqual(["Entered mode", "System context source removed: test/context"])
    expect(userTexts(last)).toEqual(["First", "Fourth"])
    expect(last.system.map((part) => part.text).join("\n")).not.toContain("Entered mode")
  })

  describe("agent instructions", () => {
    const plan = Agent.ID.make("plan")
    const build = Agent.ID.make("build")
    const orchestrator = Agent.ID.make("orchestrator")
    const leftPlan =
      "You are no longer the Plan agent. Stop following the instructions you were given as the Plan agent. Keep following anything the user asked for."
    const enteredPlan = "You are the Plan agent. Follow these instructions while you are the Plan agent:\n\nPlan rules"

    const defineAgents = Effect.fnUntraced(function* (rules = "Plan rules") {
      const agent = yield* Agent.Service
      yield* agent.transform((editor) => {
        editor.update(plan, (item) => {
          item.name = Agent.Name.make("Plan")
          item.mode = "primary"
          item.instructions = rules
        })
        editor.update(orchestrator, (item) => {
          item.name = Agent.Name.make("Orchestrator")
          item.mode = "primary"
          item.instructions = "Orchestrator rules"
        })
      })
    })
    const select = (s: Scenario, agent: Agent.ID) => s.session.switchAgent({ sessionID, agent })
    const texts = (request: LLMRequest) =>
      request.messages.flatMap((message) =>
        message.content.flatMap((part) => (part.type === "text" ? [part.text] : [])),
      )
    const prompt = (request: LLMRequest | undefined) => request?.system.map((part) => part.text).join("\n") ?? ""

    scenario("puts a starting agent's instructions in the system prompt", function* (s) {
      yield* defineAgents()
      yield* select(s, plan)
      yield* s.runPrompt("First")

      expect(prompt(s.requests.at(-1))).toContain(enteredPlan)
      expect(systemTexts(s.requests.at(-1)!)).toEqual([])
    })

    scenario("adds instructions before the next prompt when switching in, keeping the system prompt", function* (s) {
      yield* defineAgents()
      yield* s.runPrompt("First")
      yield* select(s, plan)
      yield* s.runPrompt("Second")

      expect(s.requests[1]?.system).toEqual(s.requests[0]?.system)
      expect(prompt(s.requests[1])).not.toContain("Plan rules")
      expect(texts(s.requests[1]!)).toEqual(["First", enteredPlan, "Second"])
    })

    scenario("withdraws instructions when switching to an agent without any", function* (s) {
      yield* defineAgents()
      yield* select(s, plan)
      yield* s.runPrompt("First")
      yield* select(s, build)
      yield* s.runPrompt("Second")

      expect(s.requests[1]?.system).toEqual(s.requests[0]?.system)
      expect(systemTexts(s.requests[1]!)).toEqual([expect.stringContaining(leftPlan)])
      expect(messageRoles(s.requests[1])).toEqual(["user", "system", "user"])
    })

    scenario("sends nothing when switching away and back before the next step", function* (s) {
      yield* defineAgents()
      yield* select(s, plan)
      yield* s.runPrompt("First")
      yield* select(s, build)
      yield* select(s, plan)
      yield* s.runPrompt("Second")

      expect(systemTexts(s.requests[1]!)).toEqual([])
    })

    scenario("replaces one agent's instructions with another's in one update", function* (s) {
      yield* defineAgents()
      yield* select(s, plan)
      yield* s.runPrompt("First")
      yield* select(s, orchestrator)
      yield* s.runPrompt("Second")

      const updates = systemTexts(s.requests[1]!)
      expect(updates).toHaveLength(1)
      expect(updates[0]).toContain(leftPlan)
      expect(updates[0]).toContain("Orchestrator rules")
    })

    scenario("sends changed instructions when a plugin edits the selected agent", function* (s) {
      yield* defineAgents()
      yield* select(s, plan)
      yield* s.runPrompt("First")
      yield* defineAgents("New plan rules")
      yield* s.runPrompt("Second")

      expect(systemTexts(s.requests[1]!)).toEqual([
        "Your instructions as the Plan agent changed. These replace the previous ones:\n\nNew plan rules",
      ])
    })

    scenario("sends an agent's own selected and unselected texts exactly as written", function* (s) {
      const agent = yield* Agent.Service
      const define = (unselected: string) =>
        agent.transform((editor) =>
          editor.update(plan, (item) => {
            item.name = Agent.Name.make("Plan")
            item.mode = "primary"
            item.instructions = { selected: "Plan rules", unselected }
          }),
        )
      yield* define("Left Plan mode")
      yield* select(s, plan)
      yield* s.runPrompt("First")
      expect(prompt(s.requests[0])).toContain("Plan rules")
      expect(prompt(s.requests[0])).not.toContain("You are the Plan agent")

      // Editing only the unselected text sends nothing while the agent is still selected.
      yield* define("You have left Plan mode")
      yield* s.runPrompt("Second")
      expect(systemTexts(s.requests[1]!)).toEqual([])

      yield* select(s, build)
      yield* s.runPrompt("Third")
      expect(systemTexts(s.requests[2]!)).toEqual(["You have left Plan mode"])

      // After compaction on build, neither text is shown: unselected is only for the switch itself.
      yield* s.llm.push(TestLLM.text("## Objective\n- summary", "custom-summary"))
      yield* s.session.compact({ sessionID })
      yield* s.resume
      yield* s.runPrompt("Fourth")
      expect(prompt(s.requests.at(-1))).not.toContain("Plan rules")
      expect(prompt(s.requests.at(-1))).not.toContain("left Plan mode")
      expect(systemTexts(s.requests.at(-1)!)).toEqual([])
    })

    scenario("sends an agent's new selected text as written when a plugin edits it", function* (s) {
      const agent = yield* Agent.Service
      const define = (selected: string) =>
        agent.transform((editor) =>
          editor.update(plan, (item) => {
            item.name = Agent.Name.make("Plan")
            item.mode = "primary"
            item.instructions = { selected, unselected: "Left Plan mode" }
          }),
        )
      yield* define("Plan rules")
      yield* select(s, plan)
      yield* s.runPrompt("First")
      yield* define("New plan rules")
      yield* s.runPrompt("Second")
      expect(systemTexts(s.requests[1]!)).toEqual(["New plan rules"])
    })

    scenario("moves instructions into the system prompt at compaction", function* (s) {
      yield* defineAgents()
      yield* s.runPrompt("First")
      yield* select(s, plan)
      yield* s.runPrompt("Second")
      yield* s.llm.push(TestLLM.text("## Objective\n- summary", "agent-summary"))
      yield* s.session.compact({ sessionID })
      yield* s.resume
      yield* s.runPrompt("Third")

      expect(prompt(s.requests.at(-1))).toContain("Plan rules")
      expect(systemTexts(s.requests.at(-1)!)).toEqual([])
    })

    scenario("enters the agent again after reverting past the switch into it", function* (s) {
      yield* defineAgents()
      const first = yield* s.runPrompt("First")
      yield* select(s, plan)
      yield* s.runPrompt("Second")
      yield* s.bus.publish(SessionEvent.RevertEvent.Committed, { sessionID, to: first.id })
      yield* s.runPrompt("Third")

      // The baseline stays, and the switch is sent again.
      expect(prompt(s.requests.at(-1))).not.toContain("Plan rules")
      expect(texts(s.requests.at(-1)!)).toEqual([enteredPlan, "Third"])
    })

    scenario("leaves the agent again after reverting between entering and leaving it", function* (s) {
      yield* defineAgents()
      yield* s.runPrompt("First")
      yield* select(s, plan)
      const second = yield* s.runPrompt("Second")
      yield* select(s, build)
      yield* s.runPrompt("Third")
      yield* s.bus.publish(SessionEvent.RevertEvent.Committed, { sessionID, to: second.id })
      yield* s.runPrompt("Fourth")

      // Entering the agent came before "Second" and survives; leaving it is sent again.
      expect(prompt(s.requests.at(-1))).not.toContain("Plan rules")
      expect(texts(s.requests.at(-1)!)).toEqual(["First", enteredPlan, leftPlan, "Fourth"])
    })

    scenario("does not tell the model it left an agent that is still selected", function* (s) {
      const agent = yield* Agent.Service
      // Another source, such as config, still defines the agent once the one that adds its instructions is gone.
      yield* agent.transform((editor) =>
        editor.update(plan, (item) => {
          item.name = Agent.Name.make("Plan")
          item.mode = "primary"
        }),
      )
      const rules = yield* agent.transform((editor) =>
        editor.update(plan, (item) => {
          item.instructions = "Plan rules"
        }),
      )
      yield* select(s, plan)
      yield* s.runPrompt("First")
      yield* rules.dispose
      yield* s.runPrompt("Second")

      expect(texts(s.requests[1]!).join("\n")).not.toContain(leftPlan)
      expect(systemTexts(s.requests[1]!)).toEqual([])

      // Once the instructions are back, they are sent again.
      yield* agent.transform((editor) =>
        editor.update(plan, (item) => {
          item.instructions = "Plan rules"
        }),
      )
      yield* s.runPrompt("Third")
      expect(systemTexts(s.requests[2]!)).toEqual([enteredPlan])
    })
  })

  scenario("uses the selected model family prompt when the agent does not override it", function* (s) {
    s.currentModel = languageModel({
      id: "gpt-5",
      provider: "openai",
      api: ChatCompletions.with({ baseURL: "https://api.openai.com/v1", metadataKey: "openai" }),
    })
    yield* s.admit("First")

    yield* s.llm.push(TestLLM.text("Done", "text-provider-prompt"))
    yield* s.resume

    expect(s.requests.at(-1)?.system.map((part) => part.text)).toEqual([
      expect.stringContaining("# Delegation"),
      gptIdentity,
      "Initial context",
    ])
  })

  scenario("uses the selected model family prompt when the agent system override is empty", function* (s) {
    s.currentModel = languageModel({
      id: "gpt-5",
      provider: "openai",
      api: ChatCompletions.with({ baseURL: "https://api.openai.com/v1", metadataKey: "openai" }),
    })
    const agent = yield* Agent.Service
    yield* agent.transform((editor) =>
      editor.update(Agent.ID.make("build"), (agent) => {
        agent.system = ""
        agent.mode = "primary"
      }),
    )
    yield* s.admit("First")

    yield* s.llm.push(TestLLM.text("Done", "text-empty-agent-system"))
    yield* s.resume

    expect(s.requests.at(-1)?.system.map((part) => part.text)).toEqual([
      expect.stringContaining("# Delegation"),
      gptIdentity,
      "Initial context",
    ])
  })

  scenario("includes the effective default agent system before durable context", function* (s) {
    const agent = yield* Agent.Service
    yield* agent.transform((editor) =>
      editor.update(Agent.ID.make("build"), (agent) => {
        agent.system = "Build agent instructions"
        agent.mode = "primary"
      }),
    )
    yield* s.admit("First")

    yield* s.llm.push(TestLLM.text("Done", "text-build"))
    yield* s.resume

    expect(s.requests.at(-1)?.system.map((part) => part.text)).toEqual([
      "Build agent instructions",
      fakeIdentity,
      "Initial context",
    ])
  })

  scenario("uses the configured default agent system for omitted-agent sessions", function* (s) {
    const agent = yield* Agent.Service
    yield* agent.transform((editor) => {
      editor.update(Agent.ID.make("build"), (agent) => {
        agent.system = "Build agent instructions"
        agent.mode = "primary"
      })
      editor.update(Agent.ID.make("reviewer"), (agent) => {
        agent.system = "Reviewer instructions"
        agent.mode = "primary"
      })
      editor.default(Agent.ID.make("reviewer"))
    })
    yield* s.admit("First")

    yield* s.llm.push(TestLLM.text("Done", "text-reviewer"))
    yield* s.resume

    expect(s.requests.at(-1)?.system.map((part) => part.text)).toEqual([
      "Reviewer instructions",
      fakeIdentity,
      "Initial context",
    ])
    expect((yield* s.messages)[0]).toMatchObject({ type: "assistant", agent: "reviewer" })
  })

  scenario("uses an explicitly selected non-build agent system", function* (s) {
    const agent = yield* Agent.Service
    yield* agent.transform((editor) =>
      editor.update(Agent.ID.make("reviewer"), (agent) => {
        agent.system = "Reviewer instructions"
        agent.mode = "primary"
      }),
    )
    yield* s.db
      .update(SessionTable)
      .set({ agent: Agent.ID.make("reviewer") })
      .where(eq(SessionTable.id, sessionID))
      .run()
      .pipe(Effect.orDie)
    yield* s.admit("First")

    yield* s.llm.push(TestLLM.text("Done", "text-selected"))
    yield* s.resume

    expect(s.requests.at(-1)?.system.map((part) => part.text)).toEqual([
      "Reviewer instructions",
      fakeIdentity,
      "Initial context",
    ])
    expect((yield* s.messages)[0]).toMatchObject({ type: "assistant", agent: "reviewer" })
  })

  scenario("fails before the model request when the selected agent is unavailable", function* (s) {
    yield* s.db
      .update(SessionTable)
      .set({ agent: Agent.ID.make("explore") })
      .where(eq(SessionTable.id, sessionID))
      .run()
      .pipe(Effect.orDie)
    yield* s.session.prompt({ sessionID, text: "Inspect files", resume: false })

    s.requests.length = 0
    yield* s.llm.push([])
    const failure = yield* s.resume.pipe(Effect.flip)

    expect(failure).toMatchObject({
      _tag: "Session.AgentNotFoundError",
      sessionID,
      agent: "explore",
    })
    expect(s.requests).toHaveLength(0)
  })

  scenario("updates selected-agent skill instructions after an agent switch", function* (s) {
    const agents = yield* Agent.Service
    yield* agents.transform((editor) =>
      editor.update(Agent.ID.make("reviewer"), (agent) => {
        agent.mode = "primary"
      }),
    )
    s.skillBaselines.set(Agent.ID.make("build"), "Build skills")
    yield* s.runPrompt("First")
    s.skillBaselines.set(Agent.ID.make("reviewer"), "Reviewer skills")
    yield* s.bus.publish(SessionEvent.AgentSelected, {
      sessionID,
      agent: Agent.ID.make("reviewer"),
    })
    yield* s.runPrompt("Second")

    expect(s.requests.map((request) => request.system.map((part) => part.text))).toEqual([
      [defaultSystem, fakeIdentity, "Build skills\n\nInitial context"],
      [defaultSystem, fakeIdentity, "Build skills\n\nInitial context"],
    ])
    expect(systemTexts(s.requests[1])).toContainEqual(expect.stringContaining("Reviewer skills"))
  })

  scenario("keeps the sampled agent when selection changes during observation", function* (s) {
    s.skillBaselines.set(Agent.ID.make("build"), "Build skills")
    s.skillBaselines.set(Agent.ID.make("reviewer"), "Reviewer skills")
    let switched = false
    s.systemLoadHook = Effect.suspend(() => {
      if (switched) return Effect.void
      switched = true
      return s.bus
        .publish(SessionEvent.AgentSelected, {
          sessionID,
          agent: Agent.ID.make("reviewer"),
        })
        .pipe(Effect.asVoid)
    })
    yield* s.runPrompt("First")

    expect(s.requests.map((request) => request.system.map((part) => part.text))).toEqual([
      [defaultSystem, fakeIdentity, "Build skills\n\nInitial context"],
    ])
  })

  scenario("keeps the sampled model when selection changes during model resolution", function* (s) {
    let switched = false
    s.modelResolveHook = Effect.suspend(() => {
      if (switched) return Effect.void
      switched = true
      return s.bus
        .publish(SessionEvent.ModelSelected, {
          sessionID,
          model: { id: ID.make("replacement"), providerID: Provider.ID.make("fake") },
        })
        .pipe(Effect.asVoid)
    })
    yield* s.runPrompt("First")
    expect(s.requests.map((request) => request.model)).toEqual([model])
    expect(s.requests.map((request) => request.system.map((part) => part.text))).toEqual([
      [defaultSystem, fakeIdentity, "Initial context"],
    ])
  })

  scenario("admits removed context as a chronological System message", function* (s) {
    yield* s.runPrompt("First")
    s.systemRemoved = true
    yield* s.runPrompt("Second")

    expect(messageRoles(s.requests[1])).toEqual(["user", "system", "user"])
    expect(s.requests[1]?.messages.at(1)?.content).toEqual([
      Expected.text("System context source removed: test/context"),
    ])
    expect(yield* s.messages).toHaveLength(3)
  })

  scenario("renders API context entries through add, change, and removal", function* (s) {
    const contextEntries = yield* InstructionEntry.Service
    yield* contextEntries.put({ sessionID, key: "deploy-target", value: "production" })
    yield* s.runPrompt("First")

    // String values render verbatim inside the initial tagged block.
    expect(s.requests[0]?.system.map((part) => part.text)).toEqual([
      defaultSystem,
      fakeIdentity,
      ["Initial context", "", '<context key="deploy-target">', "production", "</context>"].join("\n"),
    ])
    // Each source stays keyed, so a provider can leave out what its own harness already supplies.
    // `testLLM` strips the empty Code Mode notice from the text only.
    expect(s.requests[0]?.system.at(-1)?.metadata?.experimental).toEqual({
      instructions: [
        expect.objectContaining({ key: "core/codemode" }),
        { key: "test/context", text: "Initial context" },
        { key: "api/deploy-target", text: '<context key="deploy-target">\nproduction\n</context>' },
      ],
    })

    // Non-string JSON pretty-prints; the change narrates as a System update.
    yield* contextEntries.put({ sessionID, key: "deploy-target", value: { region: "us-east-1" } })
    yield* s.runPrompt("Second")

    expect(messageRoles(s.requests[1])).toEqual(["user", "system", "user"])
    expect(s.requests[1]?.messages.at(1)?.content).toEqual([
      Expected.text(
        [
          'The context under "deploy-target" changed and supersedes the previous value:',
          '<context key="deploy-target">',
          "{",
          '  "region": "us-east-1"',
          "}",
          "</context>",
        ].join("\n"),
      ),
    ])
    expect(yield* contextEntries.list(sessionID)).toEqual([{ key: "deploy-target", value: { region: "us-east-1" } }])

    // Deleting the row announces removal through the stored removal text.
    yield* contextEntries.remove({ sessionID, key: "deploy-target" })
    yield* s.runPrompt("Third")

    expect(messageRoles(s.requests[2])).toEqual(["user", "system", "user", "system", "user"])
    expect(s.requests[2]?.messages.at(-2)?.content).toEqual([
      Expected.text('The context under "deploy-target" no longer applies. Disregard it.'),
    ])
    expect(yield* contextEntries.list(sessionID)).toEqual([])
  })

  scenario("retains JSON null API entries as values", function* (s) {
    const entries = yield* InstructionEntry.Service
    yield* entries.put({ sessionID, key: "nullable", value: "present" })
    yield* s.runPrompt("First")

    yield* entries.put({ sessionID, key: "nullable", value: null })
    yield* s.runPrompt("Second")

    expect(s.requests[1]?.messages.at(1)?.content).toEqual([
      Expected.text(
        [
          'The context under "nullable" changed and supersedes the previous value:',
          '<context key="nullable">',
          "null",
          "</context>",
        ].join("\n"),
      ),
    ])
    expect(yield* entries.list(sessionID)).toEqual([{ key: "nullable", value: null }])
  })

  scenario("accepts API instruction entries up to 256 KiB", function* () {
    const entries = yield* InstructionEntry.Service
    const value = "x".repeat(InstructionEntry.MaxValueBytes - 2)

    yield* entries.put({ sessionID, key: "large", value })

    expect(yield* entries.list(sessionID)).toEqual([{ key: "large", value }])
  })

  scenario("rejects API instruction entries larger than 256 KiB", function* () {
    const entries = yield* InstructionEntry.Service

    const exit = yield* entries
      .put({ sessionID, key: "oversized", value: "x".repeat(InstructionEntry.MaxValueBytes) })
      .pipe(Effect.exit)

    expect(Exit.isFailure(exit)).toBe(true)
    if (Exit.isFailure(exit)) expect(Cause.squash(exit.cause)).toBeInstanceOf(InstructionEntry.ValueTooLargeError)
    expect(yield* entries.list(sessionID)).toEqual([])
  })

  scenario("keeps initial instructions and chronological updates after a model switch", function* (s) {
    yield* s.runPrompt("First")
    s.systemBaseline = "Changed context"
    yield* s.runPrompt("Second")
    yield* s.bus.publish(SessionEvent.ModelSelected, {
      sessionID,
      model: { id: ID.make("replacement"), providerID: Provider.ID.make("fake") },
    })
    s.systemBaseline = "Replacement context"
    yield* s.runPrompt("Third")

    expect(s.requests.map((request) => request.system.map((part) => part.text))).toEqual([
      [defaultSystem, fakeIdentity, "Initial context"],
      [defaultSystem, fakeIdentity, "Initial context"],
      [defaultSystem, replacementIdentity, "Initial context"],
    ])
    expect(messageRoles(s.requests[1])).toEqual(["user", "system", "user"])
    expect(s.requests[2]?.messages.filter((message) => message.role === "system")).toHaveLength(2)
    expect((yield* s.context).map((message) => message.type)).toEqual([
      "user",
      "system",
      "user",
      "model-switched",
      "system",
      "user",
    ])
    yield* replaySessionProjection(sessionID)
    expect(yield* s.messages).toHaveLength(6)
    yield* s.runPrompt("Fourth")
  })

  scenario("records a same-model effort switch as a cache-preserving effort update", function* (s) {
    s.currentModel = languageModel({
      id: "claude-opus-5",
      provider: "anthropic",
      api: Messages.with({ baseURL: "https://api.anthropic.com/v1", metadataKey: "anthropic" }),
    })
    const model = { id: ID.make("claude-opus-5"), providerID: Provider.ID.make("anthropic") }
    yield* s.bus.publish(SessionEvent.ModelSelected, {
      sessionID,
      model: { ...model, variant: Model.VariantID.make("high") },
    })
    yield* s.llm.push(TestLLM.text("Earlier answer", "text-effort-high"))
    yield* s.runPrompt("First")
    yield* s.bus.publish(SessionEvent.ModelSelected, {
      sessionID,
      model: { ...model, variant: Model.VariantID.make("low") },
    })
    s.currentModel = languageModel({ ...s.currentModel, options: { native: { effort: "low" } } })
    yield* s.llm.push(TestLLM.text("Later answer", "text-effort-low"))
    yield* s.runPrompt("Second")

    expect(messageRoles(s.requests[1])).toEqual(["user", "assistant", "system", "user"])
    expect(s.requests[1]?.messages[2]).toEqual(Message.effort({ effort: "low", previous: "high" }))

    const compiled = yield* compileRequest(s.requests[1]!)
    expect(compiled.body).toMatchObject({
      output_config: { effort: "high" },
      messages: [
        { role: "user" },
        { role: "assistant" },
        { role: "system", content: [], output_config: { effort: "low" } },
        { role: "user" },
      ],
    })
  })

  scenario("preserves instruction values while a source is temporarily unavailable", function* (s) {
    yield* s.runPrompt("First")
    yield* s.bus.publish(SessionEvent.ModelSelected, {
      sessionID,
      model: { id: ID.make("replacement"), providerID: Provider.ID.make("fake") },
    })
    s.systemUnavailable = true
    yield* s.runPrompt("Second")
    s.systemUnavailable = false
    s.systemBaseline = "Replacement context"
    yield* s.runPrompt("Third")

    expect(s.requests.map((request) => request.system.map((part) => part.text))).toEqual([
      [defaultSystem, fakeIdentity, "Initial context"],
      [defaultSystem, replacementIdentity, "Initial context"],
      [defaultSystem, replacementIdentity, "Initial context"],
    ])
  })

  scenario("narrates only the Code Mode tools that change, through compaction and fork", function* (s) {
    const registry = yield* Tool.Service
    const register = (name: string, count: number, from = 0) =>
      Effect.gen(function* () {
        const scope = yield* Scope.make()
        const tools = Object.fromEntries(
          Array.from({ length: count }, (_, offset) => [
            `${name}_${from + offset}`,
            {
              name: `${name}_${from + offset}`,
              description: `${name} tool ${from + offset}`,
              input: Schema.Struct({ id: Schema.String }),
              output: Schema.String,
              execute: () => Effect.succeed({ output: "ok" }),
            } satisfies ToolInfo,
          ]),
        )
        yield* transformTools(registry, tools, { namespace: name }).pipe(Scope.provide(scope))
        return scope
      })
    const catalogOf = (request: LLMRequest | undefined) =>
      request?.system.map((part) => part.text).find((text) => text.includes("# Code Mode")) ?? ""
    const updates = (request: LLMRequest | undefined) =>
      request ? systemTexts(request).filter((text) => text.startsWith("Code Mode catalog updated")) : []
    yield* register("alpha", 12)
    yield* s.runPrompt("First")
    expect(catalogOf(s.requests.at(-1))).toContain("\n- alpha\n")

    const beta = yield* register("beta", 1)
    yield* s.runPrompt("Second")
    expect(updates(s.requests.at(-1))).toEqual([
      "Code Mode catalog updated.\n\nAdded or updated namespaces (replaces any earlier entry):\n- beta",
    ])
    // The next step rebuilds the same catalog and has nothing to say.
    yield* s.runPrompt("Again")
    expect(updates(s.requests.at(-1))).toHaveLength(1)

    yield* Scope.close(beta, Exit.void)
    yield* s.runPrompt("Third")
    expect(updates(s.requests.at(-1)).at(-1)).toBe(
      "Code Mode catalog updated.\n\nNamespaces no longer available (do not call): `beta`.",
    )

    // A tool the catalog doesn't list changes nothing the model sees.
    yield* register("alpha", 1, 12)
    yield* s.runPrompt("Fourth")
    expect(updates(s.requests.at(-1))).toHaveLength(2)

    // Compaction restates the current catalog as the new baseline and has no update to send.
    yield* s.llm.push(TestLLM.text("## Objective\n- summary", "catalog-summary"))
    yield* s.session.compact({ sessionID })
    yield* s.resume
    const latest = yield* s.runPrompt("Fifth")
    expect(catalogOf(s.requests.at(-1))).toContain("\n- alpha\n")
    expect(catalogOf(s.requests.at(-1))).not.toContain("- beta")
    expect(updates(s.requests.at(-1))).toEqual([])

    // A fork starts from the same catalog and has nothing to narrate.
    const forked = yield* s.session.fork({ sessionID, before: latest.id })
    yield* s.session.prompt({ sessionID: forked.id, text: "Forked", resume: false })
    yield* s.session.resume(forked.id)
    expect(catalogOf(s.requests.at(-1))).toContain("\n- alpha\n")
    expect(updates(s.requests.at(-1))).toEqual([])
  })

  scenario("moves the epoch at compaction and narrates later changes", function* (s) {
    yield* s.runPrompt("First")
    s.systemBaseline = "Changed before compaction"
    yield* s.llm.push(TestLLM.text("## Objective\n- summary", "epoch-summary"))
    yield* s.session.compact({ sessionID })
    yield* s.resume
    expect(systemTexts(s.requests[1])).toEqual([])
    expect((yield* s.context).some((message) => message.type === "system")).toBe(false)
    s.systemBaseline = "Replacement context"
    yield* s.runPrompt("Second")

    expect(s.requests.map((request) => request.system.map((part) => part.text))).toEqual([
      [defaultSystem, fakeIdentity, "Initial context"],
      [defaultSystem, fakeIdentity, "Initial context"],
      [defaultSystem, fakeIdentity, "Initial context"],
    ])
    expect(messageRoles(s.requests[2])).toEqual(["user", "system", "user"])
    expect(s.requests[2]?.messages.at(1)?.content).toEqual([Expected.text("Replacement context")])
    yield* replaySessionProjection(sessionID)
    const latest = yield* s.runPrompt("Third")
    expect(systemTexts(s.requests[3])).toEqual(["Replacement context"])
    const fork = yield* s.session.fork({ sessionID, before: latest.id })
    expect(
      (yield* s.session.context(fork.id)).flatMap((message) => (message.type === "system" ? [message.text] : [])),
    ).toEqual(["Replacement context"])
  })

  describe("model switch compaction", () => {
    const summary = "## Objective\n- Finish earlier work"
    const followup = { sessionID, text: "Next task", delivery: "queue" as const }
    const rejected = () => TestLLM.failAfter(providerRejected({ message: "Summary unavailable" }))
    const answer = (tokens: number, signal: "read" | "write" | "none" = "read", text = "Earlier answer") =>
      TestLLM.complete(
        {
          reason: "stop",
          usage: {
            inputTokens: tokens,
            nonCachedInputTokens: signal === "none" ? tokens : 0,
            cacheReadInputTokens: signal === "read" ? tokens : 0,
            cacheWriteInputTokens: signal === "write" ? tokens : 0,
            native:
              signal === "write"
                ? { openai: { input_tokens_details: { cache_write_tokens_details: { ttl_30m_tokens: tokens } } } }
                : undefined,
          },
        },
        StreamEvent.textStart({ id: "earlier" }),
        StreamEvent.textDelta({ id: "earlier", text }),
        StreamEvent.textEnd({ id: "earlier" }),
      )
    const switchModel = Effect.fnUntraced(function* (
      s: Scenario,
      tokens = 170_000,
      signal: "read" | "write" | "none" = "read",
    ) {
      s.experimental = new ConfigExperimental.Info({ model_switch_compaction: true })
      const compaction = yield* SessionCompaction.Service
      yield* compaction.transform((editor) => editor.configure({ background: false }))
      yield* s.llm.push(answer(tokens, signal))
      yield* s.runPrompt("Earlier task")
      yield* s.bus.publish(SessionEvent.ModelSelected, {
        sessionID,
        model: { id: ID.make("replacement"), providerID: Provider.ID.make("fake") },
      })
      s.requests.length = 0
    })

    scenario("sends directly below the destination threshold even above 25k tokens", function* (s) {
      yield* switchModel(s, 120_000)
      yield* s.runPrompt(followup.text)
      expect(s.requests.map((request) => request.model)).toEqual([replacementModel])
      expect(userTexts(s.requests[0])).toEqual(["Earlier task", followup.text])
    })

    scenario("keeps full history when only the previous model reached its threshold", function* (s) {
      s.currentModel = smallWindowModel
      yield* switchModel(s, 55_000)
      expect(s.requests).toHaveLength(0)
      yield* s.runPrompt(followup.text)
      expect(s.requests.map((request) => request.model)).toEqual([replacementModel])
      expect(userTexts(s.requests[0])).toEqual(["Earlier task", followup.text])
    })

    for (const [signal, minutes, warm] of [
      ["none", 0, false],
      ["read", 4, true],
      ["read", 4.75, false],
      ["read", 5, false],
      ["write", 20, true],
      ["write", 30, false],
    ] as const) {
      scenario(`chooses the summary writer after ${minutes} minutes with cache signal: ${signal}`, function* (s) {
        s.currentModel = largeOutputModel
        yield* switchModel(s, 170_000, signal)
        yield* TestClock.adjust(minutes * 60_000)
        yield* s.llm.push(TestLLM.text(summary, "summary"), TestLLM.text("Done", "reply"))
        yield* s.runPrompt(followup.text)
        expect(s.requests.map((request) => request.model)).toEqual([
          warm ? largeOutputModel : replacementModel,
          replacementModel,
        ])
        expect(userTexts(s.requests[0])).not.toContain(followup.text)
        expect(userTexts(s.requests[1])).toEqual([expect.stringContaining(summary), followup.text])
      })
    }

    scenario("keeps the prompt pending if cold destination compaction fails", function* (s) {
      yield* switchModel(s, 170_000, "none")
      yield* s.llm.push(rejected())
      yield* s.runPrompt(followup.text).pipe(Effect.flip)
      expect(s.requests.map((request) => request.model)).toEqual([replacementModel])
      expect(yield* s.inbox).toMatchObject([{ payload: { text: followup.text } }])
    })

    scenario("uses the destination when the previous credential changed", function* (s) {
      s.credentialID = Credential.ID.make("cred_first")
      yield* switchModel(s)
      s.credentialID = Credential.ID.make("cred_second")
      yield* s.llm.push(TestLLM.text(summary, "summary"), TestLLM.text("Done", "reply"))
      yield* s.runPrompt(followup.text)
      expect(s.requests.map((request) => request.model)).toEqual([replacementModel, replacementModel])
    })

    scenario("uses the previous model's background summary before delivering the new prompt", function* (s) {
      s.experimental = new ConfigExperimental.Info({ model_switch_compaction: true })
      yield* s.llm.push(
        TestLLM.textWithUsage("Earlier answer", "earlier", 170_000),
        TestLLM.text(summary, "summary"),
        TestLLM.text("Done", "reply"),
      )
      yield* s.runPrompt("Earlier task")
      yield* s.llm.wait(2)
      yield* s.bus.publish(SessionEvent.ModelSelected, {
        sessionID,
        model: { id: ID.make("replacement"), providerID: Provider.ID.make("fake") },
      })
      yield* s.runPrompt(followup.text)
      expect(s.requests.map((request) => request.model)).toEqual([model, model, replacementModel])
      expect(userTexts(s.requests[2])).toEqual([expect.stringContaining(summary), followup.text])
      expect(userTexts(s.requests[2])[0]).toContain("Earlier answer")
      expect((yield* s.messages).find((item) => item.type === "compaction")).toMatchObject({ model: { id: model.id } })
    })

    scenario("a failed destination request does not hide the last warm model", function* (s) {
      s.currentModel = largeOutputModel
      yield* switchModel(s)
      const compaction = yield* SessionCompaction.Service
      yield* compaction.transform((editor) => editor.configure({ auto: false }))
      yield* s.llm.push(rejected())
      yield* s.runPrompt("Failed request").pipe(Effect.flip)
      yield* compaction.transform((editor) => editor.configure({ auto: true }))
      yield* s.llm.push(TestLLM.text(summary, "summary"), TestLLM.text("Done", "reply"))
      yield* s.runPrompt(followup.text)
      expect(s.requests.map((request) => request.model)).toEqual([replacementModel, largeOutputModel, replacementModel])
      expect(userTexts(s.requests[2])).toEqual([expect.stringContaining(summary), followup.text])
    })

    scenario("checks the background summary's retained text against the smaller destination", function* (s) {
      s.experimental = new ConfigExperimental.Info({ model_switch_compaction: true })
      s.currentModel = smallWindowModel
      yield* s.bus.publish(SessionEvent.ModelSelected, {
        sessionID,
        model: { id: ID.make("replacement"), providerID: Provider.ID.make("fake") },
      })
      yield* s.llm.push(
        answer(170_000, "read", "Long response ".repeat(8_000)),
        TestLLM.text("## Objective\n- Background", "background"),
        TestLLM.text(summary, "summary"),
        TestLLM.text("Done", "reply"),
      )
      yield* s.runPrompt("Earlier task")
      yield* s.llm.wait(2)
      yield* s.bus.publish(SessionEvent.ModelSelected, {
        sessionID,
        model: { id: ID.make(smallWindowModel.id), providerID: Provider.ID.make("fake") },
      })
      yield* s.runPrompt(followup.text)
      expect(s.requests.map((request) => request.model)).toEqual([
        replacementModel,
        replacementModel,
        replacementModel,
        smallWindowModel,
      ])
      expect(userTexts(s.requests[3])).toEqual([expect.stringContaining(summary), followup.text])
    })

    scenario("counts raw history when a same-provider switch cannot replay a native checkpoint", function* (s) {
      const compaction = yield* SessionCompaction.Service
      yield* compaction.transform((editor) => editor.configure({ background: false }))
      yield* s.llm.push(TestLLM.text("Earlier work ".repeat(70_000), "long"))
      yield* s.runPrompt("Original task")
      const window = Message.assistant(CompactionPart.make({ provider: model.provider, encrypted: "checkpoint" }))
      yield* s.bus.publish(SessionEvent.Compaction.Ended, {
        sessionID,
        reason: "manual",
        model: Model.Ref.make({ id: ID.make(model.id), providerID: Provider.ID.make(model.provider) }),
        text: "",
        native: { messages: JSON.parse(JSON.stringify([window])) },
      })
      yield* switchModel(s, 20_000)
      yield* s.llm.push(TestLLM.text(summary, "summary"), TestLLM.text("Done", "reply"))
      yield* s.runPrompt(followup.text)
      expect(s.requests.map((request) => request.model)).toEqual([model, replacementModel])
      expect(s.requests[0].messages[0]).toEqual(window)
      expect(userTexts(s.requests[1])).toEqual([expect.stringContaining(summary), followup.text])
    })

    scenario("keeps input pending until the destination is available", function* (s) {
      yield* switchModel(s)
      s.selectionError = new SessionRunnerModel.ModelUnavailableError({
        providerID: Provider.ID.make("fake"),
        modelID: ID.make("replacement"),
      })
      s.modelResolveHook = Effect.fail(s.selectionError)
      const item = yield* s.admit(followup.text)
      expect(yield* Effect.exit(s.resume)).toMatchObject({ _tag: "Failure" })
      expect(yield* s.inbox).toMatchObject([{ id: item.id }])
      expect(s.requests).toHaveLength(0)
      s.selectionError = undefined
      s.modelResolveHook = Effect.void
      yield* s.llm.push(TestLLM.text(summary, "summary"), TestLLM.text("Done", "reply"))
      yield* s.resume
      expect(s.requests.map((request) => request.model)).toEqual([model, replacementModel])
      expect(userTexts(s.requests[1])).toEqual([expect.stringContaining(summary), followup.text])
    })

    scenario("compacts before a background notice starts the new model", function* (s) {
      s.currentModel = largeOutputModel
      yield* switchModel(s)
      yield* s.llm.push(TestLLM.text(summary, "summary"), TestLLM.text("Done", "reply"))
      yield* s.session.synthetic({ sessionID, text: "Command finished", resume: false })
      yield* s.resume
      expect(s.requests.map((request) => request.model)).toEqual([largeOutputModel, replacementModel])
      expect(userTexts(s.requests[0])).not.toContain("Command finished")
      expect(userTexts(s.requests[1])).toEqual([expect.stringContaining(summary), "Command finished"])
    })

    scenario("preserves steer order across a failed compaction", function* (s) {
      yield* switchModel(s)
      yield* s.llm.push(rejected(), rejected())
      yield* s.runPrompt("First prompt").pipe(Effect.flip)
      yield* s.llm.push(TestLLM.text(summary, "summary"), TestLLM.text("Done", "reply"))
      yield* s.runPrompt("Second prompt")
      expect(userTexts(s.requests[3])).toEqual([expect.stringContaining(summary), "First prompt", "Second prompt"])
    })

    scenario("counts cache reads across providers", function* (s) {
      s.currentModel = openai().model("replacement-provider")
      yield* switchModel(s)
      yield* s.llm.push(TestLLM.text(summary, "summary"), TestLLM.text("Done", "reply"))
      yield* s.runPrompt(followup.text)
      expect(s.requests.map((request) => request.model)).toEqual([s.currentModel, replacementModel])
      expect(userTexts(s.requests[1])).toEqual([expect.stringContaining(summary), followup.text])
    })

    scenario("respects the configured destination buffer", function* (s) {
      s.currentModel = largeOutputModel
      yield* switchModel(s)
      const compaction = yield* SessionCompaction.Service
      yield* compaction.transform((editor) => editor.configure({ buffer: "10%" }))
      yield* s.runPrompt(followup.text)
      expect(s.requests.map((request) => request.model)).toEqual([replacementModel])
    })

    scenario("leaves ordinary post-delivery compaction alone with the switch setting off", function* (s) {
      yield* switchModel(s)
      s.experimental = new ConfigExperimental.Info({ model_switch_compaction: false })
      yield* s.llm.push(TestLLM.text(summary, "summary"), TestLLM.text("Done", "reply"))
      yield* s.runPrompt(followup.text)
      expect(s.requests.map((request) => request.model)).toEqual([replacementModel, replacementModel])
      expect(userTexts(s.requests[0])).toContain(followup.text)
    })

    scenario("skips the switch check with automatic compaction off", function* (s) {
      yield* switchModel(s)
      const compaction = yield* SessionCompaction.Service
      yield* compaction.transform((editor) => editor.configure({ auto: false }))
      yield* s.runPrompt(followup.text)
      expect(s.requests.map((request) => request.model)).toEqual([replacementModel])
      expect(userTexts(s.requests[0])).toEqual(["Earlier task", followup.text])
    })

    for (const fallback of [false, true]) {
      scenario(`summarizes once with the ${fallback ? "fallback" : "previous"} model before delivery`, function* (s) {
        yield* switchModel(s)
        if (fallback) yield* s.llm.push(rejected())
        yield* s.llm.push(TestLLM.text(summary, "summary"), TestLLM.text("Done", "reply"))
        const item = yield* s.session.prompt({ ...followup, resume: false })
        yield* s.session.prompt({ sessionID, id: item.id, text: "Ignored retry", resume: false })
        yield* s.resume
        yield* s.session.prompt({ ...followup, id: item.id })
        yield* s.session.wait(sessionID)

        const writer = fallback ? replacementModel : model
        expect(s.requests.map((request) => request.model)).toEqual(
          fallback ? [model, replacementModel, replacementModel] : [model, replacementModel],
        )
        for (const request of s.requests.slice(0, -1)) {
          expect(userTexts(request)).toContain("Earlier task")
          expect(userTexts(request).join("\n")).not.toContain(followup.text)
        }
        expect(userTexts(s.requests[s.requests.length - 1])).toEqual([expect.stringContaining(summary), followup.text])
        expect((yield* s.messages).filter((message) => message.type === "compaction")).toMatchObject([
          { status: "completed", model: { id: writer.id }, summary },
        ])
        const events = yield* recordedEventTypes(sessionID)
        expect(
          events.filter((type) => type === "session.inbox.delivered.1" || type === "session.compaction.ended.1"),
        ).toEqual(["session.inbox.delivered.1", "session.compaction.ended.1", "session.inbox.delivered.1"])
        expect(yield* s.inbox).toEqual([])
      })
    }

    scenario("falls back when the previous model is no longer available", function* (s) {
      yield* switchModel(s)
      // The destination resolves first, then the previous model is requested for compaction only.
      s.modelResolveHook = Effect.sync(() => {
        s.modelResolveHook = Effect.suspend(() => {
          s.modelResolveHook = Effect.void
          return Effect.fail(
            new SessionRunnerModel.ModelUnavailableError({
              providerID: Provider.ID.make("fake"),
              modelID: ID.make(model.id),
            }),
          )
        })
      })
      yield* s.llm.push(TestLLM.text(summary, "summary"), TestLLM.text("Done", "reply"))
      yield* s.session.prompt(followup)
      yield* s.session.wait(sessionID)
      expect(s.requests.map((request) => request.model)).toEqual([replacementModel, replacementModel])
      expect(userTexts(s.requests[1])).toEqual([expect.stringContaining(summary), followup.text])
    })

    scenario("a variant-only change uses ordinary automatic compaction", function* (s) {
      yield* switchModel(s)
      yield* s.bus.publish(SessionEvent.ModelSelected, {
        sessionID,
        model: {
          id: ID.make(model.id),
          providerID: Provider.ID.make(model.provider),
          variant: Model.VariantID.make("high"),
        },
      })
      yield* s.llm.push(TestLLM.text(summary, "summary"), TestLLM.text("Done", "reply"))
      yield* s.runPrompt(followup.text)
      expect(userTexts(s.requests[0])).toContain(followup.text)
    })

    scenario("only the original model receives its native checkpoint", function* (s) {
      yield* s.runPrompt("Original request")
      const window = Message.assistant(CompactionPart.make({ provider: model.provider, encrypted: "checkpoint" }))
      yield* s.bus.publish(SessionEvent.Compaction.Ended, {
        sessionID,
        reason: "manual",
        model: Model.Ref.make({ id: ID.make(model.id), providerID: Provider.ID.make(model.provider) }),
        text: "",
        native: { messages: JSON.parse(JSON.stringify([window])) },
      })
      yield* switchModel(s)
      yield* s.llm.push(rejected(), TestLLM.text(summary, "summary"), TestLLM.text("Done", "reply"))
      yield* s.session.prompt(followup)
      yield* s.session.wait(sessionID)
      expect(s.requests[0].messages[0]).toEqual(window)
      expect(userTexts(s.requests[1])).toContain("Original request")
      expect(userTexts(s.requests[2])).toEqual([expect.stringContaining(summary), followup.text])
    })

    scenario("cancelling the pending prompt aborts its summary and leaves no checkpoint", function* (s) {
      yield* switchModel(s)
      yield* s.llm.push(TestLLM.text(summary, "summary"))
      const gate = yield* s.llm.gate()
      const prompt = yield* s.session.prompt(followup)
      yield* gate.started
      yield* s.session.cancelInbox({ sessionID, inboxID: prompt.id })
      yield* s.session.wait(sessionID)
      yield* gate.release
      expect(s.requests.map((request) => request.model)).toEqual([model])
      expect(yield* s.inbox).toEqual([])
      expect((yield* s.messages).filter((message) => message.type === "compaction")).toMatchObject([
        { status: "failed", error: { type: "compaction.interrupted" } },
      ])
    })

    scenario("keeps steers admitted during preparation outside the checkpoint", function* (s) {
      yield* switchModel(s)
      yield* s.admit("First steer")
      s.systemLoadHook = Effect.gen(function* () {
        s.systemLoadHook = Effect.void
        yield* s.session.prompt({ ...followup, delivery: "steer", resume: false }).pipe(Effect.orDie)
      })
      yield* s.llm.push(TestLLM.text(summary, "summary"), TestLLM.text("Done", "reply"))
      yield* s.resume
      expect(s.requests.map((request) => request.model)).toEqual([model, replacementModel])
      expect(userTexts(s.requests[1])).toEqual([expect.stringContaining(summary), "First steer", followup.text])
    })

    scenario("reuses the last compaction when there has been no new work", function* (s) {
      yield* switchModel(s)
      yield* s.llm.push(TestLLM.text(summary, "summary"), TestLLM.text("Done", "reply"))
      yield* s.session.compact({ sessionID })
      yield* s.resume
      yield* s.session.prompt(followup)
      yield* s.session.wait(sessionID)
      expect(s.requests).toHaveLength(2)
      expect(userTexts(s.requests[1])).toEqual([expect.stringContaining(summary), followup.text])
    })

    scenario("keeps a steered retry pending until compaction succeeds", function* (s) {
      yield* switchModel(s)
      yield* s.llm.push(rejected(), rejected())
      const item = yield* s.session.prompt({ ...followup, resume: false })
      yield* s.session.steerInbox({ sessionID, inboxID: item.id })
      yield* s.session.wait(sessionID)
      expect(yield* s.inbox).toMatchObject([{ id: item.id, delivery: "steer", payload: { text: followup.text } }])
      yield* s.llm.push(TestLLM.text(summary, "summary"), TestLLM.text("Done", "reply"))
      yield* s.resume
      expect(yield* s.inbox).toEqual([])
      expect(s.requests).toHaveLength(4)
      expect(userTexts(s.requests[3])).toEqual([expect.stringContaining(summary), followup.text])
    })

    for (const outcome of ["failed", "interrupted"]) {
      scenario(`keeps the prompt pending when summarization is ${outcome}`, function* (s) {
        yield* switchModel(s)
        yield* s.llm.push(rejected(), rejected())
        const gate = outcome === "interrupted" ? yield* s.llm.gate() : undefined
        const item = yield* s.session.prompt(followup)
        if (gate) {
          yield* gate.started
          yield* s.session.interrupt(sessionID)
          yield* gate.release
        }
        yield* s.session.wait(sessionID)

        expect(s.requests.map((request) => request.model)).toEqual(gate ? [model] : [model, replacementModel])
        for (const request of s.requests) expect(userTexts(request).join("\n")).not.toContain(followup.text)
        expect(yield* s.inbox).toMatchObject([{ id: item.id, type: "user", payload: { text: followup.text } }])
        expect((yield* s.messages).some((message) => message.id === item.id)).toBeFalse()
      })
    }
  })

  for (const order of ["before", "between", "after"] as const) {
    scenario(`prioritizes manual compaction admitted ${order} two steers at the safe boundary`, function* (s) {
      s.currentModel = recoveryModel
      yield* s.llm.push(
        TestLLM.text("Active complete", "active"),
        TestLLM.text("## Objective\n- Active work checkpoint", "summary"),
        TestLLM.text("Steers complete", "steers"),
      )
      yield* s.admit("Active work")
      const active = yield* s.resumePaused
      const compactID = SessionMessage.ID.create()
      if (order === "before") yield* s.session.compact({ sessionID, id: compactID })
      const first = yield* s.admit("STEER_A")
      if (order === "between") yield* s.session.compact({ sessionID, id: compactID })
      const second = yield* s.admit("STEER_B")
      if (order === "after") yield* s.session.compact({ sessionID, id: compactID })
      expect((yield* s.session.compact({ sessionID })).id).toBe(compactID)

      expect(s.requests).toHaveLength(1)
      expect(yield* s.inbox).toHaveLength(3)
      expect((yield* s.messages).some((message) => message.type === "compaction")).toBe(false)
      yield* active.finish

      expect(userTexts(s.requests[1]).at(-1)).toContain("Summarize only what the user and the assistant said and did")
      expect(s.requests).toHaveLength(3)
      expect(userTexts(s.requests[1])).not.toContain("STEER_A")
      expect(userTexts(s.requests[1])).not.toContain("STEER_B")
      expect(userTexts(s.requests[2]).slice(-2)).toEqual(["STEER_A", "STEER_B"])
      expect(yield* s.inbox).toEqual([])
      expect((yield* s.messages).filter((message) => message.id === compactID)).toMatchObject([
        { type: "compaction", status: "completed" },
      ])
      expect((yield* s.context).filter((message) => message.type === "user").map((message) => message.id)).toEqual([
        first.id,
        second.id,
      ])
      // An advisory drain must not redeliver either steer or rerun compaction.
      const runner = yield* SessionRunner.Service
      yield* runner.drain({ sessionID })
      expect(s.requests).toHaveLength(3)
    })
  }

  scenario("waits for active tools before prioritizing compaction over pending steers", function* (s) {
    yield* s.llm.push(
      TestLLM.toolCall("call-active", "echo", { text: "active" }),
      TestLLM.text("## Objective\n- Tool work checkpoint", "summary"),
      TestLLM.text("Steers complete", "steers"),
    )
    yield* s.admit("Active work")
    const tools = yield* s.blockTools()
    const run = yield* s.resume.pipe(Effect.forkChild)
    yield* tools.started
    yield* s.admit("STEER_A")
    yield* s.admit("STEER_B")
    const compact = yield* s.session.compact({ sessionID })
    expect(s.requests).toHaveLength(1)
    expect((yield* s.messages).some((message) => message.id === compact.id)).toBe(false)
    yield* tools.release
    yield* Fiber.join(run)

    expect(s.requests).toHaveLength(3)
    expect(userTexts(s.requests[1]).at(-1)).toContain("Summarize only what the user and the assistant said and did")
    expect(s.requests[1].messages.some((message) => message.role === "tool")).toBe(true)
    expect(userTexts(s.requests[2]).slice(-2)).toEqual(["STEER_A", "STEER_B"])
    expect(yield* s.inbox).toEqual([])
  })

  scenario("rechecks compaction admitted during boundary context preparation", function* (s) {
    yield* s.runPrompt("Earlier work")
    yield* s.admit("STEER_A")
    yield* s.admit("STEER_B")
    const preparing = yield* Deferred.make<void>()
    const release = yield* Deferred.make<void>()
    s.systemLoadHook = Deferred.succeed(preparing, undefined).pipe(Effect.andThen(Deferred.await(release)))
    yield* s.llm.push(
      TestLLM.text("## Objective\n- Earlier work checkpoint", "summary"),
      TestLLM.text("Steers complete", "steers"),
    )
    const run = yield* s.resume.pipe(Effect.forkChild)
    yield* Deferred.await(preparing)
    yield* s.session.compact({ sessionID })
    yield* Deferred.succeed(release, undefined)
    yield* Fiber.join(run)
    expect(s.requests).toHaveLength(3)
    expect(userTexts(s.requests[1]).at(-1)).toContain("Summarize only what the user and the assistant said and did")
    expect(userTexts(s.requests[2]).slice(-2)).toEqual(["STEER_A", "STEER_B"])
    expect(yield* s.inbox).toEqual([])
  })

  scenario("runs the step hook again, not as the first step, when a compaction takes over the boundary", function* (s) {
    const hooks = yield* PluginHooks.Service
    yield* s.runPrompt("Earlier work")
    yield* s.admit("STEER_A")
    const firsts: boolean[] = []
    yield* hooks.register("session", "experimental.step", (event) => Effect.sync(() => firsts.push(event.first)))
    const preparing = yield* Deferred.make<void>()
    const release = yield* Deferred.make<void>()
    s.systemLoadHook = Deferred.succeed(preparing, undefined).pipe(Effect.andThen(Deferred.await(release)))
    yield* s.llm.push(
      TestLLM.text("## Objective\n- Earlier work checkpoint", "summary"),
      TestLLM.text("Steer complete", "steer"),
    )
    const run = yield* s.resume.pipe(Effect.forkChild)
    yield* Deferred.await(preparing)
    yield* s.session.compact({ sessionID })
    yield* Deferred.succeed(release, undefined)
    yield* Fiber.join(run)

    expect(s.requests).toHaveLength(3)
    expect(firsts).toEqual([true, false])
  })

  for (const outcome of ["cancelled", "failed"] as const) {
    scenario(`preserves both earlier steers when prioritized compaction is ${outcome}`, function* (s) {
      yield* s.llm.push(TestLLM.text("Active complete", "active"))
      yield* s.admit("Active work")
      const active = yield* s.resumePaused
      const first = yield* s.admit("STEER_A")
      const second = yield* s.admit("STEER_B")
      const compact = yield* s.session.compact({ sessionID })
      if (outcome === "cancelled") yield* s.session.cancelInbox({ sessionID, inboxID: compact.id })
      if (outcome === "failed")
        yield* s.llm.push(TestLLM.failAfter(providerRejected({ message: "summary unavailable" })))
      yield* s.llm.push(TestLLM.text("Steers complete", "steers"))
      yield* active.finish

      expect(s.requests).toHaveLength(outcome === "cancelled" ? 2 : 3)
      if (outcome === "failed") {
        expect(userTexts(s.requests[1]).at(-1)).toContain("Summarize only what the user and the assistant said and did")
        expect((yield* s.messages).find((message) => message.id === compact.id)).toMatchObject({
          status: "failed",
          error: { type: "provider.invalid-request", message: "summary unavailable" },
        })
      }
      if (outcome === "cancelled") expect((yield* s.messages).some((message) => message.id === compact.id)).toBe(false)
      expect(userTexts(s.requests[s.requests.length - 1]).slice(-2)).toEqual(["STEER_A", "STEER_B"])
      expect(
        (yield* s.context)
          .filter((message) => message.id === first.id || message.id === second.id)
          .map((message) => message.id),
      ).toEqual([first.id, second.id])
      expect(yield* s.inbox).toEqual([])
    })
  }

  scenario("keeps steers durable across interrupted priority compaction and replay", function* (s) {
    yield* s.runPrompt("Earlier work")
    const first = yield* s.admit("STEER_A")
    const second = yield* s.admit("STEER_B")
    yield* s.llm.push(TestLLM.text("## Objective\n- Interrupted checkpoint", "summary"))
    const summary = yield* s.llm.gate()
    const compact = yield* s.session.compact({ sessionID })
    yield* summary.started
    expect(userTexts(s.requests[1]).at(-1)).toContain("Summarize only what the user and the assistant said and did")
    expect((yield* s.inbox).map((item) => item.id)).toEqual([first.id, second.id])
    yield* s.session.interrupt(sessionID)
    yield* s.session.wait(sessionID)
    yield* summary.release
    expect((yield* s.messages).find((message) => message.id === compact.id)).toMatchObject({ status: "failed" })
    yield* replaySessionProjection(sessionID)
    expect((yield* s.inbox).map((item) => item.id)).toEqual([first.id, second.id])

    yield* s.llm.push(TestLLM.text("Recovered steers", "steers"))
    yield* s.resume
    expect(s.requests).toHaveLength(3)
    expect(userTexts(s.requests[2]).slice(-2)).toEqual(["STEER_A", "STEER_B"])
    expect(yield* s.inbox).toEqual([])
  })

  scenario("does not pull compaction across an earlier move", function* (s) {
    yield* s.admit("STEER_A")
    yield* s.sessionInbox.admit({
      id: SessionMessage.ID.create(),
      sessionID,
      item: {
        type: "move",
        payload: {
          location: Location.Ref.make({ directory: AbsolutePath.make("/project") }),
          projectID: Project.ID.global,
        },
        delivery: "steer",
      },
    })
    yield* s.admit("STEER_B")
    yield* s.sessionInbox.admitCompaction({ id: SessionMessage.ID.create(), sessionID, delivery: "steer" })
    yield* s.llm.push(
      TestLLM.text("First steer complete", "first"),
      TestLLM.text("## Objective\n- Source work checkpoint", "summary"),
      TestLLM.text("Second steer complete", "second"),
    )
    yield* s.resume
    expect(s.requests).toHaveLength(3)
    expect(userTexts(s.requests[0])).toEqual(["STEER_A"])
    expect(userTexts(s.requests[1]).at(-1)).toContain("Summarize only what the user and the assistant said and did")
    expect(userTexts(s.requests[2]).at(-1)).toBe("STEER_B")
    expect(
      (yield* recordedEventTypes(sessionID)).filter(
        (type) => type === "session.moved.1" || type === "session.compaction.started.1",
      ),
    ).toEqual(["session.moved.1", "session.compaction.started.1"])
  })

  scenario("runs steers before queued compaction and later queued input", function* (s) {
    s.currentModel = recoveryModel
    yield* s.llm.push(
      TestLLM.toolCall("call-active", "echo", { text: "active" }),
      TestLLM.text("Steer complete", "text-steer"),
      [StreamEvent.textDelta({ id: "summary", text: "## Objective\n- durable summary" })],
      TestLLM.text("Queue complete", "text-queue"),
    )
    yield* s.admit("Active work")
    const active = yield* s.resumePaused

    const first = yield* s.session.compact({ sessionID, delivery: "queue" })
    expect(yield* SessionInbox.find(s.db, first.id)).toMatchObject({
      id: first.id,
    })
    expect((yield* s.messages).find((message) => message.id === first.id)).toBeUndefined()

    yield* s.admit("Steer after compaction")
    yield* s.session.synthetic({ sessionID, text: "Completion after compaction", resume: false })
    yield* s.session.prompt({
      sessionID,
      text: "Queue after compaction",
      delivery: "queue",
      resume: false,
    })
    expect(yield* SessionInbox.has(s.db, sessionID, "steer")).toBe(true)

    yield* active.finish

    expect(s.requests).toHaveLength(4)
    expect(userTexts(s.requests[1])).toContain("Steer after compaction")
    expect(userTexts(s.requests[1])).toContain("Completion after compaction")
    expect(userTexts(s.requests[3])).toContain("Queue after compaction")
    expect(yield* SessionInbox.find(s.db, first.id)).toBeUndefined()
    expect((yield* s.messages).find((message) => message.id === first.id)).toMatchObject({
      type: "compaction",
      status: "completed",
      summary: "## Objective\n- durable summary",
    })
  })

  scenario("releases queued prompts when durable compaction fails", function* (s) {
    s.currentModel = recoveryModel
    yield* s.llm.push(
      TestLLM.text("Active complete", "text-active-failure"),
      [],
      [],
      TestLLM.text("Continued", "text-after-failure"),
    )
    yield* s.admit("Active work")
    const active = yield* s.resumePaused

    const compaction = yield* s.session.compact({ sessionID })
    yield* s.session.prompt({
      sessionID,
      text: "Continue after failure",
      delivery: "queue",
      resume: false,
    })
    yield* active.finish

    expect(s.requests).toHaveLength(4)
    expect(userTexts(s.requests[3])).toContain("Continue after failure")
    expect(yield* SessionInbox.find(s.db, compaction.id)).toBeUndefined()
    expect((yield* s.messages).find((message) => message.id === compaction.id)).toMatchObject({
      type: "compaction",
      status: "failed",
    })
    expect(
      (yield* recordedEventTypes(sessionID)).filter(
        (type) => type === Bus.versionedType(SessionEvent.Compaction.Failed.type, 1),
      ),
    ).toHaveLength(1)
  })

  scenario("explains when manual compaction has no history", function* (s) {
    const compaction = yield* s.session.compact({ sessionID })

    yield* s.resume

    expect(yield* SessionInbox.find(s.db, compaction.id)).toBeUndefined()
    expect((yield* s.messages).find((message) => message.id === compaction.id)).toMatchObject({
      type: "compaction",
      status: "failed",
      reason: "manual",
      error: { type: "compaction.unavailable", message: "Nothing to compact yet" },
    })
    expect(
      (yield* recordedEventTypes(sessionID)).filter(
        (type) => type === Bus.versionedType(SessionEvent.Compaction.Failed.type, 1),
      ),
    ).toHaveLength(1)
  })

  scenario("delivers steered manual compaction when the model has no context limit", function* (s) {
    s.currentModel = unknownContextModel
    yield* s.llm.push(TestLLM.text("Earlier answer", "text-manual-unknown-history"))
    yield* s.runPrompt("Earlier question")

    s.requests.length = 0
    yield* s.llm.push(TestLLM.text("## Objective\n- Manual summary", "text-manual-unknown-summary"))
    const compaction = yield* s.session.compact({ sessionID, delivery: "steer" })
    yield* s.resume

    expect(s.requests).toHaveLength(1)
    expect(userTexts(s.requests[0])[0]).toContain("Earlier question")
    expect((yield* s.messages).find((message) => message.id === compaction.id)).toMatchObject({
      type: "compaction",
      status: "completed",
      summary: "## Objective\n- Manual summary",
    })
  })

  scenario("runs manual compaction at the next step boundary before queued prompts", function* (s) {
    s.currentModel = recoveryModel
    yield* s.llm.push(
      TestLLM.text("Active complete", "text-active-steer-compact"),
      [StreamEvent.textDelta({ id: "summary", text: "## Objective\n- durable summary" })],
      TestLLM.text("Queue complete", "text-queue-after-compact"),
    )
    yield* s.admit("Active work")
    const active = yield* s.resumePaused

    const compaction = yield* s.session.compact({ sessionID })
    yield* s.session.prompt({ sessionID, text: "Queued prompt", delivery: "queue", resume: false })
    yield* active.finish

    // Steer-delivered compaction runs at the boundary after the active step, ahead of
    // the queued prompt, and consuming it does not trigger an input-free model call.
    expect(s.requests).toHaveLength(3)
    expect(userTexts(s.requests[2])).toContain("Queued prompt")
    expect(yield* SessionInbox.find(s.db, compaction.id)).toBeUndefined()
    expect((yield* s.messages).find((message) => message.id === compaction.id)).toMatchObject({
      type: "compaction",
      status: "completed",
      summary: "## Objective\n- durable summary",
    })
  })

  scenario("runs manual compaction before the continuation of an active tool turn", function* (s) {
    s.currentModel = recoveryModel
    yield* s.llm.push(
      TestLLM.toolCall("call-active", "echo", { text: "active" }),
      [StreamEvent.textDelta({ id: "summary", text: "## Objective\n- durable summary" })],
      TestLLM.text("Continued", "text-continued-after-compact"),
    )
    yield* s.admit("Active work")
    const active = yield* s.resumePaused

    const compaction = yield* s.session.compact({ sessionID })
    yield* active.finish

    // The compaction summary is requested before the tool turn's continuation step.
    expect(s.requests).toHaveLength(3)
    expect((yield* s.messages).find((message) => message.id === compaction.id)).toMatchObject({
      type: "compaction",
      status: "completed",
      summary: "## Objective\n- durable summary",
    })
  })

  scenario("preserves provider errors from manual compaction", function* (s) {
    yield* s.llm.push(TestLLM.text("Earlier answer", "text-manual-provider-history"))
    yield* s.runPrompt("Earlier question")

    yield* s.llm.push(TestLLM.failAfter(providerRejected({ message: "summary unavailable" })))
    const compaction = yield* s.session.compact({ sessionID })
    yield* s.resume

    expect((yield* s.messages).find((message) => message.id === compaction.id)).toMatchObject({
      type: "compaction",
      status: "failed",
      error: { type: "provider.invalid-request", message: "summary unavailable" },
    })
  })

  for (const model of [
    languageModel({
      id: "gpt-5",
      provider: "openai",
      api: ChatCompletions.with({ baseURL: "https://api.openai.com/v1" }),
    }),
    openai({ apiKey: "test" }).model("gpt-5"),
    languageModel({
      id: "claude-sonnet-4-6",
      provider: "anthropic",
      api: Messages.with({ baseURL: "https://api.anthropic.com/v1" }),
    }),
  ]) {
    for (const reason of ["manual", "auto"] as const) {
      scenario(`preserves the session request prefix during ${reason} compaction (${model.api.name})`, function* (s) {
        const agents = yield* Agent.Service
        const hooks = yield* PluginHooks.Service
        const compaction = yield* SessionCompaction.Service
        // The idle step past the threshold would start a background summary, which keeps the next prompt verbatim
        // instead of summarizing it; this covers the summary written when compaction is due.
        yield* compaction.transform((editor) => editor.configure({ background: false }))
        const agentID = Agent.ID.make("reviewer")
        const variant = Model.VariantID.make("test-variant")
        s.currentModel = model
        yield* agents.transform((editor) =>
          editor.update(agentID, (agent) => {
            agent.system = "Review the project carefully."
          }),
        )
        yield* s.bus.publish(SessionEvent.AgentSelected, { sessionID, agent: agentID })
        yield* s.bus.publish(SessionEvent.ModelSelected, {
          sessionID,
          model: { id: ID.make(s.currentModel.id), providerID: Provider.ID.make(s.currentModel.provider), variant },
        })
        const requestAgents: Agent.ID[] = []
        const hook = (event: SessionHooks["context"]) =>
          Effect.sync(() => {
            expect(event.agent).toBe(agentID)
            expect(event.model.variant).toBe(variant)
            event.system.push(SystemPart.make("Hook-provided instructions"))
            event.tools.echo.description = "Hook-provided tool description"
            event.options.maxTokens = 4_000
          })
        yield* hooks.register("session", "context", hook)
        yield* hooks.register("session", "compaction", hook)
        yield* hooks.register("session", "model.request", (event) =>
          Effect.sync(() => {
            requestAgents.push(event.agent)
          }),
        )
        yield* s.llm.push(
          TestLLM.toolCall("call-prefix", "echo", { text: "x".repeat(4_000) }),
          TestLLM.textWithUsage("Earlier answer", "prefix-answer", 185_000),
          TestLLM.complete(
            {
              reason: "stop",
              native: { [s.currentModel.provider]: { responseId: "summary" } },
            },
            StreamEvent.textDelta({ id: "prefix-summary", text: "## Objective\n- Checkpoint summary" }),
          ),
        )
        yield* s.runPrompt("Review these changes")
        if (reason === "manual") {
          yield* s.session.compact({ sessionID })
          yield* s.resume
        }
        if (reason === "auto") {
          yield* s.llm.push(TestLLM.text("Continued", "prefix-continued"))
          yield* s.runPrompt("Retained recent request")
        }

        const normal = s.requests[1]
        const compact = s.requests[2]
        expect(compact.messages.slice(0, normal.messages.length)).toEqual([...normal.messages])
        expect(compact.messages.at(-1)).toMatchObject({
          role: "user",
          content: [{ type: "text", text: SessionCompaction.buildPrompt(false) }],
        })
        expect(userTexts(compact).includes("Retained recent request")).toBe(reason === "auto")
        for (const field of [
          "model",
          "system",
          "tools",
          "maxTokens",
          "temperature",
          "topP",
          "topK",
          "frequencyPenalty",
          "presencePenalty",
          "seed",
          "stop",
          "native",
          "toolChoice",
          "cache",
          "affinity",
          "http",
        ] as const)
          expect(compact[field]).toEqual(normal[field])
        expect(compact.toolChoice).toBeUndefined()
        expect(compact.system.map((part) => part.text)).toContain("Review the project carefully.")
        expect(requestAgents[2]).toBe(agentID)
        expect(s.executions).toEqual(["x".repeat(4_000)])
        const stored = (yield* s.messages).find((message) => message.type === "compaction")
        expect(stored).toMatchObject({ model: { id: s.currentModel.id, providerID: s.currentModel.provider, variant } })
        // The summary call's provider metadata is never replayed, so it is not stored.
        expect(stored).not.toHaveProperty("native")

        // Compare wire content without the cache breakpoints that move to the new final message.
        const before = yield* compileRequest({ ...normal, cache: "none" })
        const after = yield* compileRequest({ ...compact, cache: "none" })
        const key = model.api.name === "responses" ? "input" : "messages"
        const input = Schema.decodeUnknownSync(Schema.Array(Schema.Unknown))
        const prefix = input(before.body[key])
        expect(input(after.body[key]).slice(0, prefix.length)).toEqual([...prefix])
        expect(after.body).toMatchObject(
          Object.fromEntries(Object.entries(before.body).filter(([name]) => name !== key)),
        )
      })
    }
  }

  for (const response of ["tools", "reasoning", "invalid text"] as const) {
    for (const summary of [true, false]) {
      scenario(
        `compaction ${summary ? "recovers" : "stops"} after one template reminder for ${response}`,
        function* (s) {
          yield* s.llm.push(TestLLM.text("Earlier answer", "summary-history"))
          yield* s.runPrompt("Earlier question")
          s.requests.length = 0
          const invalid =
            response === "tools"
              ? TestLLM.toolCall("call-summary", "echo", { text: "must not execute" })
              : response === "reasoning"
                ? TestLLM.stop(
                    StreamEvent.reasoningDelta({ id: "summary-reasoning", text: "## Objective\n- Not a summary" }),
                  )
                : TestLLM.text("Let me search the codebase. I will fill in ## Objective later.", "invalid-summary")
          yield* s.llm.push(
            invalid.map((event) =>
              event.type === "finish"
                ? { ...event, native: { openai: { responseId: "rejected-summary-state" } } }
                : event,
            ),
            summary
              ? [StreamEvent.textDelta({ id: "summary-recovered", text: "### Active\n- Recovered summary" })]
              : invalid,
          )
          const compact = yield* s.session.compact({ sessionID })
          yield* s.resume

          expect(s.requests).toHaveLength(2)
          expect(s.requests[1].messages.slice(0, -1)).toEqual([...s.requests[0].messages])
          expect(userTexts(s.requests[1]).at(-1)).toContain("did not fill in the required summary template")
          expect(s.requests.every((request) => request.toolChoice === undefined)).toBe(true)
          expect(s.executions).toEqual([])
          expect(JSON.stringify(yield* s.messages)).not.toContain("rejected-summary-state")
          expect((yield* s.messages).find((message) => message.id === compact.id)).toMatchObject(
            summary
              ? { status: "completed", summary: "### Active\n- Recovered summary" }
              : {
                  status: "failed",
                  error: {
                    type: "compaction.failed",
                    message:
                      response === "invalid text"
                        ? "Compaction summary did not match the required template"
                        : "Compaction produced no summary",
                  },
                },
          )
          if (!summary)
            expect(
              (yield* s.context).some((message) => message.type === "user" && message.text === "Earlier question"),
            ).toBe(true)
        },
      )
    }
  }

  scenario("waits for plugin activation before each step and tool call", function* (s) {
    const waits: Array<[number, number]> = []
    s.activationHook = Effect.sync(() => {
      waits.push([s.requests.length, s.executions.length])
    })
    yield* s.llm.push(
      TestLLM.toolCall("call-activation", "echo", { text: "echo" }),
      TestLLM.text("Done", "text-after-activation"),
    )
    yield* s.runPrompt("Question")

    // Model requests and tool executions seen at each wait: drain entry, step 1, the tool call, step 2.
    expect(waits).toEqual([
      [0, 0],
      [0, 0],
      [1, 0],
      [1, 1],
    ])
  })

  scenario("restarts compaction drafts after transient failures and unsuccessful finishes", function* (s) {
    yield* s.llm.push(TestLLM.text("Earlier answer", "text-manual-failure-history"))
    yield* s.runPrompt("Earlier question")
    s.requests.length = 0
    const hooks = yield* PluginHooks.Service
    const retries: PluginHooks.Domains["session"]["retry"][] = []
    yield* hooks.register("session", "retry", (event) =>
      Effect.sync(() => {
        retries.push({ ...event })
        event.decision = { retry: true, delay: 0 }
      }),
    )
    const draft = TestLLM.complete(
      {
        reason: "unknown",
        usage: { nonCachedInputTokens: 10 },
        native: { openai: { responseId: "discarded-draft" } },
      },
      StreamEvent.textDelta({ id: "draft", text: "## Objective\n- Partial draft" }),
    )
    yield* s.llm.push(
      TestLLM.failAfter(streamDisconnected(), ...draft.slice(0, -1)),
      draft,
      TestLLM.complete(
        { reason: "error" },
        StreamEvent.textDelta({ id: "failed", text: "## Objective\n- Failed draft" }),
      ),
      Stream.fail(rateLimited(60_000)),
      TestLLM.textWithUsage("## Objective\n- Accepted summary", "accepted", 30),
    )
    const compaction = yield* s.session.compact({ sessionID })
    yield* s.resume

    expect(s.requests).toHaveLength(5)
    for (const request of s.requests) expect(request).toEqual(s.requests[0])
    expect(retries.map((event) => event.attempt)).toEqual([2, 3, 4, 5])
    expect(retries.every((event) => event.sessionID === sessionID && event.agent === "build")).toBe(true)
    expect(retries[3].decision).toEqual({ retry: true, delay: 60_000 })
    expect((yield* s.messages).find((message) => message.id === compaction.id)).toMatchObject({
      status: "completed",
      summary: "## Objective\n- Accepted summary",
    })
    expect(JSON.stringify(yield* s.messages)).not.toContain("discarded-draft")
    expect((yield* s.session.get(sessionID))?.tokens.input).toBe(40)
  })

  scenario("bounds compaction network retries across a template correction", function* (s) {
    yield* s.llm.push(TestLLM.text("Earlier answer", "history"))
    yield* s.runPrompt("Earlier question")
    s.requests.length = 0
    const hooks = yield* PluginHooks.Service
    const attempts: number[] = []
    yield* hooks.register("session", "retry", (event) =>
      Effect.sync(() => {
        attempts.push(event.attempt)
        expect(event.decision).toMatchObject({ retry: true })
        event.decision = { retry: true, delay: 0 }
      }),
    )
    yield* s.llm.push(Stream.fail(providerUnavailable()), TestLLM.text("Not a summary", "invalid"))
    yield* s.llm.always(Stream.fail(providerUnavailable()))
    const compaction = yield* s.session.compact({ sessionID })
    yield* s.resume

    expect(attempts).toEqual(RETRY_ATTEMPTS)
    expect(s.requests).toHaveLength(RETRY_ATTEMPTS.length + 2)
    expect((yield* s.messages).find((message) => message.id === compaction.id)).toMatchObject({
      status: "failed",
      error: { type: "provider.transport", message: "Provider unavailable" },
    })
    expect((yield* s.context).some((message) => message.type === "user" && message.text === "Earlier question")).toBe(
      true,
    )
  })

  scenario("explains a compaction blocked by the provider", function* (s) {
    yield* s.llm.push(TestLLM.text("Earlier answer", "history"))
    yield* s.runPrompt("Earlier question")
    yield* s.llm.push(
      TestLLM.complete({
        reason: "content-filter",
        raw: "refusal",
        detail: "This request was declined because it could enable cyber harm.",
      }),
    )
    const compaction = yield* s.session.compact({ sessionID })
    yield* s.resume

    expect((yield* s.messages).find((message) => message.id === compaction.id)).toMatchObject({
      status: "failed",
      error: {
        type: "provider.content-filter",
        message:
          "Compaction summary was blocked by the provider: This request was declined because it could enable cyber harm.",
      },
    })
  })

  for (const header of [false, true]) {
    scenario(`stops compaction retries through the ${header ? "provider header" : "retry hook"}`, function* (s) {
      yield* s.llm.push(TestLLM.text("Earlier answer", "history"))
      yield* s.runPrompt("Earlier question")
      s.requests.length = 0
      const hooks = yield* PluginHooks.Service
      yield* hooks.register("session", "retry", (event) =>
        Effect.sync(() => {
          expect(event.decision.retry).toBe(!header)
          event.decision = { retry: false }
        }),
      )
      yield* s.llm.push(
        Stream.fail(
          header
            ? new AIError({
                reason: new AIError.RateLimit({
                  message: "Slow down",
                  http: new HttpContext({
                    url: "https://example.com",
                    status: 429,
                    headers: { "x-should-retry": "false" },
                  }),
                }),
              })
            : incompleteStream(),
        ),
      )
      const compaction = yield* s.session.compact({ sessionID })
      yield* s.resume

      expect(s.requests).toHaveLength(1)
      expect((yield* s.messages).find((message) => message.id === compaction.id)).toMatchObject({
        status: "failed",
        error: { type: header ? "provider.rate-limit" : "provider.invalid-output" },
      })
    })
  }

  for (const response of ["length", "content-filter"] as const) {
    scenario(`rejects compaction ${response} without retrying or committing its draft`, function* (s) {
      yield* s.llm.push(TestLLM.text("Earlier answer", "history"))
      yield* s.runPrompt("Earlier question")
      s.requests.length = 0
      yield* s.llm.push(
        TestLLM.complete(
          { reason: response },
          StreamEvent.textDelta({ id: "truncated", text: "## Objective\n- Incomplete summary" }),
        ),
      )
      const compaction = yield* s.session.compact({ sessionID })
      yield* s.resume

      expect(s.requests).toHaveLength(1)
      expect((yield* s.messages).find((message) => message.id === compaction.id)).toMatchObject({ status: "failed" })
      yield* s.llm.push(TestLLM.text("Continued", "continued"))
      yield* s.runPrompt("Continue")
      expect(userTexts(s.requests[1])).toContain("Earlier question")
      expect(JSON.stringify(s.requests[1])).not.toContain("Incomplete summary")
    })
  }

  scenario("stops after four smaller compaction inputs overflow", function* (s) {
    // Large enough that the conversation, not the system prompt, is most of the request. Twice what `keep` retains,
    // so the history before the tail has exchanges left to drop.
    const filler = "context ".repeat(1_000)
    yield* s.llm.push(...Array.from({ length: 16 }, (_, index) => TestLLM.text(`Answer ${index}`, `answer-${index}`)))
    yield* Effect.forEach(
      Array.from({ length: 16 }, (_, index) => index),
      (index) => s.runPrompt(`Request ${index}: ${filler}`),
    )
    s.currentModel = unknownContextModel
    s.requests.length = 0
    const overflow = () => Stream.fail(new AIError({ reason: new AIError.ContextOverflow({ message: "Too long" }) }))
    yield* s.llm.push(overflow(), overflow(), overflow(), overflow(), overflow())
    const compaction = yield* s.session.compact({ sessionID })
    yield* s.resume

    expect(s.requests).toHaveLength(5)
    // The history before the tail goes out unchanged once, then only as ever shorter text.
    expect(userTexts(s.requests[1])[0]).toBe(`Request 0: ${filler}`)
    expect(userTexts(s.requests[2])[0]).not.toBe(`Request 0: ${filler}`)
    expect(userTexts(s.requests[3])[0].length).toBeLessThan(userTexts(s.requests[2])[0].length)
    expect(userTexts(s.requests[4])[0].length).toBeLessThan(userTexts(s.requests[3])[0].length)
    expect((yield* s.messages).find((message) => message.id === compaction.id)).toMatchObject({ status: "failed" })
    yield* s.llm.push(TestLLM.text("Continued", "continued"))
    yield* s.runPrompt("Continue")
    expect(userTexts(s.requests[5])).toContain(`Request 0: ${filler}`)
  })

  scenario("resends compaction as text after payload too large, then shrinks later rejections", function* (s) {
    const image = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="
    const filler = "context ".repeat(1_000)
    yield* s.session.prompt({
      sessionID,
      text: "Request 0 with an image",
      files: [{ uri: `data:image/png;base64,${image}` }],
      resume: false,
    })
    yield* s.llm.push(...Array.from({ length: 7 }, (_, index) => TestLLM.text(`Answer ${index}`, `answer-${index}`)))
    yield* s.resume
    yield* Effect.forEach(
      Array.from({ length: 6 }, (_, index) => index + 1),
      (index) => s.runPrompt(`Request ${index}: ${filler}`),
    )
    s.currentModel = unknownContextModel
    s.requests.length = 0
    yield* s.llm.push(...Array.from({ length: 6 }, () => Stream.fail(payloadTooLarge())))
    const compaction = yield* s.session.compact({ sessionID })
    yield* s.resume

    // The first rejection resends everything as text, which carries no media; later ones shrink like "too long".
    expect(s.requests).toHaveLength(6)
    expect(s.requests[0]?.messages.some((message) => message.content.some((part) => part.type === "media"))).toBeTrue()
    expect(s.requests[1]?.messages.every((message) => message.role === "user")).toBeTrue()
    expect(userTexts(s.requests[1])[0]).toContain("[image/png omitted]")
    expect(userTexts(s.requests[1])[0]).not.toMatch(/older exchanges? omitted/)
    expect(userTexts(s.requests[2])[0].length).toBeLessThan(userTexts(s.requests[1])[0].length)
    expect(userTexts(s.requests[3])[0].length).toBeLessThan(userTexts(s.requests[2])[0].length)
    expect(userTexts(s.requests[4])[0].length).toBeLessThan(userTexts(s.requests[3])[0].length)
    expect(userTexts(s.requests[5])[0].length).toBeLessThan(userTexts(s.requests[4])[0].length)
    expect((yield* s.messages).find((message) => message.id === compaction.id)).toMatchObject({ status: "failed" })
  })

  scenario("shortens the only exchange's user text when it does not fit", function* (s) {
    const image = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="
    yield* s.session.prompt({
      sessionID,
      text: `Request 0: ${"x".repeat(40_000)}`,
      files: [{ uri: `data:image/png;base64,${image}` }],
      resume: false,
    })
    yield* s.llm.push(TestLLM.text("Answer 0", "answer-0"))
    yield* s.resume
    s.currentModel = testModel("smaller-history", { context: 7_000, output: 1_000 })
    s.requests.length = 0
    yield* s.llm.push(TestLLM.text("## Objective\n- Recovered", "summary"))
    const compaction = yield* s.session.compact({ sessionID })
    yield* s.resume

    // The only exchange is over the estimated limit, so its text is cut to its start and end rather than sent whole.
    expect(s.requests).toHaveLength(1)
    expect(s.requests[0]?.messages.every((message) => message.role === "user")).toBeTrue()
    expect(userTexts(s.requests[0])[0]).toContain("characters omitted")
    expect(userTexts(s.requests[0])[0]).not.toContain("x".repeat(2_001))
    expect((yield* s.messages).find((message) => message.id === compaction.id)).toMatchObject({ status: "completed" })
  })

  scenario("shrinks after payload too large on a compaction already sent as text", function* (s) {
    const service = yield* SessionCompaction.Service
    yield* service.transform((editor) => editor.configure({ buffer: 3_000 }))
    s.currentModel = testModel("large-history", { context: 1_000_000, output: 32_000 })
    yield* s.llm.push(...Array.from({ length: 6 }, (_, index) => TestLLM.text(`Answer ${index}`, `answer-${index}`)))
    yield* Effect.forEach(
      Array.from({ length: 6 }, (_, index) => index),
      (index) => s.runPrompt(`Request ${index}: ${"x".repeat(8_000)}`),
    )
    s.currentModel = testModel("smaller-history", { context: 12_000, output: 1_000 })
    s.requests.length = 0
    yield* s.llm.push(Stream.fail(payloadTooLarge()), TestLLM.text("## Objective\n- Recovered", "summary"))
    const compaction = yield* s.session.compact({ sessionID })
    yield* s.resume

    // The first send was already text, so there is no media left to drop; the rejection counts like "too long".
    expect(s.requests).toHaveLength(2)
    expect(s.requests[0]?.messages.every((message) => message.role === "user")).toBeTrue()
    expect(userTexts(s.requests[1])[0].length).toBeLessThan(userTexts(s.requests[0])[0].length)
    expect((yield* s.messages).find((message) => message.id === compaction.id)).toMatchObject({ status: "completed" })
  })

  for (const { source, prepare, minutes, usage } of [
    {
      source: "DeepSeek",
      prepare: 54,
      minutes: 60,
      usage: { prompt_cache_hit_tokens: 200_000, prompt_cache_miss_tokens: 10_000 },
    },
    {
      source: "Anthropic",
      prepare: 54,
      minutes: 60,
      usage: { cache_creation: { ephemeral_1h_input_tokens: 200_000, ephemeral_5m_input_tokens: 0 } },
    },
    {
      source: "OpenAI",
      prepare: 27,
      minutes: 30,
      usage: { input_tokens_details: { cache_write_tokens_details: { ttl_30m_tokens: 200_000, ttl_12h_tokens: 0 } } },
    },
    {
      source: "OpenAI",
      prepare: 648,
      minutes: 720,
      usage: { input_tokens_details: { cache_write_tokens_details: { ttl_30m_tokens: 0, ttl_12h_tokens: 200_000 } } },
    },
  ]) {
    scenario(`idle compaction keeps the next prompt separate (${source}, ${minutes}m)`, function* (s) {
      s.experimental = new ConfigExperimental.Info({ idle_compaction: true })
      s.currentModel = largeOutputModel
      yield* s.llm.push(
        TestLLM.complete(
          {
            reason: "stop",
            usage: {
              inputTokens: 210_000,
              nonCachedInputTokens: 10_000,
              ...(source === "DeepSeek" ? { cacheReadInputTokens: 200_000 } : { cacheWriteInputTokens: 200_000 }),
              native: { openai: usage },
              outputTokens: 10,
            },
          },
          StreamEvent.textStart({ id: "answer" }),
          StreamEvent.textDelta({ id: "answer", text: "First answer" }),
          StreamEvent.textEnd({ id: "answer" }),
        ),
        TestLLM.text("## Objective\n- Resume work", "summary"),
        TestLLM.text("Done", "reply"),
      )
      yield* s.runPrompt("Start work")
      yield* TestClock.adjust((prepare - 1) * 60_000)
      expect(s.requests).toHaveLength(1)
      yield* TestClock.adjust("1 minute")
      expect(s.requests).toHaveLength(2)
      expect((yield* s.messages).some((message) => message.type === "compaction")).toBeFalse()
      yield* TestClock.adjust((minutes - prepare + 1) * 60_000)
      yield* s.runPrompt("Follow-up")
      expect(s.requests).toHaveLength(3)
      expect(userTexts(s.requests[2]).at(-1)).toBe("Follow-up")
      expect((yield* s.context).map((message) => message.type)).toEqual(["compaction", "user", "assistant"])
    })
  }

  scenario("does not resend a rejected conversation unchanged when compacting", function* (s) {
    const filler = "context ".repeat(1_000)
    // The provider counts far more than the characters suggest, so only its rejection shows the conversation is too long.
    const answer = (index: number) =>
      TestLLM.complete(
        {
          reason: "stop",
          usage: { inputTokens: 60_000, nonCachedInputTokens: 60_000, outputTokens: 10 },
        },
        StreamEvent.textStart({ id: `answer-${index}` }),
        StreamEvent.textDelta({ id: `answer-${index}`, text: `Answer ${index}` }),
        StreamEvent.textEnd({ id: `answer-${index}` }),
      )
    yield* s.llm.push(...Array.from({ length: 4 }, (_, index) => answer(index)))
    yield* Effect.forEach(
      Array.from({ length: 4 }, (_, index) => index),
      (index) => s.runPrompt(`Request ${index}: ${filler}`),
    )
    s.currentModel = recoveryModel
    s.requests.length = 0
    yield* s.llm.push(
      TestLLM.failAfter(contextOverflow("prompt too long")),
      TestLLM.text("## Objective\n- Recovered", "summary"),
      TestLLM.text("Recovered", "recovered"),
    )
    yield* s.runPrompt("Continue")

    expect(s.requests).toHaveLength(3)
    expect(s.requests[1]?.tools).toEqual([])
    expect(s.requests[1]?.messages.every((message) => message.role === "user")).toBeTrue()
  })

  scenario("aims the first overflow compaction below the rejected context", function* (s) {
    const filler = "context ".repeat(1_000)
    yield* s.llm.push(...Array.from({ length: 4 }, (_, index) => TestLLM.text(`Answer ${index}`, `answer-${index}`)))
    yield* Effect.forEach(
      Array.from({ length: 4 }, (_, index) => index),
      (index) => s.runPrompt(`Request ${index}: ${filler}`),
    )
    s.currentModel = recoveryModel
    s.requests.length = 0
    yield* s.llm.push(
      TestLLM.failAfter(contextOverflow("prompt too long")),
      TestLLM.text("## Objective\n- Recovered", "summary"),
      TestLLM.text("Recovered", "recovered"),
    )
    yield* s.runPrompt("Continue")

    // The history fits the model's window by estimate, but the provider just rejected it, so older exchanges are cut.
    expect(s.requests).toHaveLength(3)
    expect(userTexts(s.requests[1])[0]).toContain("characters omitted")
    expect(userTexts(s.requests[1])[0]).not.toContain(`Request 0: ${filler}`)
    expect(userTexts(s.requests[1])[0]).toContain("Request 3:")
  })

  scenario("serializes history without tools or media after a summary input overflow", function* (s) {
    const image = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="
    yield* s.session.prompt({
      sessionID,
      text: "Earlier question",
      files: [{ uri: `data:image/png;base64,${image}` }],
      resume: false,
    })
    yield* s.llm.push(
      TestLLM.stop(
        StreamEvent.toolCall({ id: "hosted", name: "web_search", input: { query: "earlier" }, providerExecuted: true }),
        StreamEvent.toolResult({
          id: "hosted",
          name: "web_search",
          result: { type: "text", value: "x".repeat(5_000) },
          providerExecuted: true,
        }),
        StreamEvent.textStart({ id: "history" }),
        StreamEvent.textDelta({ id: "history", text: "Earlier answer" }),
        StreamEvent.textEnd({ id: "history" }),
      ),
    )
    yield* s.resume
    s.requests.length = 0
    yield* s.llm.push(
      TestLLM.failAfter(contextOverflow("Too long")),
      TestLLM.text("## Objective\n- Recovered", "summary"),
    )
    const compaction = yield* s.session.compact({ sessionID })
    yield* s.resume

    expect(s.requests).toHaveLength(2)
    expect(s.requests[0]?.messages.some((message) => message.content.some((part) => part.type === "media"))).toBeTrue()
    expect(s.requests[1]?.messages.every((message) => message.role === "user")).toBeTrue()
    expect(userTexts(s.requests[1])[0]).toContain("[image/png omitted]")
    expect(userTexts(s.requests[1])[0]).toContain("[Tool result]:")
    // Tool output is only cut when the transcript would not fit whole.
    expect(userTexts(s.requests[1])[0]).toContain("x".repeat(5_000))
    expect(s.requests[1]?.system).toEqual(s.requests[0]?.system)
    expect(s.requests[1]?.tools).toEqual([])
    expect((yield* s.messages).find((message) => message.id === compaction.id)).toMatchObject({ status: "completed" })
  })

  scenario("drops tool output in serialized compaction history before omitting exchanges", function* (s) {
    const service = yield* SessionCompaction.Service
    yield* service.transform((editor) => editor.configure({ buffer: 3_000 }))
    s.currentModel = testModel("large-history", { context: 1_000_000, output: 32_000 })
    yield* s.llm.push(
      ...Array.from({ length: 2 }, (_, index) =>
        TestLLM.stop(
          ...Array.from({ length: 12 }, (_, call) => [
            StreamEvent.toolCall({
              id: `hosted-${index}-${call}`,
              name: "web_search",
              input: { query: "q" },
              providerExecuted: true,
            }),
            StreamEvent.toolResult({
              id: `hosted-${index}-${call}`,
              name: "web_search",
              result: { type: "text", value: "x".repeat(2_000) },
              providerExecuted: true,
            }),
          ]).flat(),
          StreamEvent.textStart({ id: `answer-${index}` }),
          StreamEvent.textDelta({ id: `answer-${index}`, text: `Answer ${index}` }),
          StreamEvent.textEnd({ id: `answer-${index}` }),
        ),
      ),
    )
    yield* Effect.forEach([0, 1], (index) => s.runPrompt(`Request ${index}`))
    s.currentModel = testModel("smaller-history", { context: 7_000, output: 1_000 })
    s.requests.length = 0
    yield* s.llm.push(TestLLM.text("## Objective\n- Recovered", "summary"))
    yield* s.session.compact({ sessionID })
    yield* s.resume

    expect(s.requests).toHaveLength(1)
    expect(userTexts(s.requests[0])[0]).toContain("Request 0")
    // The oldest exchange loses its tool outputs rather than being dropped.
    expect(userTexts(s.requests[0])[0]).toContain("[Tool result omitted]")
    expect(userTexts(s.requests[0])[0]).not.toMatch(/older exchanges? omitted/)
  })

  scenario("fits serialized compaction history by omitting oldest exchanges", function* (s) {
    const service = yield* SessionCompaction.Service
    yield* service.transform((editor) => editor.configure({ buffer: 3_000 }))
    s.currentModel = testModel("large-history", { context: 1_000_000, output: 32_000 })
    yield* s.llm.push(...Array.from({ length: 16 }, (_, index) => TestLLM.text(`Answer ${index}`, `answer-${index}`)))
    yield* Effect.forEach(
      Array.from({ length: 16 }, (_, index) => index),
      (index) => s.runPrompt(`Request ${index}: ${"x".repeat(8_000)}`),
    )
    s.currentModel = testModel("smaller-history", { context: 7_000, output: 1_000 })
    s.requests.length = 0
    yield* s.llm.push(TestLLM.text("## Objective\n- Recovered", "summary"))
    const compaction = yield* s.session.compact({ sessionID })
    yield* s.resume

    // Even cut to the user's text, the older exchanges do not all fit, so the oldest are omitted.
    expect(s.requests).toHaveLength(1)
    expect(userTexts(s.requests[0])[0]).toContain("older exchanges omitted")
    expect(userTexts(s.requests[0])[0]).not.toContain("Request 0:")
    // The newest exchanges are the retained tail, so shrinking drops only exchanges before them.
    expect(userTexts(s.requests[0])[0]).not.toContain("Request 15:")
    expect((yield* s.messages).find((message) => message.id === compaction.id)).toMatchObject({
      status: "completed",
      summary: "## Objective\n- Recovered",
    })
  })

  scenario("records cancelled manual compaction without surfacing an internal failure", function* (s) {
    yield* s.llm.push(TestLLM.text("Earlier answer", "text-manual-interrupt-history"))
    yield* s.runPrompt("Earlier question")

    const streamed = yield* Deferred.make<void>()
    const partial = fragmentFixture("text", "text-manual-interrupt-summary", ["Partial summary"])
    yield* s.llm.push(
      Stream.concat(
        Stream.fromIterable(partial.partialEvents),
        Stream.fromEffect(Deferred.succeed(streamed, undefined)).pipe(Stream.flatMap(() => Stream.never)),
      ),
    )
    const compaction = yield* s.session.compact({ sessionID })
    const run = yield* s.resume.pipe(Effect.forkChild)
    yield* Deferred.await(streamed)
    yield* s.session.interrupt(sessionID)

    yield* Fiber.await(run)
    expect(yield* SessionInbox.find(s.db, compaction.id)).toBeUndefined()
    expect((yield* s.messages).find((message) => message.id === compaction.id)).toMatchObject({
      type: "compaction",
      status: "failed",
      reason: "manual",
      error: { type: "aborted", message: "Compaction cancelled" },
    })
  })

  scenario("settles an admitted manual compaction when pre-start resolution throws", function* (s) {
    yield* s.llm.push(TestLLM.text("Earlier answer", "text-manual-resolution-history"))
    yield* s.runPrompt("Earlier question")

    const compaction = yield* s.session.compact({ sessionID })
    s.modelResolveHook = Effect.die("model resolution failed")

    expect(yield* Effect.exit(s.resume)).toMatchObject({ _tag: "Failure" })

    expect(yield* SessionInbox.find(s.db, compaction.id)).toBeUndefined()
    expect((yield* s.messages).find((message) => message.id === compaction.id)).toMatchObject({
      type: "compaction",
      status: "failed",
      reason: "manual",
    })
    expect(
      (yield* recordedEventTypes(sessionID)).filter(
        (type) => type === Bus.versionedType(SessionEvent.Compaction.Failed.type, 1),
      ),
    ).toHaveLength(1)
  })

  scenario("records manual compaction model resolution failures without calling the model", function* (s) {
    yield* s.llm.push(TestLLM.text("Earlier answer", "text-manual-unavailable-history"))
    yield* s.runPrompt("Earlier question")
    s.requests.length = 0

    const compaction = yield* s.session.compact({ sessionID })
    s.modelResolveHook = Effect.fail(
      new SessionRunnerModel.ModelUnavailableError({
        providerID: Provider.ID.make("test"),
        modelID: Model.ID.make("missing"),
      }),
    )
    yield* s.resume

    expect(s.requests).toHaveLength(0)
    expect(yield* SessionInbox.find(s.db, compaction.id)).toBeUndefined()
    expect((yield* s.messages).find((message) => message.id === compaction.id)).toMatchObject({
      type: "compaction",
      status: "failed",
      reason: "manual",
      error: { type: "provider.no-route", message: "Model unavailable: test/missing" },
    })
  })

  scenario("automatically compacts into a completed summary and retained recent turn", function* (s) {
    const store = yield* SessionStore.Service
    yield* s.llm.push(TestLLM.textWithUsage("Earlier answer", "text-first", 3_950))
    yield* s.runPrompt("Earlier question ".repeat(180))

    s.currentModel = compactModel
    s.requests.length = 0
    yield* s.llm.push(
      TestLLM.text("## Objective\n- Preserve the task", "text-summary"),
      TestLLM.textWithUsage("Continued", "text-final", 3_950),
    )
    yield* s.runPrompt("Recent exact request ".repeat(180))

    expect(s.requests).toHaveLength(2)
    expect(JSON.stringify(s.requests[0].messages)).toContain("Recent exact request ".repeat(180))
    expect(userTexts(s.requests[0]).at(-1)).toContain("## Objective")
    expect(userTexts(s.requests[1])).toHaveLength(1)
    expect(userTexts(s.requests[1])[0]).toContain("<summary>\n## Objective\n- Preserve the task\n</summary>")
    expect(userTexts(s.requests[1])[0]).toContain(`[User]: ${"Recent exact request ".repeat(180)}`)

    const context = yield* store.context(sessionID)
    expect(context.map((message) => message.type)).toEqual(["compaction", "assistant"])
    expect(context[0]).toMatchObject({
      type: "compaction",
      summary: "## Objective\n- Preserve the task",
      metadata: { recent: `[User]: ${"Recent exact request ".repeat(180)}` },
    })
    // Only a reference to the kept messages is stored; history rebuilds their text.
    const db = (yield* Database.Service).db
    const stored = yield* db
      .select()
      .from(SessionMessageTable)
      .where(eq(SessionMessageTable.id, context[0].id))
      .get()
      .pipe(Effect.orDie)
    const kept = yield* db
      .select()
      .from(SessionMessageTable)
      .where(sql`${SessionMessageTable.session_id} = ${sessionID} and ${SessionMessageTable.type} = 'user'`)
      .orderBy(desc(SessionMessageTable.seq))
      .get()
      .pipe(Effect.orDie)
    expect(stored?.data).toMatchObject({ metadata: { keepID: kept?.id } })
    expect(stored?.data).not.toHaveProperty("recent")

    s.requests.length = 0
    s.executions.length = 0
    yield* s.llm.push(
      TestLLM.text("## Objective\n- Preserve the updated task", "text-summary-2"),
      TestLLM.text("Continued again", "text-final-2"),
    )
    yield* s.runPrompt("Newest exact request ".repeat(180))

    expect(s.requests).toHaveLength(2)
    expect(userTexts(s.requests[0])[0]).toContain("<summary>\n## Objective\n- Preserve the task\n</summary>")
    expect(userTexts(s.requests[0])[0]).toContain("Recent exact request")
    expect(userTexts(s.requests[0]).at(-1)).toBe(SessionCompaction.buildPrompt(true))
    expect((yield* store.context(sessionID))[0]).toMatchObject({
      type: "compaction",
      summary: "## Objective\n- Preserve the updated task",
      metadata: { recent: `[User]: ${"Newest exact request ".repeat(180)}` },
    })
  })

  scenario("records step hook messages after an automatic compaction, without compacting again", function* (s) {
    const store = yield* SessionStore.Service
    const hooks = yield* PluginHooks.Service
    yield* s.llm.push(TestLLM.textWithUsage("Earlier answer", "text-first", 3_950))
    yield* s.runPrompt("Earlier question ".repeat(180))

    s.currentModel = compactModel
    s.requests.length = 0
    const firsts: boolean[] = []
    yield* hooks.register("session", "experimental.step", (event) =>
      Effect.sync(() => {
        firsts.push(event.first)
        event.messages.push({ text: `Reminder ${firsts.length}` })
      }),
    )
    yield* s.llm.push(
      TestLLM.text("## Objective\n- Preserve the task", "text-summary"),
      TestLLM.textWithUsage("Continued", "text-final", 3_950),
    )
    yield* s.runPrompt("Recent exact request ".repeat(180))

    expect(s.requests).toHaveLength(2)
    expect(firsts).toEqual([true, false])
    expect(JSON.stringify(s.requests[1].messages)).toContain("Reminder 2")
    expect((yield* store.context(sessionID)).map((message) => message.type)).toEqual([
      "compaction",
      "synthetic",
      "assistant",
    ])
  })
  scenario("automatically persists native windows, retains earlier users, and waits for fresh usage", function* (s) {
    s.currentModel = openai().model("native")
    modelLimits.set("native", { context: 11_000, output: 1_000 })
    s.compaction = { type: "native" }
    const agents = yield* Agent.Service
    yield* agents.transform((editor) =>
      editor.update(Agent.defaultID, (agent) => {
        agent.steps = 2
      }),
    )
    yield* s.llm.push(TestLLM.textWithUsage("Earlier answer", "before-native", 10_000))
    yield* s.runPrompt("First real request")
    const checkpoint = (encrypted: string) =>
      CompactionCheckpointResponse.make({
        responseID: `resp_${encrypted}`,
        checkpoint: { type: "compaction", provider: s.currentModel.provider, encrypted },
      })
    yield* s.llm.push(
      checkpoint("first"),
      TestLLM.toolCall("echo-native", "echo", { text: "continue" }),
      TestLLM.text("No usage yet", "no-usage"),
    )
    yield* s.runPrompt("Second real request")
    expect(s.requests).toHaveLength(4)
    expect(s.requests[2].toolChoice).toBeUndefined()
    expect(s.requests[2].messages.at(-1)).not.toMatchObject({
      role: "assistant",
      content: [{ type: "text", text: expect.stringContaining("last step") }],
    })
    expect(s.executions).toEqual(["continue"])
    expect(JSON.stringify(s.requests[2].messages)).toContain("first")
    const installed = (yield* s.messages).filter((message) => message.type === "compaction")
    expect(installed).toMatchObject([{ status: "completed", reason: "auto", native: { messages: expect.any(Array) } }])
    // New input without a post-checkpoint usage anchor must not retrigger compaction.
    yield* s.llm.push(TestLLM.textWithUsage("Measured", "measured", 10_000))
    yield* s.runPrompt("Third real request")
    expect(s.requests).toHaveLength(5)
    yield* s.llm.push(checkpoint("second"), TestLLM.textWithUsage("Continued", "continued", 10_000))
    yield* s.runPrompt("Fourth real request")
    expect(s.requests).toHaveLength(7)
    expect(userTexts(s.requests[6])).toEqual([
      "First real request",
      "Second real request",
      "Third real request",
      "Fourth real request",
    ])
    expect(JSON.stringify(s.requests[6].messages)).not.toContain('"encrypted":"first"')
    const compaction = yield* SessionCompaction.Service
    yield* compaction.transform((editor) => editor.configure({ auto: false }))
    yield* replaySessionProjection(sessionID)
    yield* s.llm.push(TestLLM.text("Disabled auto still replays", "disabled"))
    yield* s.runPrompt("Fifth real request")
    expect(s.requests).toHaveLength(8)
    expect(JSON.stringify(s.requests[7].messages)).toContain('"encrypted":"second"')
  })

  scenario("recovers an overflowing native window with another native compaction", function* (s) {
    s.currentModel = openai().model("native")
    modelLimits.set("native", { context: 11_000, output: 1_000 })
    s.compaction = { type: "native" }
    s.credentialID = Credential.ID.make("cred_native")
    const checkpoint = (encrypted: string) =>
      CompactionCheckpointResponse.make({
        responseID: `resp_${encrypted}`,
        checkpoint: { type: "compaction", provider: s.currentModel.provider, encrypted },
      })
    yield* s.llm.push(TestLLM.textWithUsage("Earlier answer", "before-native", 10_000))
    yield* s.runPrompt("Original durable request")
    yield* s.llm.push(checkpoint("native-window"), TestLLM.text("After native", "after-native"))
    yield* s.runPrompt("Before native checkpoint")
    s.requests.length = 0
    yield* s.llm.push(
      TestLLM.failAfter(contextOverflow("prompt too long")),
      checkpoint("recovered-window"),
      TestLLM.text("Recovered", "recovered"),
    )
    yield* s.runPrompt("Overflow request")
    expect(s.requests).toHaveLength(3)
    expect(JSON.stringify(s.requests[0].messages)).toContain("native-window")
    expect(JSON.stringify(s.requests[2].messages)).toContain("recovered-window")
    expect(JSON.stringify(s.requests[2].messages)).not.toContain('"encrypted":"native-window"')
    expect(yield* s.context).toMatchObject([
      { type: "compaction", status: "completed", credentialID: s.credentialID, native: { messages: expect.any(Array) } },
      { type: "assistant" },
    ])
  })

  scenario("does not compact immediately when the advertised output limit fills the context", function* (s) {
    s.currentModel = fullOutputModel
    yield* s.llm.push(TestLLM.textWithUsage("Earlier answer", "text-full-output-first", 9_500))
    yield* s.runPrompt("Earlier question")

    s.requests.length = 0
    yield* s.llm.push(TestLLM.text("Continued", "text-full-output-final"))
    yield* s.runPrompt("Continue")

    expect(s.requests).toHaveLength(1)
    expect(userTexts(s.requests[0])).toContain("Continue")
    expect(yield* s.context).not.toContainEqual(expect.objectContaining({ type: "compaction" }))
  })

  scenario("stops after required automatic compaction fails", function* (s) {
    yield* s.llm.push(TestLLM.textWithUsage("Earlier answer", "text-before-failed-compaction", 3_950))
    yield* s.runPrompt("Earlier question ".repeat(180))

    s.currentModel = compactModel
    s.requests.length = 0
    yield* s.llm.push(
      TestLLM.failAfter(providerRejected({ message: "Unsupported parameter: max_output_tokens" })),
      TestLLM.text("Must not run", "text-after-failed-compaction"),
    )
    yield* s.admit("Recent exact request ".repeat(180))
    expect(yield* Effect.exit(s.resume)).toMatchObject({ _tag: "Failure" })

    expect(s.requests).toHaveLength(1)
    expect(s.requests[0]?.maxTokens).toBe(50)
    expect(yield* s.context).toContainEqual(
      expect.objectContaining({
        type: "compaction",
        status: "failed",
        reason: "auto",
        error: expect.objectContaining({ message: "Unsupported parameter: max_output_tokens" }),
      }),
    )
  })

  scenario("forces one compaction and retries after provider context overflow", function* (s) {
    yield* setupOverflowRecovery(s)
    yield* s.llm.push(
      TestLLM.failAfter(contextOverflow("prompt too long")),
      TestLLM.text("## Objective\n- Recover overflow", "text-summary"),
      TestLLM.text("Recovered", "text-final"),
    )
    yield* s.runPrompt("Continue")

    expect(s.requests).toHaveLength(3)
    expect(userTexts(s.requests[1]).at(-1)).toContain("## Objective")
    expect(userTexts(s.requests[2])[0]).toContain("<summary>\n## Objective\n- Recover overflow\n</summary>")
    expect(yield* s.context).toMatchObject([
      { type: "compaction", summary: "## Objective\n- Recover overflow" },
      { type: "assistant", finish: "stop" },
    ])
    yield* replaySessionProjection(sessionID)
    expect(yield* s.context).toMatchObject([{ type: "compaction" }, { type: "assistant", finish: "stop" }])
  })

  scenario("requires thinking signatures on a route that rejected an empty one", function* (s) {
    s.currentModel = languageModel({
      id: "glm-4.6",
      provider: "gateway",
      api: Messages.with({ baseURL: "https://gateway.test/v1", metadataKey: "gateway" }),
    })
    const unsigned = { gateway: { signature: "" } }
    yield* s.llm.push(
      TestLLM.stop(
        StreamEvent.reasoningStart({ id: "reasoning-1", native: unsigned }),
        StreamEvent.reasoningDelta({ id: "reasoning-1", text: "Think" }),
        StreamEvent.reasoningEnd({ id: "reasoning-1", native: unsigned }),
        StreamEvent.textStart({ id: "text-1" }),
        StreamEvent.textDelta({ id: "text-1", text: "First answer" }),
        StreamEvent.textEnd({ id: "text-1" }),
      ),
    )
    yield* s.runPrompt("First")
    yield* s.llm.push(
      TestLLM.failAfter(
        new AIError({
          reason: new AIError.InvalidReasoning({
            message: "messages.1.content.0: Invalid `signature` in `thinking` block",
          }),
        }),
      ),
      TestLLM.text("Second answer", "text-2"),
      TestLLM.text("Third answer", "text-3"),
    )
    yield* s.runPrompt("Second")
    yield* s.runPrompt("Third")

    expect(s.requests.map((request) => request.model.compatibility?.requireSignature)).toEqual([
      undefined,
      undefined,
      true,
      true,
    ])
    const sent = (yield* compileRequest(s.requests[1]!)).body
    const retried = (yield* compileRequest(s.requests[2]!)).body
    expect(sent).toMatchObject({
      messages: [
        { role: "user" },
        {
          role: "assistant",
          content: [
            { type: "thinking", thinking: "Think", signature: "" },
            { type: "text", text: "First answer" },
          ],
        },
        { role: "user" },
      ],
    })
    expect(retried).toMatchObject({
      messages: [
        { role: "user" },
        { role: "assistant", content: [{ type: "text", text: "First answer" }] },
        { role: "user" },
      ],
    })
  })

  scenario("learns a per-route image cap and retries after media-limit without mutating history", function* (s) {
    const image = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="
    const countImages = (request: LLMRequest) =>
      request.messages.reduce((sum, message) => sum + message.content.filter((part) => part.type === "media").length, 0)
    s.currentModel = testModel("cf-capped-images", { context: 200_000, output: 8_000 })
    yield* s.llm.push(
      TestLLM.text("Answer 1", "a1"),
      TestLLM.text("Answer 2", "a2"),
      TestLLM.text("Answer 3", "a3"),
      Stream.fail(
        new AIError({
          reason: new AIError.MediaLimit({
            message: "Invalid data for image - reason too many images in request (max 4)",
          }),
        }),
      ),
      TestLLM.text("Answer 4 recovered", "a4"),
      TestLLM.text("Answer 5 cached", "a5"),
    )
    for (const idx of [1, 2, 3, 4]) {
      yield* s.session.prompt({
        sessionID,
        text: `Turn ${idx}`,
        files: [
          { uri: `data:image/png;base64,${image}` },
          ...(idx === 4 ? [{ uri: `data:image/png;base64,${image}` }] : []),
        ],
        resume: false,
      })
      yield* s.resume
    }
    // One more image lands at 4 kept (<= learned trigger 4) without hitting another 400.
    yield* s.session.prompt({
      sessionID,
      text: "Turn 5",
      files: [{ uri: `data:image/png;base64,${image}` }],
      resume: false,
    })
    yield* s.resume

    // Attempt 4 sent 5 images -> rejected (max 4) -> trimmed to target 3 -> Turn 5 sends 4.
    expect(s.requests.map(countImages)).toEqual([1, 2, 3, 5, 3, 4])
    // Saved history keeps all 6 original user images intact.
    const storedFiles = (yield* s.messages)
      .filter((message) => message.type === "user")
      .reduce((sum, message) => sum + (message.files?.length ?? 0), 0)
    expect(storedFiles).toBe(6)
  })

  scenario("does not retry media-limit when the request contains no matching media", function* (s) {
    s.currentModel = testModel("cf-text-only", { context: 200_000, output: 8_000 })
    yield* s.llm.push(
      Stream.fail(
        new AIError({
          reason: new AIError.MediaLimit({
            message: "Invalid data for image - reason too many images in request (max 32)",
          }),
        }),
      ),
    )
    const exit = yield* Effect.exit(s.runPrompt("Plain text mentioning images"))
    expect(Exit.isFailure(exit)).toBeTrue()
    expect(s.requests).toHaveLength(1)
  })

  scenario("trims older media on payload-too-large and falls back to compaction when no media remains", function* (s) {
    const img = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="
    const countImages = (request: LLMRequest) =>
      request.messages.reduce((sum, message) => sum + message.content.filter((part) => part.type === "media").length, 0)
    s.currentModel = testModel("byte-capped", { context: 200_000, output: 8_000 })
    yield* s.llm.push(
      TestLLM.text("Answer 1", "a1"),
      TestLLM.text("Answer 2", "a2"),
      TestLLM.text("Answer 3", "a3"),
      Stream.fail(payloadTooLarge()),
      TestLLM.text("Answer 4 after trim", "a4"),
    )
    for (const idx of [1, 2, 3, 4]) {
      yield* s.session.prompt({
        sessionID,
        text: `Turn ${idx}`,
        files: [{ uri: `data:image/png;base64,${img}` }],
        resume: false,
      })
      yield* s.resume
    }
    expect(s.requests.map(countImages)).toEqual([1, 2, 3, 4, 1])

    // Text-only payload-too-large after no media remains falls back to overflow compaction.
    yield* s.llm.push(
      Stream.fail(payloadTooLarge()),
      Stream.fail(payloadTooLarge()),
      TestLLM.text("## Objective\n- Compacted", "summary"),
      TestLLM.text("After compact", "a5"),
    )
    yield* s.runPrompt("Turn 5 " + "x".repeat(4_000))
    expect((yield* s.context).some((message) => message.type === "compaction")).toBeTrue()
  })

  scenario("strips media reactively when compaction fails with media-limit", function* (s) {
    const image = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="
    s.currentModel = testModel("compact-media-limit", { context: 1_000_000, output: 32_000 })
    yield* s.llm.push(TestLLM.text("Answer 0", "a0"))
    yield* s.session.prompt({
      sessionID,
      text: "Request with image",
      files: [{ uri: `data:image/png;base64,${image}` }],
      resume: false,
    })
    yield* s.resume
    s.requests.length = 0

    yield* s.llm.push(
      Stream.fail(
        new AIError({
          reason: new AIError.MediaLimit({
            message: "Too many images in request: 35 > 30",
          }),
        }),
      ),
      TestLLM.text("## Objective\n- Compacted text-only", "summary"),
    )
    const compaction = yield* s.session.compact({ sessionID })
    yield* s.resume

    // First attempt keeps media to preserve prompt cache; second attempt omits media only after media-limit.
    expect(s.requests).toHaveLength(2)
    expect(s.requests[0]?.messages.some((message) => message.content.some((part) => part.type === "media"))).toBeTrue()
    expect(userTexts(s.requests[1])[0]).toContain("[image/png omitted]")
    expect((yield* s.messages).find((message) => message.id === compaction.id)).toMatchObject({ status: "completed" })
  })

  scenario("refreshes preparation after overflow compaction without promoting new input", function* (s) {
    yield* setupOverflowRecovery(s)

    let reads = 0
    let resolutions = 0
    s.systemLoadHook = Effect.sync(() => {
      reads++
    })
    s.modelResolveHook = Effect.sync(() => {
      resolutions++
    })
    yield* s.admit("Continue")
    yield* s.llm.push(
      TestLLM.failAfter(contextOverflow("prompt too long")),
      TestLLM.text("## Objective\n- Overflow summary", "overflow-summary"),
      TestLLM.text("Recovered", "overflow-recovered"),
      TestLLM.stop(),
      TestLLM.stop(),
    )
    const first = yield* s.llm.gate()
    const run = yield* s.resume.pipe(Effect.forkChild)
    yield* first.started
    expect(reads).toBe(1)
    expect(resolutions).toBe(1)
    expect(s.requests[0]?.model).toBe(recoveryModel)

    const summary = yield* s.llm.gate()
    yield* first.release
    yield* summary.started
    s.systemBaseline = "Changed during compaction"
    yield* s.bus.publish(SessionEvent.ModelSelected, {
      sessionID,
      model: { id: ID.make("replacement"), providerID: Provider.ID.make("fake") },
    })
    const queued = yield* s.session.prompt({
      sessionID,
      text: "Queued during compaction",
      delivery: "queue",
      resume: false,
    })
    const steered = yield* s.admit("Steered during compaction")
    const retry = yield* s.llm.gate()
    yield* summary.release
    yield* retry.started

    expect(reads).toBe(2)
    expect(resolutions).toBe(2)
    expect(s.requests).toHaveLength(3)
    expect(s.requests[2]?.model).toBe(replacementModel)
    expect(s.requests[2]?.system.map((part) => part.text)).toEqual([
      defaultSystem,
      replacementIdentity,
      "Initial context",
    ])
    expect(systemTexts(s.requests[2])).toContain("Changed during compaction")
    expect(userTexts(s.requests[2])[0]).toContain("<summary>\n## Objective\n- Overflow summary\n</summary>")
    expect(userTexts(s.requests[2]).join("\n")).not.toContain("Queued during compaction")
    expect(userTexts(s.requests[2]).join("\n")).not.toContain("Steered during compaction")
    expect((yield* s.inbox).map((item) => item.id)).toEqual([queued.id, steered.id])

    yield* retry.release
    yield* Fiber.join(run)

    expect(s.requests).toHaveLength(5)
    expect(userTexts(s.requests[3])).toContain("Steered during compaction")
    expect(userTexts(s.requests[3])).not.toContain("Queued during compaction")
    expect(userTexts(s.requests[4])).toContain("Queued during compaction")
    expect(yield* s.inbox).toEqual([])
  })

  scenario("does not recover provider context overflow when automatic compaction is disabled", function* (s) {
    yield* setupOverflowRecovery(s)
    const compaction = yield* SessionCompaction.Service
    yield* compaction.transform((editor) => editor.configure({ auto: false }))
    yield* s.llm.push(
      TestLLM.failAfter(contextOverflow("prompt too long")),
      TestLLM.text("Must not compact", "text-unexpected-summary"),
      TestLLM.text("Must not retry", "text-unexpected-retry"),
    )
    yield* s.admit("Continue")
    expect((yield* s.resume.pipe(Effect.flip)).message).toBe("prompt too long")

    expect(s.requests).toHaveLength(1)
    expect(yield* s.context).toContainEqual(
      expect.objectContaining({
        type: "assistant",
        finish: "error",
        error: expect.objectContaining({ message: "prompt too long" }),
      }),
    )
    expect(yield* s.context).not.toContainEqual(expect.objectContaining({ type: "compaction" }))
    expect(yield* recordedEventTypes(sessionID)).not.toContain(
      Bus.versionedType(SessionEvent.Compaction.Started.type, 1),
    )
  })

  scenario("recovers from provider context overflow without a configured context limit", function* (s) {
    yield* setupOverflowRecovery(s)
    s.currentModel = unknownContextModel
    yield* s.llm.push(
      TestLLM.failAfter(contextOverflow("prompt too long")),
      TestLLM.text("## Objective\n- Recover unknown limit", "text-summary-unknown-limit"),
      TestLLM.text("Recovered", "text-final-unknown-limit"),
    )
    yield* s.runPrompt("Continue")

    expect(s.requests).toHaveLength(3)
    expect(yield* s.context).toMatchObject([
      { type: "compaction", summary: "## Objective\n- Recover unknown limit" },
      { type: "assistant", finish: "stop" },
    ])
  })

  scenario("compacts before requesting an undersized configured context limit", function* (s) {
    yield* setupOverflowRecovery(s)
    s.currentModel = undersizedContextModel
    yield* s.llm.push(
      TestLLM.text("## Objective\n- Recover undersized limit", "text-summary-undersized-limit"),
      TestLLM.text("Recovered", "text-final-undersized-limit"),
    )
    yield* s.runPrompt("Continue")

    expect(s.requests).toHaveLength(2)
    expect(yield* s.context).toMatchObject([
      { type: "compaction", summary: "## Objective\n- Recover undersized limit" },
      { type: "assistant", finish: "stop" },
    ])
  })

  scenario("persists a second context overflow after one recovery", function* (s) {
    yield* setupOverflowRecovery(s)
    const overflow = () => TestLLM.failAfter(contextOverflow("prompt too long"))
    yield* s.llm.push(overflow(), TestLLM.text("## Objective\n- Recover once", "text-summary"), overflow())
    yield* s.admit("Continue")
    expect((yield* s.resume.pipe(Effect.flip)).message).toBe("prompt too long")

    expect(s.requests).toHaveLength(3)
    expect(yield* s.context).toMatchObject([
      { type: "compaction" },
      { type: "assistant", finish: "error", error: { message: "prompt too long" } },
    ])
  })

  scenario("recovers once from a raw context overflow failure", function* (s) {
    yield* setupOverflowRecovery(s)
    yield* s.llm.push(
      Stream.fail(
        new AIError({
          reason: new AIError.ContextOverflow({
            message: "prompt too long",
          }),
        }),
      ),
    )
    yield* s.llm.push(
      TestLLM.text("## Objective\n- Recover raw overflow", "text-summary"),
      TestLLM.text("Recovered", "text-final"),
    )
    yield* s.runPrompt("Continue")

    expect(s.requests).toHaveLength(3)
    expect(yield* s.context).toMatchObject([
      { type: "compaction", summary: "## Objective\n- Recover raw overflow" },
      { type: "assistant", finish: "stop" },
    ])
  })

  scenario("fits the output limit to the prompt size", function* (s) {
    s.currentModel = fittedOutputModel
    yield* s.llm.push(TestLLM.textWithUsage("Earlier answer", "text-fitted-first", 50_000))
    yield* s.runPrompt("Earlier question")
    yield* s.llm.push(TestLLM.text("Continued", "text-fitted-final"))
    yield* s.runPrompt("Continue")

    expect(s.requests[0]?.maxTokens).toBe(64_000)
    // 1% of the window stays unused, since strict providers reject a request that overshoots it by a few tokens.
    expect(s.requests[1]?.maxTokens).toBeLessThan(99_000 - 50_000)
    expect(s.requests[1]?.maxTokens).toBeGreaterThan(99_000 - 50_000 - 200)
  })

  scenario("caps the output limit a large model advertises", function* (s) {
    s.currentModel = largeOutputModel
    yield* s.llm.push(TestLLM.text("Answer", "text-large-output"))
    yield* s.runPrompt("Question")

    expect(s.requests[0]?.maxTokens).toBe(256_000)
  })

  scenario("gives the summary its full output limit when the conversation overshot the threshold", function* (s) {
    // The conversation overshot the threshold, so the prepared summary request exceeds the budget and `deliver`
    // shrinks it before sending. The output limit must follow the budget, not the oversized prepared request.
    yield* s.llm.push(TestLLM.textWithUsage("Earlier answer", "text-budget-first", 185_000))
    yield* s.runPrompt("Earlier question")
    s.requests.length = 0
    yield* s.llm.push(
      TestLLM.text("## Objective\n- Preserve the task", "text-budget-summary"),
      TestLLM.text("Continued", "text-budget-final"),
    )
    yield* s.runPrompt("Recent request ".repeat(400))

    expect(s.requests).toHaveLength(2)
    expect(userTexts(s.requests[0]).at(-1)).toContain("## Objective")
    // The summary may use the whole 30k reserve of a 200k window.
    expect(s.requests[0]?.maxTokens).toBe(30_000)
    expect(s.requests[1]?.maxTokens).toBe(32_000)
  })

  scenario("keeps the summary its room on a small window", function* (s) {
    // 85% of 64k would leave 9.6k for the summary, so the 16k reserve sets the ceiling at 48k instead.
    s.currentModel = smallWindowModel
    yield* s.llm.push(TestLLM.textWithUsage("Earlier answer", "text-small-first", 59_000))
    yield* s.runPrompt("Earlier question")
    s.requests.length = 0
    yield* s.llm.push(
      TestLLM.text("## Objective\n- Preserve the task", "text-small-summary"),
      TestLLM.text("Continued", "text-small-final"),
    )
    yield* s.runPrompt("Recent request ".repeat(400))

    expect(s.requests).toHaveLength(2)
    expect(userTexts(s.requests[0]).at(-1)).toContain("## Objective")
    expect(s.requests[0]?.maxTokens).toBe(16_000)
    expect(s.requests[1]?.maxTokens).toBe(16_000)
  })

  scenario("publishes the original overflow when recovery summarization fails", function* (s) {
    yield* setupOverflowRecovery(s)
    yield* s.llm.push(
      TestLLM.failAfter(contextOverflow("prompt too long")),
      TestLLM.failAfter(providerRejected({ message: "summary unavailable" })),
    )
    yield* s.admit("Continue")
    expect((yield* s.resume.pipe(Effect.flip)).message).toBe("prompt too long")

    expect(s.requests).toHaveLength(2)
    const context = yield* s.context
    expect(context).toContainEqual(
      expect.objectContaining({
        type: "compaction",
        status: "failed",
        reason: "auto",
        error: { type: "provider.invalid-request", message: "summary unavailable" },
      }),
    )
    expect(context.slice(-3)).toMatchObject([
      Expected.user("Continue"),
      { type: "compaction", status: "failed", reason: "auto" },
      { type: "assistant", finish: "error", error: { message: "prompt too long" } },
    ])
  })

  scenario("interrupts overflow recovery while the summary provider is running", function* (s) {
    yield* setupOverflowRecovery(s)
    yield* s.llm.push(
      TestLLM.failAfter(contextOverflow("prompt too long")),
      TestLLM.text("## Objective\n- Interrupted", "text-summary"),
    )
    const first = yield* s.llm.gate()
    yield* s.admit("Continue")
    const run = yield* s.resume.pipe(Effect.forkChild)
    yield* first.started

    const summary = yield* s.llm.gate()
    yield* first.release
    yield* summary.started

    yield* s.session.interrupt(sessionID)
    const exit = yield* Fiber.await(run)
    expect(Exit.isFailure(exit) && Cause.hasInterruptsOnly(exit.cause)).toBeTrue()
    expect(yield* s.context).toContainEqual(
      expect.objectContaining({
        type: "compaction",
        status: "failed",
        reason: "auto",
        error: { type: "compaction.interrupted", message: "Compaction was interrupted" },
      }),
    )
  })

  scenario("uses epoch values after compaction while a source is unavailable", function* (s) {
    yield* s.runPrompt("First")
    s.systemBaseline = "Changed context"
    yield* s.runPrompt("Second")
    yield* s.bus.publish(SessionEvent.Compaction.Started, {
      sessionID,
      reason: "manual",
    })
    yield* s.bus.publish(SessionEvent.Compaction.Ended, {
      sessionID,
      reason: "manual",
      text: "summary",
    })
    s.systemUnavailable = true
    yield* s.runPrompt("Third")

    // Compaction already moved current values into the new epoch before the unavailable read.
    expect(s.requests.at(-1)?.system.map((part) => part.text)).toEqual([defaultSystem, fakeIdentity, "Changed context"])
    expect(systemTexts(s.requests.at(-1)!)).not.toContain("Changed context")
  })

  scenario("projects reasoning and tool events without executing or continuing tools", function* (s) {
    yield* s.admit("Use tools")

    yield* s.llm.push(
      TestLLM.complete(
        {
          reason: "tool-calls",
          usage: {
            inputTokens: 10,
            nonCachedInputTokens: 8,
            outputTokens: 4,
            reasoningTokens: 1,
            cacheReadInputTokens: 2,
          },
        },
        StreamEvent.reasoningStart({ id: "reasoning-1" }),
        StreamEvent.reasoningDelta({ id: "reasoning-1", text: "Think" }),
        StreamEvent.reasoningEnd({ id: "reasoning-1" }),
        StreamEvent.toolInputStart({ id: "call-error", name: "write" }),
        StreamEvent.toolInputDelta({ id: "call-error", name: "write", text: '{"path":"README.md"}' }),
        StreamEvent.toolInputEnd({ id: "call-error", name: "write" }),
        StreamEvent.toolCall({ id: "call-error", name: "write", input: { path: "README.md" }, providerExecuted: true }),
        StreamEvent.toolResult({ id: "call-error", name: "write", result: { type: "error", value: "Denied" } }),
        StreamEvent.toolCall({
          id: "call-provider",
          name: "web_search",
          input: { query: "hello" },
          providerExecuted: true,
          native: { openai: { source: "provider" } },
        }),
        StreamEvent.toolResult({
          id: "call-provider",
          name: "web_search",
          result: {
            type: "content",
            value: [
              { type: "text", text: "Hello" },
              { type: "file", uri: "data:image/png;base64,aGVsbG8=", mime: "image/png", name: "hello.png" },
            ],
          },
          providerExecuted: true,
          native: { openai: { source: "provider" } },
        }),
      ),
    )

    yield* s.resume

    expect(s.requests).toHaveLength(1)
    expect(s.requests[0]?.tools.map((tool) => tool.name)).toEqual(["defect", "echo", "storefail"])
    expect(yield* s.context).toMatchObject([
      Expected.user("Use tools"),
      {
        type: "assistant",
        finish: "tool-calls",
        cost: 0,
        tokens: { input: 8, output: 3, reasoning: 1, cache: { read: 2, write: 0 } },
        content: [
          Expected.reasoning("Think"),
          Expected.failedTool(
            { id: "call-error", name: "write" },
            { input: { path: "README.md" }, error: { type: "tool.execution", message: "Denied" } },
          ),
          Expected.completedTool(
            {
              id: "call-provider",
              name: "web_search",
              executed: true,
              native: { source: "provider" },
            },
            {
              input: { query: "hello" },
              content: [
                Expected.text("Hello"),
                { type: "file", mime: "image/png", uri: "data:image/png;base64,aGVsbG8=", name: "hello.png" },
              ],
            },
          ),
        ],
      },
    ])
  })

  scenario("continues with reloaded history after durably settling one local tool call", function* (s) {
    yield* s.admit("Echo this")

    yield* s.llm.push(TestLLM.toolCall("call-echo", "echo", { text: "hello" }), TestLLM.text("Done", "text-final"))

    yield* s.resume

    expect(s.requests).toHaveLength(2)
    expect(messageRoles(s.requests[1])).toEqual(["user", "assistant", "tool"])
    expect(s.authorizations).toMatchObject([{ sessionID, id: "call-echo" }])
    expect(s.executions).toEqual(["hello"])
    const context = yield* s.context
    expect(context).toMatchObject([
      Expected.user("Echo this"),
      Expected.assistant({ finish: "tool-calls" }, [
        Expected.completedTool(
          { id: "call-echo", name: "echo" },
          { input: { text: "hello" }, content: [Expected.text("hello")] },
        ),
      ]),
      Expected.assistant({ finish: "stop" }, [Expected.text("Done")]),
    ])
    const assistant = requireAssistant(context)
    expect(yield* recordedStepSettlementTypes(sessionID, assistant.id)).toEqual([
      "session.step.started.1",
      "session.tool.called.1",
      "session.tool.success.2",
      "session.step.ended.1",
    ])
  })

  scenario("reloads a model switch before a tool-driven continuation step", function* (s) {
    yield* s.admit("Echo this")

    yield* s.llm.push(TestLLM.toolCall("call-echo", "echo", { text: "hello" }), TestLLM.stop())
    const tools = yield* s.blockTools()
    const run = yield* Effect.forkChild(s.resume)
    yield* tools.started
    yield* s.bus.publish(SessionEvent.ModelSelected, {
      sessionID,
      model: { id: ID.make("replacement"), providerID: Provider.ID.make("fake") },
    })
    s.systemBaseline = "Replacement context"
    yield* tools.release
    yield* Fiber.join(run)

    expect(s.requests.map((request) => request.model)).toEqual([model, replacementModel])
    expect(s.requests.map((request) => request.system.map((part) => part.text))).toEqual([
      [defaultSystem, fakeIdentity, "Initial context"],
      [defaultSystem, replacementIdentity, "Initial context"],
    ])
    expect(systemTexts(s.requests[1])).toContain("Replacement context")
  })

  scenario("consumes the full provider stream before recording its boundary and settling local tools", function* (s) {
    yield* s.admit("Echo this")
    const request = yield* s.llm.gate()
    const tail = yield* Deferred.make<void>()
    const complete = yield* Deferred.make<void>()
    const finished = yield* Deferred.make<void>()
    yield* s.llm.push(
      Stream.fromIterable(
        TestLLM.complete(
          { reason: "tool-calls", usage: { outputTokens: 100, reasoningTokens: 80 } },
          StreamEvent.toolCall({ id: "call-streamed", name: "echo", input: { text: "hello" } }),
        ),
      ).pipe(
        Stream.concat(
          Stream.fromEffect(Deferred.succeed(tail, undefined).pipe(Effect.andThen(Deferred.await(complete)))).pipe(
            Stream.drain,
          ),
        ),
        Stream.onEnd(Deferred.succeed(finished, undefined)),
      ),
      TestLLM.stop(),
    )
    const tools = yield* s.blockTools()
    const streamed = yield* s.bus.subscribe(SessionEvent.Step.Streamed).pipe(
      Stream.filter((event) => event.data.sessionID === sessionID),
      Stream.runHead,
      Effect.forkScoped({ startImmediately: true }),
    )
    const run = yield* Effect.forkChild(s.resume)

    yield* request.started
    yield* TestClock.adjust("2 seconds")
    yield* request.release
    yield* tools.started
    yield* Deferred.await(tail)
    expect(s.requests).toHaveLength(1)
    expect(yield* recordedEventTypes(sessionID)).not.toContain("session.step.streamed.1")
    expect(requireAssistant(yield* s.context).time.completed).toBeUndefined()
    yield* TestClock.adjust("3 seconds")
    yield* Deferred.succeed(complete, undefined)
    yield* Fiber.join(streamed)
    expect(yield* Deferred.isDone(finished)).toBe(true)
    const assistant = requireAssistant(yield* s.context)
    expect(assistant.time.streamed).toBeDefined()
    expect(DateTime.toEpochMillis(assistant.time.streamed!) - DateTime.toEpochMillis(assistant.time.created)).toBe(
      5_000,
    )
    // The tool call was the first output, recorded two seconds after dispatch and before the stream ended.
    expect(DateTime.toEpochMillis(assistant.time.firstToken!) - DateTime.toEpochMillis(assistant.time.created)).toBe(
      2_000,
    )
    expect(assistant.time.completed).toBeUndefined()
    expect(assistant.content).toMatchObject([{ type: "tool", state: { status: "running" } }])

    yield* TestClock.adjust("10 seconds")
    yield* tools.release
    yield* Fiber.join(run)
    const events = yield* recordedEventTypes(sessionID)
    expect(events.indexOf("session.step.streamed.1")).toBeLessThan(events.indexOf("session.tool.success.2"))
    expect(events.indexOf("session.tool.success.2")).toBeLessThan(events.indexOf("session.step.ended.1"))
    expect(events.filter((type) => type === "session.step.streamed.1")).toHaveLength(2)
    yield* replaySessionProjection(sessionID)
    const replayed = (yield* s.context).find((message) => message.id === assistant.id)
    expect(replayed).toMatchObject({
      time: { created: assistant.time.created, streamed: assistant.time.streamed },
      tokens: { output: 20, reasoning: 80 },
    })
  })

  scenario("restores durable reasoning provider metadata in the next request", function* (s) {
    yield* s.admit("Think first")

    yield* s.llm.push(
      TestLLM.stop(
        StreamEvent.reasoningStart({ id: "reasoning-anthropic" }),
        StreamEvent.reasoningDelta({ id: "reasoning-anthropic", text: "Signed thought" }),
        StreamEvent.reasoningEnd({
          id: "reasoning-anthropic",
          native: { openai: { signature: "sig_1" }, anthropic: { ignored: true } },
        }),
        StreamEvent.reasoningStart({
          id: "reasoning-openai",
          native: {
            openai: { itemId: "rs_1", reasoningEncryptedContent: null },
            anthropic: { ignored: true },
          },
        }),
        StreamEvent.reasoningDelta({ id: "reasoning-openai", text: "Encrypted thought" }),
        StreamEvent.reasoningEnd({
          id: "reasoning-openai",
          native: {
            openai: { itemId: "rs_1", reasoningEncryptedContent: "encrypted-state" },
            anthropic: { ignored: true },
          },
        }),
      ),
    )
    yield* s.resume
    yield* replaySessionProjection(sessionID)

    expect(yield* s.context).toMatchObject([
      Expected.user("Think first"),
      Expected.assistant({}, [
        {
          type: "reasoning",
          text: "Signed thought",
          native: { signature: "sig_1" },
        },
        {
          type: "reasoning",
          text: "Encrypted thought",
          native: { itemId: "rs_1", reasoningEncryptedContent: "encrypted-state" },
        },
      ]),
    ])

    yield* s.admit("Continue")
    yield* s.llm.push([])
    yield* s.resume

    expect(s.requests[1]?.messages[1]?.content).toEqual([
      {
        type: "reasoning",
        text: "Signed thought",
        native: { openai: { signature: "sig_1" } },
      },
      {
        type: "reasoning",
        text: "Encrypted thought",
        native: { openai: { itemId: "rs_1", reasoningEncryptedContent: "encrypted-state" } },
      },
    ])
  })

  scenario("drops reasoning provider metadata once another credential serves the session", function* (s) {
    const first = Credential.ID.make("cred_first")
    s.credentialID = first
    yield* s.admit("Think first")
    yield* s.llm.push(
      TestLLM.stop(
        StreamEvent.reasoningStart({ id: "reasoning" }),
        StreamEvent.reasoningDelta({ id: "reasoning", text: "Encrypted thought" }),
        StreamEvent.reasoningEnd({
          id: "reasoning",
          native: { openai: { itemId: "rs_1", reasoningEncryptedContent: "encrypted-state" } },
        }),
      ),
    )
    yield* s.resume
    expect(yield* s.context).toMatchObject([
      Expected.user("Think first"),
      Expected.assistant({ credentialID: first }, [Expected.reasoning("Encrypted thought")]),
    ])

    s.credentialID = Credential.ID.make("cred_second")
    yield* s.admit("Other account")
    yield* s.llm.push([])
    yield* s.resume
    expect(s.requests[1]?.messages[1]?.content).toEqual([{ type: "reasoning", text: "Encrypted thought" }])
  })

  scenario("keeps one durable reasoning part when reasoning closes after text", function* (s) {
    yield* s.admit("Think and answer")

    const details = [{ type: "reasoning.text", text: "thinking", signature: "signed", index: 0 }]
    yield* s.llm.push(
      TestLLM.stop(
        StreamEvent.reasoningStart({ id: "reasoning-0" }),
        StreamEvent.reasoningDelta({ id: "reasoning-0", text: "thinking" }),
        StreamEvent.textStart({ id: "text-0" }),
        StreamEvent.textDelta({ id: "text-0", text: "Hello" }),
        StreamEvent.textDelta({ id: "text-0", text: " world" }),
        StreamEvent.reasoningEnd({
          id: "reasoning-0",
          native: { openai: { reasoningField: "reasoning", reasoningDetails: details } },
        }),
        StreamEvent.textEnd({ id: "text-0" }),
      ),
    )
    yield* s.resume
    yield* replaySessionProjection(sessionID)

    const assistant = requireAssistant(yield* s.context)
    expect(assistant.content.filter((part) => part.type === "reasoning")).toHaveLength(1)
    expect(yield* s.context).toMatchObject([
      Expected.user("Think and answer"),
      Expected.assistant({}, [
        {
          type: "reasoning",
          text: "thinking",
          native: { reasoningField: "reasoning", reasoningDetails: details },
        },
        { type: "text", text: "Hello world" },
      ]),
    ])

    yield* s.admit("Continue")
    yield* s.llm.push([])
    yield* s.resume

    expect(s.requests[1]?.messages[1]?.content.filter((part) => part.type === "reasoning")).toEqual([
      {
        type: "reasoning",
        text: "thinking",
        native: { openai: { reasoningField: "reasoning", reasoningDetails: details } },
      },
    ])
  })

  scenario("restores durable text provider metadata in the next request", function* (s) {
    yield* s.admit("Check first")

    yield* s.llm.push(
      TestLLM.stop(
        StreamEvent.textStart({
          id: "commentary",
          native: { openai: { itemId: "msg_commentary", phase: "commentary" } },
        }),
        StreamEvent.textDelta({ id: "commentary", text: "Checking." }),
        StreamEvent.textEnd({
          id: "commentary",
          native: {
            openai: { itemId: "msg_commentary", phase: "commentary" },
            anthropic: { ignored: true },
          },
        }),
      ),
    )
    yield* s.resume
    yield* replaySessionProjection(sessionID)

    expect(yield* s.context).toMatchObject([
      Expected.user("Check first"),
      Expected.assistant({}, [
        { type: "text", text: "Checking.", native: { itemId: "msg_commentary", phase: "commentary" } },
      ]),
    ])

    yield* s.admit("Continue")
    yield* s.llm.push([])
    yield* s.resume

    expect(s.requests[1]?.messages[1]?.content).toEqual([
      {
        type: "text",
        text: "Checking.",
        native: { openai: { itemId: "msg_commentary", phase: "commentary" } },
      },
    ])
  })

  scenario("replays durable provider-executed tool results inline in the next request", function* (s) {
    yield* s.admit("Search first")

    yield* s.llm.push(
      TestLLM.stop(
        StreamEvent.toolCall({
          id: "hosted-search",
          name: "web_search",
          input: { query: "Effect" },
          providerExecuted: true,
          native: { openai: { itemId: "hosted-search" }, fake: { ignored: true } },
        }),
        StreamEvent.toolResult({
          id: "hosted-search",
          name: "web_search",
          result: { type: "json", value: [{ title: "Effect" }] },
          providerExecuted: true,
          native: { openai: { blockType: "web_search_tool_result" }, anthropic: { ignored: true } },
        }),
      ),
    )
    yield* s.resume
    yield* replaySessionProjection(sessionID)

    yield* s.admit("Continue")
    yield* s.llm.push([])
    yield* s.resume

    expect(messageRoles(s.requests[1])).toEqual(["user", "assistant", "user"])
    expect(s.requests[1]?.messages[1]?.content).toMatchObject([
      {
        type: "tool-call",
        id: "hosted-search",
        name: "web_search",
        input: { query: "Effect" },
        providerExecuted: true,
        native: { openai: { itemId: "hosted-search" } },
      },
      {
        type: "tool-result",
        id: "hosted-search",
        name: "web_search",
        // JSON hosted results round-trip as structured JSON so provider replay items restore verbatim.
        result: { type: "json", value: [{ title: "Effect" }] },
        providerExecuted: true,
        native: { openai: { blockType: "web_search_tool_result" } },
      },
    ])
  })

  scenario("starts recorded local tools eagerly and awaits settlement before continuing", function* (s) {
    yield* s.admit("Echo five times")

    const tools = yield* s.blockTools(5)
    const providerGate = yield* Deferred.make<void>()
    const initial = Stream.fromIterable([
      ...Array.from({ length: 5 }, (_, index) =>
        StreamEvent.toolCall({ id: `call-echo-${index}`, name: "echo", input: { text: `${index}` } }),
      ),
    ])
    const final = Stream.fromIterable([StreamEvent.finish({ reason: "tool-calls" })])
    yield* s.llm.push(
      Stream.concat(initial, Stream.fromEffect(Deferred.await(providerGate)).pipe(Stream.flatMap(() => final))),
    )

    const run = yield* s.resume.pipe(Effect.forkChild)
    yield* tools.started

    expect(s.executions).toHaveLength(5)
    expect(yield* tools.maxActive).toBe(5)
    expect(yield* s.context).toMatchObject([
      Expected.user("Echo five times"),
      {
        type: "assistant",
        content: Array.from({ length: 5 }, (_, index) => ({
          type: "tool",
          id: `call-echo-${index}`,
          state: { status: "running", input: { text: `${index}` } },
        })),
      },
    ])

    yield* Deferred.succeed(providerGate, undefined)
    yield* Effect.yieldNow
    expect(s.requests).toHaveLength(1)

    yield* tools.release
    yield* Fiber.join(run)

    expect(s.executions).toHaveLength(5)
    expect(yield* tools.maxActive).toBe(5)
    expect(s.requests).toHaveLength(2)
  })

  scenario("settles repeated provider-local tool call IDs against their owning assistant messages", function* (s) {
    yield* s.admit("Echo twice")

    yield* s.llm.push(
      TestLLM.toolCall("tool_0", "echo", { text: "first" }),
      TestLLM.toolCall("tool_0", "echo", { text: "second" }),
      [],
    )

    yield* s.resume

    const expected = [
      Expected.user("Echo twice"),
      Expected.assistant({}, [Expected.completedTool({ id: "tool_0" }, { content: [Expected.text("first")] })]),
      Expected.assistant({}, [Expected.completedTool({ id: "tool_0" }, { content: [Expected.text("second")] })]),
    ]
    expect(s.executions).toEqual(["first", "second"])
    expect(s.requests).toHaveLength(3)
    expect(yield* s.context).toMatchObject(expected)

    yield* replaySessionProjection(sessionID)

    expect(yield* s.context).toMatchObject(expected)
  })

  scenario("joins concurrent resume calls into one active provider run", function* (s) {
    yield* s.admit("Run once")

    yield* s.llm.push(TestLLM.text("Once", "text-once"))
    const stream = yield* s.llm.gate()

    const first = yield* s.resume.pipe(Effect.forkChild)
    yield* stream.started
    const second = yield* s.resume.pipe(Effect.forkChild)
    yield* Effect.yieldNow

    expect(s.requests).toHaveLength(1)
    yield* stream.release
    yield* Fiber.join(first)
    yield* Fiber.join(second)

    expect(s.requests).toHaveLength(1)
    expect(yield* s.context).toMatchObject([
      Expected.user("Run once"),
      Expected.assistant({ finish: "stop" }, [Expected.text("Once")]),
    ])
  })

  scenario("promotes queued input after continuation ends", function* (s) {
    yield* s.admit("Start working")

    yield* s.llm.push(TestLLM.toolCall("call-echo", "echo", { text: "hello" }), TestLLM.stop(), TestLLM.stop())

    const first = yield* s.resumePaused
    yield* s.session.prompt({
      sessionID,
      text: "Wait until continuation ends",
      delivery: "queue",
    })
    yield* first.finish

    expect(s.requests).toHaveLength(3)
    expect(userTexts(s.requests[0])).toEqual(["Start working"])
    expect(userTexts(s.requests[1])).toEqual(["Start working"])
    expect(userTexts(s.requests[2])).toEqual(["Start working", "Wait until continuation ends"])
  })

  scenario("keeps queued input parked when a steer is cancelled during preparation", function* (s) {
    const runner = yield* SessionRunner.Service
    yield* s.admit("A")
    yield* s.llm.push(TestLLM.stop(), TestLLM.stop(), TestLLM.stop())
    const stream = yield* s.llm.gate()
    const run = yield* runner.drain({ sessionID }).pipe(Effect.forkChild)
    yield* stream.started

    yield* s.session.prompt({ sessionID, text: "B", delivery: "queue", resume: false })
    const steer = yield* s.admit("S")
    s.systemLoadHook = Effect.gen(function* () {
      s.systemLoadHook = Effect.void
      yield* s.session.cancelInbox({ sessionID, inboxID: steer.id }).pipe(Effect.orDie)
    })
    yield* stream.release
    yield* Fiber.join(run)

    expect(s.requests.map(userTexts)).toEqual([["A"], ["A"], ["A", "B"]])
    expect((yield* s.messages).some((message) => message.id === steer.id)).toBe(false)
    expect(yield* s.inbox).toEqual([])
  })

  scenario("dispatches a queued move when a steer is cancelled during preparation", function* (s) {
    const runner = yield* SessionRunner.Service

    const location = Location.Ref.make({ directory: AbsolutePath.make("/moved") })
    yield* s.admit("A")
    yield* s.llm.push(TestLLM.stop(), TestLLM.stop())
    const stream = yield* s.llm.gate()
    const run = yield* runner.drain({ sessionID }).pipe(Effect.forkChild)
    yield* stream.started

    yield* s.sessionInbox.admit({
      id: SessionMessage.ID.create(),
      sessionID,
      item: {
        type: "move",
        payload: { location, projectID: Project.ID.global },
        delivery: "queue",
      },
    })
    const steer = yield* s.admit("S")
    s.systemLoadHook = Effect.gen(function* () {
      s.systemLoadHook = Effect.void
      yield* s.session.cancelInbox({ sessionID, inboxID: steer.id }).pipe(Effect.orDie)
    })
    yield* stream.release

    expect({ result: yield* Fiber.join(run), location: (yield* s.session.get(sessionID)).location }).toEqual({
      result: SessionRunner.DrainResult.Moved({ at: { _tag: "BetweenTurns" } }),
      location,
    })
    expect(s.requests.map(userTexts)).toEqual([["A"], ["A"]])
    expect(s.closedTransports).toEqual([sessionID])
    expect(yield* recordedEventTypes(sessionID)).toContain(Bus.versionedType(SessionEvent.Moved.type, 1))
    expect(yield* s.inbox).toEqual([])
  })

  scenario("preserves durable queued input for a later wake after interruption", function* (s) {
    yield* s.admit("Interrupt current work")

    yield* s.llm.push([], TestLLM.stop())
    const stream = yield* s.llm.gate()

    const run = yield* s.resume.pipe(Effect.forkChild)
    yield* stream.started
    yield* s.session.prompt({
      sessionID,
      text: "Run after interrupt",
      delivery: "queue",
    })
    yield* s.session.interrupt(sessionID)
    expect(yield* Fiber.await(run)).toMatchObject({ _tag: "Failure" })
    expect(s.requests).toHaveLength(1)
    expect(yield* SessionInbox.has(s.db, sessionID, "queue")).toBe(true)
    const resumed = yield* s.resume.pipe(Effect.forkChild)
    yield* stream.started
    yield* stream.release
    yield* Fiber.join(resumed)

    expect(s.requests).toHaveLength(2)
    expect(userTexts(s.requests[0])).toEqual(["Interrupt current work"])
    expect(userTexts(s.requests[1])).toEqual(["Interrupt current work", "Run after interrupt"])
  })

  scenario("preserves durable steering input for a later resume after interruption", function* (s) {
    yield* s.admit("Interrupt current work")

    yield* s.llm.push([], TestLLM.stop())
    const stream = yield* s.llm.gate()

    const run = yield* s.resume.pipe(Effect.forkChild)
    yield* stream.started
    yield* s.session.prompt({
      sessionID,
      text: "Steer after interrupt",
    })
    yield* s.session.interrupt(sessionID)
    expect(yield* Fiber.await(run)).toMatchObject({ _tag: "Failure" })
    expect(s.requests).toHaveLength(1)
    expect(yield* SessionInbox.has(s.db, sessionID, "steer")).toBe(true)

    const resumed = yield* s.resume.pipe(Effect.forkChild)
    yield* stream.started
    yield* stream.release
    yield* Fiber.join(resumed)

    expect(s.requests).toHaveLength(2)
    expect(userTexts(s.requests[0])).toEqual(["Interrupt current work"])
    expect(userTexts(s.requests[1])).toEqual(["Interrupt current work", "Steer after interrupt"])
  })

  scenario("promotes queued inputs one at a time in FIFO order", function* (s) {
    yield* s.admit("Start working")

    yield* s.llm.push(TestLLM.stop(), TestLLM.stop(), TestLLM.stop())

    const first = yield* s.resumePaused
    yield* s.session.prompt({ sessionID, text: "Queue first", delivery: "queue" })
    yield* s.session.prompt({ sessionID, text: "Queue second", delivery: "queue" })
    yield* first.finish

    expect(s.requests).toHaveLength(3)
    expect(userTexts(s.requests[0])).toEqual(["Start working"])
    expect(userTexts(s.requests[1])).toEqual(["Start working", "Queue first"])
    expect(userTexts(s.requests[2])).toEqual(["Start working", "Queue first", "Queue second"])
  })

  scenario("stops a steer-scoped drain before queued input", function* (s) {
    yield* s.session.prompt({ sessionID, text: "Queue for later", delivery: "queue", resume: false })
    yield* s.session.prompt({ sessionID, text: "Steer now", resume: false })
    yield* s.llm.push(TestLLM.stop())

    const runner = yield* SessionRunner.Service
    yield* runner.drain({ sessionID, promotable: "steer" })

    expect(s.requests).toHaveLength(1)
    expect(userTexts(s.requests[0])).toEqual(["Steer now"])
    expect(yield* SessionInbox.has(s.db, sessionID, "steer")).toBe(false)
    expect(yield* SessionInbox.has(s.db, sessionID, "queue")).toBe(true)
  })

  scenario("a steer-scoped drain runs a queued manual compaction next in line", function* (s) {
    // Admit without waking so the steer-scoped drain below is the first consumer.
    const compaction = yield* s.sessionInbox.admitCompaction({
      id: SessionMessage.ID.create(),
      sessionID,
      delivery: "queue",
    })

    const runner = yield* SessionRunner.Service
    yield* runner.drain({ sessionID, promotable: "steer" })

    // Control work is scope-independent between turns: the barrier is consumed
    // even though the drain never promotes queued input.
    expect(yield* SessionInbox.find(s.db, compaction.id)).toBeUndefined()
    expect((yield* s.messages).find((message) => message.id === compaction.id)).toMatchObject({
      type: "compaction",
      status: "failed",
      error: { type: "compaction.unavailable", message: "Nothing to compact yet" },
    })
  })

  scenario("a steer-scoped drain leaves a compaction parked behind a queued prompt", function* (s) {
    yield* s.session.prompt({ sessionID, text: "Queue for later", delivery: "queue", resume: false })
    const compaction = yield* s.sessionInbox.admitCompaction({
      id: SessionMessage.ID.create(),
      sessionID,
      delivery: "queue",
    })

    const runner = yield* SessionRunner.Service
    yield* runner.drain({ sessionID, promotable: "steer" })

    // Enqueue order holds: the queued prompt is next in line, so nothing runs.
    expect(s.requests).toHaveLength(0)
    expect(yield* SessionInbox.has(s.db, sessionID, "queue")).toBe(true)
    expect(yield* SessionInbox.find(s.db, compaction.id)).toMatchObject({ id: compaction.id })
  })

  scenario("promotes queued input after steering continuation ends", function* (s) {
    yield* s.admit("Start steering")
    yield* s.session.prompt({
      sessionID,
      text: "Queue for later",
      delivery: "queue",
      resume: false,
    })

    yield* s.llm.push(TestLLM.stop(), TestLLM.stop())

    yield* s.resume

    expect(s.requests).toHaveLength(2)
    expect(userTexts(s.requests[0])).toEqual(["Start steering"])
    expect(userTexts(s.requests[1])).toEqual(["Start steering", "Queue for later"])
  })

  scenario("promotes steers before the next queued input", function* (s) {
    yield* s.admit("Start working")

    yield* s.llm.push(TestLLM.stop(), TestLLM.stop(), TestLLM.stop(), TestLLM.stop())
    const firstStream = yield* s.llm.gate()

    const first = yield* s.resume.pipe(Effect.forkChild)
    yield* firstStream.started
    yield* s.session.prompt({ sessionID, text: "Queue first", delivery: "queue" })
    yield* s.session.prompt({ sessionID, text: "Queue second", delivery: "queue" })
    const secondStream = yield* s.llm.gate()
    yield* firstStream.release
    yield* secondStream.started
    yield* s.session.prompt({ sessionID, text: "Steer before next queued input" })
    yield* s.session.prompt({
      sessionID,
      text: "Also steer before next queued input",
    })
    yield* s.session.synthetic({ sessionID, text: "Background completion before next queued input" })
    yield* secondStream.release
    yield* Fiber.join(first)

    expect(s.requests).toHaveLength(4)
    expect(userTexts(s.requests[0])).toEqual(["Start working"])
    expect(userTexts(s.requests[1])).toEqual(["Start working", "Queue first"])
    expect(userTexts(s.requests[2])).toEqual([
      "Start working",
      "Queue first",
      "Steer before next queued input",
      "Also steer before next queued input",
      "Background completion before next queued input",
    ])
    expect(userTexts(s.requests[3])).toEqual([
      "Start working",
      "Queue first",
      "Steer before next queued input",
      "Also steer before next queued input",
      "Background completion before next queued input",
      "Queue second",
    ])
  })

  scenario("coalesces multiple active steering prompts into one continuation step", function* (s) {
    const execution = yield* SessionExecution.Service
    yield* s.admit("Start working")

    yield* s.llm.push(TestLLM.stop(), TestLLM.stop())

    const first = yield* s.resumePaused
    yield* s.session.prompt({ sessionID, text: "First steer" })
    yield* s.session.prompt({ sessionID, text: "Second steer" })
    yield* first.finish
    yield* Effect.yieldNow

    expect(s.requests).toHaveLength(2)
    expect(userTexts(s.requests[1])).toEqual(["Start working", "First steer", "Second steer"])
    yield* execution.wake(sessionID)
    yield* Effect.yieldNow
    expect(s.requests).toHaveLength(2)
  })

  scenario("runs steering input accepted while the active step fails", function* (s) {
    yield* s.admit("Start working")

    const failure = invalidRequest()
    yield* s.llm.push(Stream.fail(failure))

    const first = yield* s.resumePaused
    yield* s.session.prompt({ sessionID, text: "Recover with this" })
    expect(yield* first.finish.pipe(Effect.flip)).toBe(failure)

    yield* s.llm.push([])
    yield* s.session.wait(sessionID)

    expect(s.requests).toHaveLength(2)
    expect(userTexts(s.requests[1])).toEqual(["Start working", "Recover with this"])
  })

  scenario("settles abandoned compactions before continuing after a process crash", function* (s) {
    yield* s.runPrompt("History before the crash")
    const first = SessionMessage.ID.create()
    const completed = SessionMessage.ID.create()
    const last = SessionMessage.ID.create()
    yield* s.bus.publish(SessionEvent.Compaction.Started, {
      sessionID,
      reason: "manual",
      inputID: first,
    })
    yield* s.bus.publish(SessionEvent.Compaction.Started, {
      sessionID,
      reason: "manual",
      inputID: completed,
    })
    yield* s.bus.publish(SessionEvent.Compaction.Ended, {
      sessionID,
      reason: "manual",
      text: "## Objective\n- Earlier completed checkpoint",
    })
    yield* s.bus.publish(SessionEvent.Compaction.Started, {
      sessionID,
      reason: "auto",
      inputID: last,
    })

    // These starts have no terminal events, as after SIGKILL. The older orphan
    // is outside model-visible history; recovery must settle it as well.
    expect(
      (yield* s.messages).filter((message) => message.type === "compaction" && message.status === "running"),
    ).toHaveLength(2)
    yield* s.llm.push(TestLLM.text("Recovered response", "recovered"))
    const run = yield* s.resumePaused
    expect((yield* s.messages).filter((message) => message.type === "compaction").toReversed()).toMatchObject([
      { id: first, status: "failed", reason: "manual", error: { type: "compaction.interrupted" } },
      { id: completed, status: "completed", summary: "## Objective\n- Earlier completed checkpoint" },
      { id: last, status: "failed", reason: "auto", error: { type: "compaction.interrupted" } },
    ])
    yield* run.finish

    yield* s.llm.push(TestLLM.text("## Objective\n- New checkpoint", "new-summary"))
    const next = yield* s.session.compact({ sessionID })
    yield* s.session.wait(sessionID)
    expect((yield* s.messages).find((message) => message.id === next.id)).toMatchObject({
      status: "completed",
      summary: "## Objective\n- New checkpoint",
    })
    expect(
      (yield* s.messages).filter((message) => message.type === "compaction" && message.status === "running"),
    ).toHaveLength(0)
  })

  scenario("settles an abandoned compaction before delivering another manual compaction", function* (s) {
    yield* s.runPrompt("History before the crash")
    const previous = SessionMessage.ID.create()
    yield* s.bus.publish(SessionEvent.Compaction.Started, {
      sessionID,
      reason: "manual",
      inputID: previous,
    })
    yield* s.llm.push(TestLLM.text("## Objective\n- New checkpoint", "new-summary"))
    const gate = yield* s.llm.gate()
    const next = yield* s.session.compact({ sessionID })
    yield* gate.started
    expect((yield* s.messages).filter((message) => message.type === "compaction").toReversed()).toMatchObject([
      { id: previous, status: "failed", error: { type: "compaction.interrupted" } },
      { id: next.id, status: "running" },
    ])
    yield* gate.release
    yield* s.session.wait(sessionID)
  })

  scenario("durably fails local tools left running by a prior process before continuing", function* (s) {
    yield* s.admit("Recover interrupted tool")
    yield* SessionInbox.promote(s.db, s.bus, sessionID, "steer")
    const assistantMessageID = SessionMessage.ID.create()
    yield* s.bus.publish(SessionEvent.Step.Started, {
      sessionID,
      assistantMessageID,
      agent: Agent.ID.make("build"),
      model: { id: ID.make("fake-model"), providerID: Provider.ID.make("fake") },
      started: 0,
    })
    yield* s.bus.publish(SessionEvent.Tool.Input.Started, {
      sessionID,
      assistantMessageID,
      id: "call-interrupted",
      name: "echo",
    })
    yield* s.bus.publish(SessionEvent.Tool.Input.Ended, {
      sessionID,
      assistantMessageID,
      id: "call-interrupted",
      text: '{"text":"stale"}',
    })
    yield* s.bus.publish(SessionEvent.Tool.Called, {
      sessionID,
      assistantMessageID,
      id: "call-interrupted",
      input: { text: "stale" },
      executed: false,
    })
    s.requests.length = 0
    yield* s.llm.push([])
    yield* s.resume

    expect(s.requests).toHaveLength(1)
    expect(messageRoles(s.requests[0])).toEqual(["user", "assistant", "tool"])
    expect(yield* s.context).toMatchObject([
      Expected.user("Recover interrupted tool"),
      Expected.assistant({}, [
        Expected.failedTool(
          { id: "call-interrupted" },
          { error: { type: "aborted", message: "Tool execution interrupted: echo" } },
        ),
      ]),
    ])
  })

  scenario("preserves a stale subagent child session in its model-visible failure", function* (s) {
    yield* s.admit("Recover interrupted subagent")
    yield* SessionInbox.promote(s.db, s.bus, sessionID, "steer")
    const assistantMessageID = SessionMessage.ID.create()
    yield* s.bus.publish(SessionEvent.Step.Started, {
      sessionID,
      assistantMessageID,
      agent: Agent.ID.make("build"),
      model: { id: ID.make("fake-model"), providerID: Provider.ID.make("fake") },
      started: 0,
    })
    yield* s.bus.publish(SessionEvent.Tool.Input.Started, {
      sessionID,
      assistantMessageID,
      id: "call-interrupted-subagent",
      name: "subagent",
    })
    yield* s.bus.publish(SessionEvent.Tool.Input.Ended, {
      sessionID,
      assistantMessageID,
      id: "call-interrupted-subagent",
      text: '{"agent":"general"}',
    })
    yield* s.bus.publish(SessionEvent.Tool.Called, {
      sessionID,
      assistantMessageID,
      id: "call-interrupted-subagent",
      input: { agent: "general" },
      executed: false,
    })
    yield* s.db
      .update(SessionPartTable)
      .set({
        data: sql`json_set(
          ${SessionPartTable.data},
          '$.state.metadata',
          json('{"sessionID":"ses_existing_child","status":"running","internal":"private"}')
        )`,
      })
      .where(
        and(
          eq(SessionPartTable.message_id, assistantMessageID),
          eq(SessionPartTable.call_id, "call-interrupted-subagent"),
        ),
      )
      .run()
      .pipe(Effect.orDie)
    s.requests.length = 0
    yield* s.llm.push([])
    yield* s.resume

    expect(yield* s.context).toMatchObject([
      Expected.user("Recover interrupted subagent"),
      Expected.assistant({}, [
        Expected.failedTool(
          { id: "call-interrupted-subagent" },
          {
            error: {
              type: "aborted",
              message: "Tool execution interrupted: subagent (sessionID: ses_existing_child)",
            },
            metadata: { sessionID: "ses_existing_child", status: "running", internal: "private" },
          },
        ),
      ]),
    ])
    const modelResult = JSON.stringify(s.requests[0]?.messages.at(-1))
    expect(modelResult).toContain("ses_existing_child")
    expect(modelResult).not.toContain("private")
  })

  scenario("settles only unfinished tools after the latest compaction after a process crash", function* (s) {
    yield* s.admit("Recover after compaction")
    yield* SessionInbox.promote(s.db, s.bus, sessionID, "steer")
    const startStep = (assistantMessageID: SessionMessage.ID) =>
      s.bus.publish(SessionEvent.Step.Started, {
        sessionID,
        assistantMessageID,
        agent: Agent.ID.make("build"),
        model: { id: ID.make("fake-model"), providerID: Provider.ID.make("fake") },
        started: 0,
      })
    const callTool = Effect.fnUntraced(function* (assistantMessageID: SessionMessage.ID, id: string, name: string) {
      yield* s.bus.publish(SessionEvent.Tool.Input.Started, { sessionID, assistantMessageID, id, name })
      yield* s.bus.publish(SessionEvent.Tool.Input.Ended, { sessionID, assistantMessageID, id, text: "{}" })
      yield* s.bus.publish(SessionEvent.Tool.Called, { sessionID, assistantMessageID, id, input: {}, executed: true })
    })
    const old = SessionMessage.ID.create()
    yield* startStep(old)
    yield* callTool(old, "call-old", "echo")
    yield* s.bus.publish(SessionEvent.Compaction.Started, {
      sessionID,
      reason: "manual",
      inputID: SessionMessage.ID.create(),
    })
    yield* s.bus.publish(SessionEvent.Compaction.Ended, {
      sessionID,
      reason: "manual",
      text: "## Objective\n- Checkpoint",
    })
    const done = SessionMessage.ID.create()
    yield* startStep(done)
    yield* callTool(done, "call-done", "echo")
    yield* s.bus.publish(SessionEvent.Tool.Success, {
      sessionID,
      assistantMessageID: done,
      id: "call-done",
      content: [{ type: "text", text: "done" }],
      executed: true,
    })
    // Starting this step completes the previous assistant, as in a normal run.
    const crashed = SessionMessage.ID.create()
    yield* startStep(crashed)
    yield* s.bus.publish(SessionEvent.Tool.Input.Started, {
      sessionID,
      assistantMessageID: crashed,
      id: "call-streaming",
      name: "read",
    })
    yield* callTool(crashed, "call-running", "subagent")
    yield* s.db
      .update(SessionPartTable)
      .set({ data: sql`json_set(${SessionPartTable.data}, '$.state.metadata', json('{"sessionID":"ses_child"}'))` })
      .where(and(eq(SessionPartTable.message_id, crashed), eq(SessionPartTable.call_id, "call-running")))
      .run()
      .pipe(Effect.orDie)
    // An unfinished assistant behind the checkpoint is outside the history the runner settles.
    yield* s.db
      .update(SessionMessageTable)
      .set({ data: sql`json_remove(${SessionMessageTable.data}, '$.time.completed')` })
      .where(eq(SessionMessageTable.id, old))
      .run()
      .pipe(Effect.orDie)
    yield* s.llm.push([])
    yield* s.resume

    const failed = yield* s.db
      .select({ data: EventTable.data })
      .from(EventTable)
      .where(and(eq(EventTable.aggregate_id, sessionID), eq(EventTable.type, "session.tool.failed.2")))
      .orderBy(asc(EventTable.seq))
      .all()
      .pipe(Effect.orDie)
    expect(failed.map((row) => row.data)).toEqual([
      {
        sessionID,
        assistantMessageID: crashed,
        id: "call-streaming",
        error: { type: "aborted", message: "Tool execution interrupted: read" },
        executed: false,
      },
      {
        sessionID,
        assistantMessageID: crashed,
        id: "call-running",
        error: { type: "aborted", message: "Tool execution interrupted: subagent (sessionID: ses_child)" },
        metadata: { sessionID: "ses_child" },
        executed: true,
      },
    ])
    const messages = yield* s.messages
    const tools = (id: SessionMessage.ID) => {
      const message = messages.find((message) => message.id === id)
      return message?.type === "assistant"
        ? message.content.flatMap((part) => (part.type === "tool" ? [[part.id, part.state.status]] : []))
        : []
    }
    expect(tools(old)).toEqual([["call-old", "running"]])
    expect(tools(done)).toEqual([["call-done", "completed"]])
    expect(tools(crashed)).toEqual([
      ["call-streaming", "error"],
      ["call-running", "error"],
    ])
  })

  scenario("durably fails hosted tools left running by a prior process before continuing inline", function* (s) {
    yield* s.admit("Recover interrupted hosted tool")
    yield* SessionInbox.promote(s.db, s.bus, sessionID, "steer")
    const assistantMessageID = SessionMessage.ID.create()
    yield* s.bus.publish(SessionEvent.Step.Started, {
      sessionID,
      assistantMessageID,
      agent: Agent.ID.make("build"),
      model: { id: ID.make("fake-model"), providerID: Provider.ID.make("fake") },
      started: 0,
    })
    yield* s.bus.publish(SessionEvent.Tool.Input.Started, {
      sessionID,
      assistantMessageID,
      id: "call-hosted-interrupted",
      name: "web_search",
    })
    yield* s.bus.publish(SessionEvent.Tool.Input.Ended, {
      sessionID,
      assistantMessageID,
      id: "call-hosted-interrupted",
      text: '{"query":"stale"}',
    })
    yield* s.bus.publish(SessionEvent.Tool.Called, {
      sessionID,
      assistantMessageID,
      id: "call-hosted-interrupted",
      input: { query: "stale" },
      executed: true,
      native: { itemId: "call-hosted-interrupted" },
    })
    s.requests.length = 0
    yield* s.llm.push([])
    yield* s.resume

    expect(s.requests).toHaveLength(1)
    expect(messageRoles(s.requests[0])).toEqual(["user", "assistant"])
    expect(s.requests[0]?.messages[1]?.content).toMatchObject([
      {
        type: "tool-call",
        id: "call-hosted-interrupted",
        providerExecuted: true,
        native: { openai: { itemId: "call-hosted-interrupted" } },
      },
      { type: "tool-result", id: "call-hosted-interrupted", providerExecuted: true, result: { type: "error" } },
    ])
  })

  scenario("durably fails pending tool input left by a prior process before continuing", function* (s) {
    yield* s.admit("Recover interrupted tool input")
    yield* SessionInbox.promote(s.db, s.bus, sessionID, "steer")
    const assistantMessageID = SessionMessage.ID.create()
    yield* s.bus.publish(SessionEvent.Step.Started, {
      sessionID,
      assistantMessageID,
      agent: Agent.ID.make("build"),
      model: { id: ID.make("fake-model"), providerID: Provider.ID.make("fake") },
      started: 0,
    })
    yield* s.bus.publish(SessionEvent.Tool.Input.Started, {
      sessionID,
      assistantMessageID,
      id: "call-pending-interrupted",
      name: "echo",
    })
    s.requests.length = 0
    yield* s.llm.push([])
    yield* s.resume

    expect(s.requests).toHaveLength(1)
    expect(messageRoles(s.requests[0])).toEqual(["user"])
    expect(yield* s.context).toMatchObject([
      Expected.user("Recover interrupted tool input"),
      Expected.assistant({}, [Expected.failedTool({ id: "call-pending-interrupted" }, {})]),
    ])
  })

  scenario("promotes the first queued input when woken while idle", function* (s) {
    const execution = yield* SessionExecution.Service
    yield* s.session.prompt({
      sessionID,
      text: "Wait in queue",
      delivery: "queue",
      resume: false,
    })

    const stream = yield* s.llm.gate()
    yield* execution.wake(sessionID)
    yield* stream.started
    yield* stream.release

    expect(s.requests).toHaveLength(1)
    expect(userTexts(s.requests[0])).toEqual(["Wait in queue"])
  })

  scenario("retries inbox input after prompt projection rolls back", function* (s) {
    const execution = yield* SessionExecution.Service
    const defect = new Error("fail after prompt promotion")
    let fail = true
    yield* s.bus.project(SessionEvent.InboxDelivered, () => (fail ? Effect.die(defect) : Effect.void))
    yield* s.admit("Recover promoted input")

    expect(yield* s.resume.pipe(Effect.catchDefect(Effect.succeed))).toBe(defect)
    fail = false
    s.requests.length = 0
    yield* s.llm.push(TestLLM.stop())

    const stream = yield* s.llm.gate()
    yield* execution.wake(sessionID)
    yield* stream.started
    yield* stream.release

    expect(userTexts(s.requests[0])).toEqual(["Recover promoted input"])
  })

  scenario("does not strand a committed promotion when a post-commit listener defects", function* (s) {
    yield* s.bus.listen((event) =>
      event.type === SessionEvent.InboxDelivered.type ? Effect.die("fail after prompt promotion commits") : Effect.void,
    )
    yield* s.runPrompt("Run committed promotion")

    expect(s.requests).toHaveLength(1)
    expect(userTexts(s.requests[0])).toEqual(["Run committed promotion"])
  })

  scenario("adds session correlation headers to model requests", function* (s) {
    yield* s.runPrompt("Run correlated request")

    expect(s.requests[0]?.http?.headers).toEqual({
      "x-opencode-session-id": sessionID,
      "x-session-affinity": sessionID,
      "X-Session-Id": sessionID,
      "User-Agent": App.useragent(App.make()),
      "x-opencode-project": Project.ID.global,
      "x-opencode-session": sessionID,
      "x-opencode-client": "opencode",
    })
  })

  scenario("uses parent cache affinity for child model requests", function* (s) {
    const parentID = Session.ID.make("ses_runner_parent")

    yield* s.db
      .update(SessionTable)
      .set({ parent_id: parentID })
      .where(eq(SessionTable.id, sessionID))
      .run()
      .pipe(Effect.orDie)
    yield* s.runPrompt("Run child request")

    expect(s.requests[0]?.http?.headers).toMatchObject({
      "x-opencode-session-id": sessionID,
      "x-opencode-parent-session-id": parentID,
      "x-session-affinity": parentID,
      "X-Session-Id": parentID,
      "x-parent-session-id": parentID,
      "x-opencode-session": parentID,
    })
    expect(s.requests[0]?.affinity).toBe(parentID)
  })

  scenario("runs different sessions concurrently", function* (s) {
    yield* insertSession(otherSessionID)
    yield* s.admit("Run first")
    yield* s.session.prompt({
      sessionID: otherSessionID,
      text: "Run second",
      resume: false,
    })

    const stream = yield* s.llm.gate()

    const first = yield* s.resume.pipe(Effect.forkChild)
    yield* stream.started
    const second = yield* s.session.resume(otherSessionID).pipe(Effect.forkChild)
    yield* stream.started

    expect(s.requests).toHaveLength(2)
    expect(s.requests.map((request) => request.affinity)).toEqual([sessionID, otherSessionID])
    yield* stream.release
    yield* Fiber.join(first)
    yield* Fiber.join(second)
  })

  scenario("bounds 64-character session prompt cache keys", function* (s) {
    const longSessionID = Session.ID.make(`ses_${"a".repeat(64)}`)
    const otherLongSessionID = Session.ID.make(`ses_${"b".repeat(64)}`)
    yield* insertSession(longSessionID)
    yield* insertSession(otherLongSessionID)
    yield* s.session.prompt({
      sessionID: longSessionID,
      text: "Run long session",
      resume: false,
    })
    yield* s.session.prompt({
      sessionID: otherLongSessionID,
      text: "Run other long session",
      resume: false,
    })

    yield* s.session.resume(longSessionID)
    yield* s.session.resume(otherLongSessionID)

    const keys = s.requests.map((request) => request.affinity)
    expect(keys).toEqual([longSessionID.slice(4), otherLongSessionID.slice(4)])
    expect(keys.every((key) => typeof key === "string" && key.length === 64)).toBe(true)
    expect(keys[0]).not.toBe(keys[1])
  })

  scenario("fans out one failed run and allows a later retry", function* (s) {
    yield* s.admit("Retry after failure")

    yield* s.llm.push(Stream.fail(invalidRequest()))
    const stream = yield* s.llm.gate()

    const first = yield* s.resume.pipe(Effect.forkChild)
    yield* stream.started
    const second = yield* s.resume.pipe(Effect.forkChild)
    yield* Effect.yieldNow

    expect(s.requests).toHaveLength(1)
    yield* stream.release
    const [firstExit, secondExit] = yield* Effect.all([Fiber.await(first), Fiber.await(second)])
    expect(secondExit).toEqual(firstExit)

    yield* s.llm.push([])
    yield* s.resume
    expect(s.requests).toHaveLength(2)
  })

  scenario("runs a top-level call to a Code Mode tool and records it as the model sent it", function* (s) {
    const registry = yield* Tool.Service
    yield* transformTools(
      registry,
      {
        echo: {
          name: "echo",
          description: "Echo text",
          input: Schema.Struct({ text: Schema.String }),
          output: Schema.Struct({ text: Schema.String }),
          execute: ({ text }) => Effect.succeed({ output: { text }, content: text }),
        },
      },
      { namespace: "acme" },
    )
    yield* s.admit("Call echo directly")
    yield* s.llm.push(TestLLM.toolCall("call-echo", "acme.echo", { text: "hi" }), TestLLM.stop())
    yield* s.resume

    expect(yield* s.context).toMatchObject([
      Expected.user("Call echo directly"),
      Expected.assistant({}, [
        Expected.completedTool(
          { id: "call-echo", name: "acme.echo" },
          { input: { text: "hi" }, content: [Expected.text("hi")] },
        ),
      ]),
      { type: "assistant", finish: "stop" },
    ])
  })

  scenario("durably settles local tool failures before continuing", function* (s) {
    yield* s.admit("Call missing")

    yield* s.llm.push(TestLLM.toolCall("call-missing", "missing", {}), TestLLM.text("Recovered", "text-after-error"))
    yield* s.resume

    expect(s.requests).toHaveLength(2)
    expect(yield* s.context).toMatchObject([
      Expected.user("Call missing"),
      Expected.assistant({}, [
        Expected.failedTool(
          { id: "call-missing" },
          {
            error: {
              type: "tool.execution",
              message:
                'No tool named "missing" is currently available. Please use a tool from the available tool list.',
            },
          },
        ),
      ]),
      Expected.assistant({ finish: "stop" }, [Expected.text("Recovered")]),
    ])
  })

  scenario("returns unexpected local tool defects to the model and continues", function* (s) {
    yield* s.admit("Call defect")

    yield* s.llm.push(TestLLM.toolCall("call-defect", "defect", {}), TestLLM.text("Recovered", "text-after-defect"))

    yield* s.resume

    expect(s.requests).toHaveLength(2)
    expect(messageRoles(s.requests[1])).toEqual(["user", "assistant", "tool"])
    const context = yield* s.context
    expect(context).toMatchObject([
      Expected.user("Call defect"),
      Expected.assistant({}, [
        Expected.failedTool({ id: "call-defect" }, { error: { type: "unknown", message: "unexpected tool defect" } }),
      ]),
      Expected.assistant({ finish: "stop" }, [Expected.text("Recovered")]),
    ])
    const assistant = requireAssistant(context)
    expect(yield* recordedStepSettlementTypes(sessionID, assistant.id)).toEqual([
      "session.step.started.1",
      "session.tool.called.1",
      "session.tool.failed.2",
      "session.step.ended.1",
    ])
  })

  scenario("preserves each parallel Promise hook failure", function* (s) {
    const hooks = yield* PluginHooks.Service
    const calls: string[] = []
    yield* PluginPromise.fromPromise({
      id: "parallel-hook-errors",
      async setup(context) {
        await context.tool.hook("execute.before", (event) => {
          calls.push(event.id)
          if (event.id === "call-alpha") throw new Error("HOOK BLOCK ALPHA")
          if (event.id === "call-beta") throw new Error("HOOK BLOCK BETA")
        })
      },
    }).effect(host({ tool: { ...host().tool, hook: (name, callback) => hooks.register("tool", name, callback) } }))
    yield* s.admit("Run parallel guarded tools")
    yield* s.llm.push(
      TestLLM.toolCalls(
        StreamEvent.toolCall({ id: "call-alpha", name: "echo", input: { text: "alpha-block" } }),
        StreamEvent.toolCall({ id: "call-beta", name: "echo", input: { text: "beta-block" } }),
        StreamEvent.toolCall({ id: "call-ok", name: "echo", input: { text: "ok" } }),
      ),
      TestLLM.stop(),
    )
    yield* s.resume
    expect(calls).toEqual(["call-alpha", "call-beta", "call-ok"])
    expect(s.executions).toEqual(["ok"])
    expect(s.requests).toHaveLength(2)
    expect(yield* s.context).toMatchObject([
      Expected.user("Run parallel guarded tools"),
      Expected.assistant({}, [
        Expected.failedTool({ id: "call-alpha" }, { error: { message: "HOOK BLOCK ALPHA" } }),
        Expected.failedTool({ id: "call-beta" }, { error: { message: "HOOK BLOCK BETA" } }),
        Expected.completedTool({ id: "call-ok" }, { content: [{ type: "text", text: "ok" }] }),
      ]),
      { type: "assistant", finish: "stop" },
    ])
  })

  scenario("returns tool-wrapped policy blocks to the model and continues", function* (s) {
    const registry = yield* Tool.Service
    yield* transformTools(
      registry,
      {
        blocked: {
          name: "blocked",
          description: "Fail because policy blocked execution",
          input: Schema.Struct({}),
          output: Schema.Struct({}),
          execute: () =>
            Effect.fail(new Permission.BlockedError({ rules: [], permission: "blocked", resources: ["*"] })).pipe(
              Effect.mapError(() => new Tool.Error({ message: "Permission blocked" })),
            ),
        },
      },
      { codemode: false },
    )
    yield* s.admit("Call blocked")

    yield* s.llm.push(TestLLM.toolCall("call-blocked", "blocked", {}), TestLLM.stop())

    yield* s.resume

    expect(s.requests).toHaveLength(2)
    expect(yield* s.context).toMatchObject([
      Expected.user("Call blocked"),
      Expected.assistant({}, [
        Expected.failedTool({ id: "call-blocked" }, { error: { message: "Permission blocked" } }),
      ]),
      { type: "assistant", finish: "stop" },
    ])
  })

  scenario("settles a decline as the user's stop after an ordinary tool error", function* (s) {
    const registry = yield* Tool.Service
    yield* transformTools(
      registry,
      {
        failed: {
          name: "failed",
          description: "Fail normally before the declined call",
          input: Schema.Struct({}),
          output: Schema.Struct({}),
          execute: () => Effect.fail(new Tool.Error({ message: "Ordinary tool failure" })),
        },
        declined: {
          name: "declined",
          description: "Fail because the user declined approval",
          input: Schema.Struct({}),
          output: Schema.Struct({}),
          execute: () => Effect.die(new Permission.DeclinedError()),
        },
        wrapped: {
          name: "wrapped",
          description: "Fail with a decline attached to a tool error",
          input: Schema.Struct({}),
          output: Schema.Struct({}),
          execute: () =>
            Effect.fail(new Tool.Error({ message: "Wrapped decline", error: new Permission.DeclinedError() })),
        },
      },
      { codemode: false },
    )
    yield* s.admit("Call declined")

    yield* s.llm.push(
      TestLLM.toolCalls(
        StreamEvent.toolCall({ id: "call-failed", name: "failed", input: {} }),
        StreamEvent.toolCall({ id: "call-declined", name: "declined", input: {} }),
        StreamEvent.toolCall({ id: "call-wrapped", name: "wrapped", input: {} }),
      ),
    )

    const exit = yield* s.resume.pipe(Effect.exit)

    // The step still stops, but it records the user's stop first: the execution settles as an
    // interruption the user caused rather than a shutdown the next server would resume.
    expect(exit._tag).toBe("Failure")
    if (exit._tag === "Failure") expect(Cause.hasInterruptsOnly(exit.cause)).toBe(true)
    expect(s.settlements.find((settlement) => settlement.sessionID === sessionID)?.reason).toBe("user")
    const execution = yield* SessionExecution.Service
    expect(yield* execution.isActive(sessionID)).toBe(false)
    expect(s.requests).toHaveLength(1)
    expect(yield* s.context).toMatchObject([
      Expected.user("Call declined"),
      Expected.assistant({}, [
        Expected.failedTool({ id: "call-failed" }, { error: { message: "Ordinary tool failure" } }),
        Expected.failedTool(
          { id: "call-declined" },
          { error: { type: "aborted", message: "The user declined this tool call" } },
        ),
        // The decline stops the sibling that was still running, so its wrapped decline settles as interrupted.
        Expected.failedTool(
          { id: "call-wrapped" },
          { error: { type: "aborted", message: "Tool execution interrupted" } },
        ),
      ]),
    ])
  })

  scenario("settles a decline a tool error wraps", function* (s) {
    const registry = yield* Tool.Service
    yield* transformTools(
      registry,
      {
        wrapped: {
          name: "wrapped",
          description: "Fail with a decline attached to a tool error",
          input: Schema.Struct({}),
          output: Schema.Struct({}),
          execute: () =>
            Effect.fail(new Tool.Error({ message: "Wrapped decline", error: new Permission.DeclinedError() })),
        },
      },
      { codemode: false },
    )
    yield* s.admit("Call wrapped")

    yield* s.llm.push(TestLLM.toolCall("call-wrapped", "wrapped", {}))

    const exit = yield* s.resume.pipe(Effect.exit)

    expect(exit._tag).toBe("Failure")
    if (exit._tag === "Failure") expect(Cause.hasInterruptsOnly(exit.cause)).toBe(true)
    expect(s.requests).toHaveLength(1)
    expect(yield* s.context).toMatchObject([
      Expected.user("Call wrapped"),
      Expected.assistant({}, [
        Expected.failedTool(
          { id: "call-wrapped" },
          { error: { type: "aborted", message: "The user declined this tool call" } },
        ),
      ]),
    ])
  })

  scenario("returns permission corrections to the model and continues", function* (s) {
    const registry = yield* Tool.Service
    yield* transformTools(
      registry,
      {
        corrected: {
          name: "corrected",
          description: "Fail with user correction feedback",
          input: Schema.Struct({}),
          output: Schema.Struct({}),
          execute: () =>
            Effect.fail(new Permission.CorrectedError({ feedback: "Use another tool" })).pipe(
              Effect.mapError(() => new Tool.Error({ message: "Use another tool" })),
            ),
        },
      },
      { codemode: false },
    )
    yield* s.admit("Call corrected")

    yield* s.llm.push(TestLLM.toolCall("call-corrected", "corrected", {}), TestLLM.stop())

    yield* s.resume

    expect(s.requests).toHaveLength(2)
    expect(yield* s.context).toMatchObject([
      Expected.user("Call corrected"),
      Expected.assistant({}, [
        Expected.failedTool({ id: "call-corrected" }, { error: { message: "Use another tool" } }),
      ]),
      { type: "assistant", finish: "stop" },
    ])
  })

  scenario("returns configured permission denials to the model and continues", function* (s) {
    const registry = yield* Tool.Service
    yield* transformTools(registry, { permissionfail: permissionFail }, { codemode: false })
    yield* s.admit("Reject permission")
    yield* s.llm.push(TestLLM.toolCall("call-permission", "permissionfail", {}), [
      StreamEvent.finish({ reason: "stop" }),
    ])

    yield* s.resume

    expect(s.requests).toHaveLength(2)
    expect(yield* s.context).toMatchObject([
      { type: "user" },
      Expected.assistant({}, [
        Expected.failedTool(
          { id: "call-permission" },
          {
            error: {
              type: "permission.rejected",
              message: "Permission denied: edit",
            },
          },
        ),
      ]),
      { type: "assistant", finish: "stop" },
    ])
    expect(yield* recordedEventTypes(sessionID)).not.toContain("session.step.failed.1")
  })

  scenario("interrupts runner continuation when a question is cancelled", function* (s) {
    const registry = yield* Tool.Service
    yield* transformTools(
      registry,
      {
        question: {
          name: "question",
          description: "Ask the user",
          input: Schema.Struct({}),
          output: Schema.Struct({}),
          execute: () => Effect.die(new QuestionTool.CancelledError()),
        },
      },
      { codemode: false },
    )
    yield* s.admit("Ask then stop")

    yield* s.llm.push(TestLLM.toolCall("call-question", "question", {}), [])

    const run = yield* s.resume.pipe(Effect.exit, Effect.forkChild)
    const exit = yield* Fiber.join(run)

    expect(exit._tag).toBe("Failure")
    if (exit._tag === "Failure") expect(Cause.hasInterruptsOnly(exit.cause)).toBe(true)
    expect(s.requests).toHaveLength(1)
    expect(yield* s.context).toMatchObject([
      Expected.user("Ask then stop"),
      Expected.assistant({}, [
        Expected.failedTool(
          { id: "call-question" },
          { error: { type: "aborted", message: "The user dismissed this question" } },
        ),
      ]),
    ])
  })

  scenario("awaits started local tools before surfacing provider stream failure", function* (s) {
    yield* s.admit("Settle before failing")
    // Non-retryable so the step settles terminally instead of continuing after tool output.
    const failure = invalidRequest()
    const tools = yield* s.blockTools()
    yield* s.llm.push(
      TestLLM.failAfter(
        failure,
        StreamEvent.toolCall({ id: "call-before-failure", name: "echo", input: { text: "settle" } }),
      ),
    )

    const run = yield* s.resume.pipe(Effect.forkChild)
    yield* tools.started
    yield* tools.release
    expect(yield* Fiber.join(run).pipe(Effect.flip)).toBe(failure)

    const context = yield* s.context
    expect(context).toMatchObject([
      Expected.user("Settle before failing"),
      Expected.assistant({}, [
        Expected.completedTool({ id: "call-before-failure" }, { content: [Expected.text("settle")] }),
      ]),
    ])
    const assistant = requireAssistant(context)
    expect(yield* recordedStepSettlementTypes(sessionID, assistant.id)).toEqual([
      "session.step.started.1",
      "session.tool.called.1",
      "session.tool.success.2",
      "session.step.failed.1",
    ])
  })

  scenario("durably fails blocked local tools when a step is interrupted", function* (s) {
    yield* s.admit("Interrupt blocked tool")
    const tools = yield* s.blockTools()
    yield* s.llm.push(
      TestLLM.hangAfter(
        StreamEvent.toolCall({ id: "call-before-interrupt", name: "echo", input: { text: "blocked" } }),
      ),
    )

    const run = yield* s.resume.pipe(Effect.forkChild)
    yield* tools.started
    yield* s.session.interrupt(sessionID)

    expect(yield* Fiber.await(run)).toMatchObject({ _tag: "Failure" })
    yield* s.session.interrupt(sessionID)
    const context = yield* s.context
    expect(context).toMatchObject([
      Expected.user("Interrupt blocked tool"),
      Expected.assistant({}, [
        Expected.failedTool(
          { id: "call-before-interrupt" },
          { error: { type: "aborted", message: "Tool execution interrupted" } },
        ),
      ]),
    ])
    const assistant = requireAssistant(context)
    expect(yield* recordedStepSettlementTypes(sessionID, assistant.id)).toEqual([
      "session.step.started.1",
      "session.tool.called.1",
      "session.tool.failed.2",
      "session.step.failed.1",
    ])

    yield* replaySessionProjection(sessionID)

    expect(yield* s.context).toMatchObject([
      Expected.user("Interrupt blocked tool"),
      Expected.assistant({}, [Expected.failedTool({ id: "call-before-interrupt" }, {})]),
    ])
    s.requests.length = 0
    yield* s.llm.push([])
    yield* s.resume
    expect(messageRoles(s.requests[0])).toEqual(["user", "assistant", "tool"])
  })

  scenario("interrupts a blocked step without local tool execution", function* (s) {
    yield* s.admit("Interrupt provider")
    const stream = yield* s.llm.gate()

    const run = yield* s.resume.pipe(Effect.forkChild)
    yield* stream.started
    yield* s.session.interrupt(sessionID)
    const exit = yield* Fiber.await(run)

    expect(Exit.isFailure(exit) && Cause.hasInterruptsOnly(exit.cause)).toBeTrue()
    expect(s.requests).toHaveLength(1)
    expect(yield* s.context).toMatchObject([
      Expected.user("Interrupt provider"),
      { type: "assistant", finish: "error", error: { type: "aborted", message: "Step interrupted" } },
    ])
    expect(yield* recordedEventTypes(sessionID)).toContain("session.step.failed.1")
    yield* s.session.interrupt(sessionID)
  })

  scenario("durably fails blocked local tools when interrupted while awaiting settlement", function* (s) {
    yield* s.admit("Interrupt tool settlement")
    const tools = yield* s.blockTools()
    yield* s.llm.push([
      StreamEvent.reasoningStart({ id: "r1" }),
      StreamEvent.reasoningDelta({ id: "r1", text: "Plan before tool" }),
      StreamEvent.reasoningEnd({ id: "r1", native: { openai: { signature: "sig_tool_interrupt" } } }),
      StreamEvent.toolCall({
        id: "call-await-interrupt",
        name: "echo",
        input: { text: "blocked" },
        native: { openai: { thoughtSignature: "tool_sig_1" } },
      }),
      StreamEvent.finish({ reason: "tool-calls" }),
    ])
    const streamed = yield* s.bus.subscribe(SessionEvent.Step.Streamed).pipe(
      Stream.filter((event) => event.data.sessionID === sessionID),
      Stream.runHead,
      Effect.forkScoped({ startImmediately: true }),
    )

    const runner = yield* SessionRunner.Service
    const run = yield* runner.drain({ sessionID, at: { _tag: "Fresh", forced: true } }).pipe(Effect.forkChild)
    yield* tools.started
    yield* Fiber.join(streamed)
    yield* Fiber.interrupt(run)

    const exit = yield* Fiber.await(run)
    expect(Exit.isFailure(exit) && Cause.hasInterruptsOnly(exit.cause)).toBe(true)
    expect(yield* s.context).toMatchObject([
      Expected.user("Interrupt tool settlement"),
      Expected.assistant({ finish: "error", error: { type: "aborted", message: "Step interrupted" } }, [
        Expected.reasoning("Plan before tool"),
        Expected.failedTool(
          { id: "call-await-interrupt" },
          { error: { type: "aborted", message: "Tool execution interrupted" } },
        ),
      ]),
    ])
    const eventTypes = yield* recordedEventTypes(sessionID)
    expect(eventTypes.filter((type) => type === "session.tool.failed.2")).toHaveLength(1)
    expect(eventTypes.filter((type) => type === "session.step.failed.1")).toHaveLength(1)
    expect(eventTypes).not.toContain("session.step.ended.1")
    expect(eventTypes).not.toContain("session.retry.scheduled.1")
    expect(s.requests).toHaveLength(1)

    yield* s.llm.push(TestLLM.text("Resumed with signatures intact", "resumed"))
    yield* s.runPrompt("Continue after cancelling tool")
    expect(s.requests[1]?.messages).toMatchObject([
      { role: "user", content: [{ type: "text", text: "Interrupt tool settlement" }] },
      {
        role: "assistant",
        content: [
          {
            type: "reasoning",
            text: "Plan before tool",
            native: { openai: { signature: "sig_tool_interrupt" } },
          },
          {
            type: "tool-call",
            id: "call-await-interrupt",
            name: "echo",
            native: { openai: { thoughtSignature: "tool_sig_1" } },
          },
        ],
      },
      { role: "tool", content: [{ type: "tool-result", id: "call-await-interrupt" }] },
      { role: "user", content: [{ type: "text", text: "Continue after cancelling tool" }] },
    ])
  })

  scenario("keeps closed blocks and drops uncalled tool inputs when interrupted mid-stream", function* (s) {
    yield* s.admit("Interrupt mid-second-tool")
    const tools = yield* s.blockTools()
    const streamingSecond = yield* Deferred.make<void>()
    yield* s.llm.push(
      Stream.concat(
        Stream.fromIterable([
          StreamEvent.reasoningStart({ id: "r1" }),
          StreamEvent.reasoningDelta({ id: "r1", text: "Closed thought" }),
          StreamEvent.reasoningEnd({ id: "r1", native: { openai: { signature: "sig_closed" } } }),
          StreamEvent.toolCall({
            id: "call-first",
            name: "echo",
            input: { text: "first" },
            native: { openai: { thoughtSignature: "tool_sig_first" } },
          }),
          StreamEvent.toolInputStart({ id: "call-second-cut", name: "echo" }),
          StreamEvent.toolInputDelta({ id: "call-second-cut", name: "echo", text: '{"text":"half' }),
        ]),
        Stream.fromEffect(Deferred.succeed(streamingSecond, undefined)).pipe(Stream.flatMap(() => Stream.never)),
      ),
    )

    const runner = yield* SessionRunner.Service
    const run = yield* runner.drain({ sessionID, at: { _tag: "Fresh", forced: true } }).pipe(Effect.forkChild)
    yield* tools.started
    yield* Deferred.await(streamingSecond)
    yield* Fiber.interrupt(run)
    expect(Exit.isFailure(yield* Fiber.await(run))).toBe(true)

    yield* s.llm.push(TestLLM.text("Continued cleanly", "continued"))
    yield* s.runPrompt("Proceed without second tool")
    expect(s.requests[1]?.messages).toMatchObject([
      { role: "user", content: [{ type: "text", text: "Interrupt mid-second-tool" }] },
      {
        role: "assistant",
        content: [
          { type: "reasoning", text: "Closed thought", native: { openai: { signature: "sig_closed" } } },
          {
            type: "tool-call",
            id: "call-first",
            name: "echo",
            input: { text: "first" },
            native: { openai: { thoughtSignature: "tool_sig_first" } },
          },
        ],
      },
      { role: "tool", content: [{ type: "tool-result", id: "call-first" }] },
      { role: "user", content: [{ type: "text", text: "Proceed without second tool" }] },
    ])
  })

  scenario("forces a text response on an agent's configured final step", function* (s) {
    const agents = yield* Agent.Service
    yield* agents.transform((editor) =>
      editor.update(Agent.ID.make("build"), (agent) => {
        agent.steps = 2
      }),
    )
    yield* s.admit("Finish at the limit")

    yield* s.llm.push(
      TestLLM.toolCall("call-terminal", "echo", { text: "done" }),
      TestLLM.toolCall("call-forbidden", "echo", { text: "forbidden" }),
    )

    yield* s.resume

    expect(s.requests).toHaveLength(2)
    expect(s.requests[0]?.toolChoice).toBeUndefined()
    expect(s.requests[1]?.toolChoice).toBeUndefined()
    expect(s.requests[1]?.tools).toEqual(s.requests[0]?.tools)
    expect(s.requests[1]?.system).toEqual(s.requests[0]?.system)
    expect(s.requests[1]?.messages.slice(0, s.requests[0]!.messages.length)).toEqual([...s.requests[0]!.messages])
    expect(s.requests[1]?.messages.at(-1)).toMatchObject({
      role: "assistant",
      content: [{ type: "text", text: expect.stringContaining("last step") }],
    })
    expect(s.executions).toEqual(["done"])
    expect(yield* s.context).toMatchObject([
      Expected.user("Finish at the limit"),
      Expected.assistant({}, [Expected.completedTool({ id: "call-terminal" }, {})]),
      Expected.assistant({}, [
        Expected.failedTool({ id: "call-forbidden" }, { error: { message: expect.stringContaining("last step") } }),
      ]),
    ])
  })

  scenario("allows structured_output on an agent's configured final step while refusing other tools", function* (s) {
    s.experimental = new ConfigExperimental.Info({ codemode_agents: true })
    const agents = yield* Agent.Service
    yield* agents.transform((editor) =>
      editor.update(Agent.ID.make("build"), (agent) => {
        agent.steps = 2
      }),
    )
    const tools = yield* Tool.Service
    const outputs: Array<unknown> = []
    yield* transformTools(
      tools,
      {
        [CodeModeAgents.OUTPUT_TOOL]: {
          name: CodeModeAgents.OUTPUT_TOOL,
          description: "Return structured result",
          input: Schema.Struct({ answer: Schema.String }),
          output: Schema.Struct({ answer: Schema.String }),
          execute: (input) =>
            Effect.sync(() => {
              outputs.push(input)
              return { output: input, content: "recorded" }
            }),
        },
      },
      { codemode: false },
    )
    yield* s.session.setMetadata({
      sessionID,
      metadata: { [CodeModeAgents.METADATA_KEY]: { childID: sessionID, structured: true } },
    })
    yield* s.admit("Return structured result at the limit")
    yield* s.llm.push(
      TestLLM.toolCall("call-work", "echo", { text: "work" }),
      TestLLM.toolCalls(
        StreamEvent.toolCall({ id: "call-blocked", name: "echo", input: { text: "blocked" } }),
        StreamEvent.toolCall({ id: "call-output", name: CodeModeAgents.OUTPUT_TOOL, input: { answer: "final" } }),
      ),
    )

    yield* s.resume

    expect(s.requests).toHaveLength(2)
    expect(s.requests[1]?.toolChoice).toBeUndefined()
    expect(s.requests[1]?.tools).toEqual(s.requests[0]?.tools)
    expect(s.requests[1]?.messages.at(-1)).toMatchObject({
      role: "assistant",
      content: [{ type: "text", text: expect.stringContaining(CodeModeAgents.OUTPUT_TOOL) }],
    })
    expect(s.executions).toEqual(["work"])
    expect(outputs).toEqual([{ answer: "final" }])
    expect(yield* s.context).toMatchObject([
      Expected.user("Return structured result at the limit"),
      Expected.assistant({}, [Expected.completedTool({ id: "call-work" }, {})]),
      Expected.assistant({}, [
        Expected.failedTool({ id: "call-blocked" }, { error: { message: expect.stringContaining("last step") } }),
        Expected.completedTool({ id: "call-output" }, {}),
      ]),
    ])
  })

  scenario("resets the configured step allowance when steering input promotes", function* (s) {
    const agents = yield* Agent.Service
    yield* agents.transform((editor) =>
      editor.update(Agent.ID.make("build"), (agent) => {
        agent.steps = 2
      }),
    )
    yield* s.admit("Start work")

    yield* s.llm.push(
      TestLLM.toolCall("call-before-steer", "echo", { text: "before" }),
      TestLLM.toolCall("call-after-steer", "echo", { text: "after" }),
      TestLLM.stop(),
    )

    const run = yield* s.resumePaused
    yield* s.session.prompt({ sessionID, text: "Change direction" })
    yield* run.finish

    expect(s.requests).toHaveLength(3)
    expect(s.requests[1]?.toolChoice).toBeUndefined()
    expect(s.requests[1]?.tools).not.toEqual([])
    expect(s.requests[1]?.messages.at(-1)).not.toMatchObject({
      role: "assistant",
      content: [{ type: "text", text: expect.stringContaining("last step") }],
    })
    expect(s.requests[2]?.toolChoice).toBeUndefined()
    expect(s.requests[2]?.tools).toEqual(s.requests[1]?.tools)
    expect(s.requests[2]?.messages.at(-1)).toMatchObject({
      role: "assistant",
      content: [{ type: "text", text: expect.stringContaining("last step") }],
    })
    expect(s.executions).toEqual(["before", "after"])
  })

  scenario("projects provider errors as terminal assistant step failures", function* (s) {
    yield* s.llm.push(TestLLM.failAfter(providerRejected({ message: "Provider unavailable" })))

    expect((yield* s.runPrompt("Fail durably").pipe(Effect.flip)).message).toBe("Provider unavailable")

    expect(s.requests).toHaveLength(1)
    expect(yield* s.context).toMatchObject([
      Expected.user("Fail durably"),
      {
        type: "assistant",
        finish: "error",
        error: { type: "provider.invalid-request", message: "Provider unavailable" },
      },
    ])
  })

  scenario("projects provider errors emitted before assistant step start", function* (s) {
    yield* s.llm.push(TestLLM.failAfter(providerRejected({ message: "Provider unavailable" })))

    expect((yield* s.runPrompt("Fail before step").pipe(Effect.flip)).message).toBe("Provider unavailable")

    expect(s.requests).toHaveLength(1)
    expect(yield* s.context).toMatchObject([
      Expected.user("Fail before step"),
      {
        type: "assistant",
        finish: "error",
        error: { type: "provider.invalid-request", message: "Provider unavailable" },
      },
    ])
  })

  scenario("persists raw finish reasons and provider state", function* (s) {
    yield* s.llm.push(
      TestLLM.complete(
        {
          reason: "stop",
          raw: "end_turn",
          native: { openai: { responseId: "response-1", serviceTier: "priority" } },
        },
        StreamEvent.textStart({ id: "answer" }),
        StreamEvent.textDelta({ id: "answer", text: "Complete" }),
        StreamEvent.textEnd({ id: "answer" }),
      ),
    )

    yield* s.runPrompt("Keep provider finish details")

    expect(yield* s.context).toMatchObject([
      { type: "user" },
      {
        type: "assistant",
        finish: "stop",
        rawFinish: "end_turn",
        native: { responseId: "response-1", serviceTier: "priority" },
        content: [Expected.text("Complete")],
      },
    ])
  })

  scenario("projects content-filter finishes as visible terminal failures", function* (s) {
    yield* s.llm.push(
      TestLLM.complete(
        {
          reason: "content-filter",
          raw: "SAFETY",
          native: {
            openai: {
              responseId: "response-blocked",
              refusal: { category: "safety", explanation: "Prompt blocked" },
            },
          },
          usage: { nonCachedInputTokens: 8, outputTokens: 3, reasoningTokens: 1 },
        },
        StreamEvent.textStart({ id: "partial" }),
        StreamEvent.textDelta({ id: "partial", text: "Partial" }),
      ),
    )

    expect((yield* s.runPrompt("Blocked response").pipe(Effect.flip)).message).toBe("Provider blocked the response")
    expect(yield* s.context).toMatchObject([
      { type: "user" },
      {
        type: "assistant",
        finish: "content-filter",
        rawFinish: "SAFETY",
        native: {
          responseId: "response-blocked",
          refusal: { category: "safety", explanation: "Prompt blocked" },
        },
        error: { type: "provider.content-filter" },
        cost: 0,
        tokens: { input: 8, output: 2, reasoning: 1, cache: { read: 0, write: 0 } },
        content: [Expected.text("Partial")],
      },
    ])
    expect(yield* s.session.get(sessionID)).toMatchObject({
      cost: 0,
      tokens: { input: 8, output: 2, reasoning: 1, cache: { read: 0, write: 0 } },
    })
    expect(yield* recordedEventTypes(sessionID)).not.toContain("session.step.ended.1")
  })

  scenario("settles a local tool before one content-filter step failure", function* (s) {
    yield* s.admit("Tool before blocked response")
    const tools = yield* s.blockTools()
    yield* s.llm.push(
      TestLLM.complete(
        { reason: "content-filter" },
        StreamEvent.toolCall({ id: "call-before-content-filter", name: "echo", input: { text: "settled" } }),
      ),
    )

    const run = yield* s.resume.pipe(Effect.forkChild)
    yield* tools.started
    yield* tools.release
    expect((yield* Fiber.join(run).pipe(Effect.flip)).message).toBe("Provider blocked the response")

    const assistant = requireAssistant(yield* s.context)
    const events = yield* recordedStepSettlementEvents(sessionID, assistant.id)
    expect(events.map((event) => event.type)).toEqual([
      "session.step.started.1",
      "session.tool.called.1",
      "session.tool.success.2",
      "session.step.failed.1",
    ])
    expect(
      events.filter((event) => event.type.startsWith("session.step.") && event.type !== "session.step.started.1"),
    ).toHaveLength(1)
  })

  scenario("lets a retry hook retry a content-filter finish before output", function* (s) {
    const hooks = yield* PluginHooks.Service
    const retries: PluginHooks.Domains["session"]["retry"][] = []
    yield* hooks.register("session", "retry", (event) =>
      Effect.sync(() => {
        retries.push({ ...event, decision: { ...event.decision } })
        event.decision = { retry: true, delay: 0 }
      }),
    )
    yield* s.llm.push(
      TestLLM.complete({
        reason: "content-filter",
        raw: "refusal",
        detail: "Output flagged by safety filter.",
      }),
      TestLLM.text("Recovered", "content-filter-retry-before-output"),
    )

    yield* s.runPrompt("Blocked before output")

    expect(retries).toEqual([
      expect.objectContaining({
        sessionID,
        agent: "build",
        attempt: 2,
        decision: { retry: false },
        error: {
          type: "provider.content-filter",
          message: "Provider blocked the response: Output flagged by safety filter.",
        },
      }),
    ])
    expect(s.requests).toHaveLength(2)
    expect(s.requests[1]?.messages).toEqual(s.requests[0]?.messages)
    const eventTypes = yield* recordedEventTypes(sessionID)
    expect(eventTypes).toContain("session.retry.scheduled.1")
    expect(eventTypes).not.toContain("session.step.failed.1")
    const context = yield* s.context
    expect(context).toMatchObject([
      Expected.user("Blocked before output"),
      Expected.assistant({ finish: "stop" }, [Expected.text("Recovered")]),
    ])
    yield* replaySessionProjection(sessionID)
    expect((yield* s.context).filter((message) => message.type === "assistant")).toHaveLength(1)
  })

  scenario("lets a retry hook retry a content-filter finish after partial output", function* (s) {
    const hooks = yield* PluginHooks.Service
    const retries: PluginHooks.Domains["session"]["retry"][] = []
    yield* hooks.register("session", "retry", (event) =>
      Effect.sync(() => {
        retries.push({ ...event, decision: { ...event.decision } })
        event.decision = { retry: true, delay: 0 }
      }),
    )
    yield* s.llm.push(
      TestLLM.complete(
        {
          reason: "content-filter",
          raw: "SAFETY",
          detail: "Output flagged by safety filter.",
        },
        StreamEvent.textStart({ id: "partial" }),
        StreamEvent.textDelta({ id: "partial", text: "Partial" }),
      ),
      TestLLM.text("Recovered", "content-filter-retry-after-output"),
    )

    yield* s.runPrompt("Blocked after partial output")

    expect(retries).toEqual([
      expect.objectContaining({
        sessionID,
        agent: "build",
        attempt: 2,
        decision: { retry: false },
        error: {
          type: "provider.content-filter",
          message: "Provider blocked the response: Output flagged by safety filter.",
        },
      }),
    ])
    expect(s.requests).toHaveLength(2)
    expect(s.requests[1]?.messages).toMatchObject([
      { role: "user", content: [{ type: "text", text: "Blocked after partial output" }] },
    ])
    const context = yield* s.context
    expect(context).toMatchObject([
      Expected.user("Blocked after partial output"),
      Expected.assistant(
        {
          finish: "content-filter",
          rawFinish: "SAFETY",
          error: {
            type: "provider.content-filter",
            message: "Provider blocked the response: Output flagged by safety filter.",
          },
        },
        [Expected.text("Partial")],
      ),
      Expected.assistant({ finish: "stop" }, [Expected.text("Recovered")]),
    ])
    const assistants = context.filter((message) => message.type === "assistant")
    expect(new Set(assistants.map((message) => message.id)).size).toBe(2)
    const eventTypes = yield* recordedEventTypes(sessionID)
    expect(eventTypes).toContain("session.step.failed.1")
    expect(eventTypes).toContain("session.retry.scheduled.1")
    yield* replaySessionProjection(sessionID)
    expect(yield* s.context).toMatchObject(context)
  })

  scenario("preserves a settled local tool when a retry hook retries a content-filter finish", function* (s) {
    const hooks = yield* PluginHooks.Service
    const retries: PluginHooks.Domains["session"]["retry"][] = []
    yield* hooks.register("session", "retry", (event) =>
      Effect.sync(() => {
        retries.push({ ...event, decision: { ...event.decision } })
        event.decision = { retry: true, delay: 0 }
      }),
    )
    yield* s.llm.push(
      TestLLM.complete(
        { reason: "content-filter" },
        StreamEvent.toolCall({ id: "call-before-filter-retry", name: "echo", input: { text: "settled" } }),
        StreamEvent.textStart({ id: "refused-tail" }),
        StreamEvent.textDelta({ id: "refused-tail", text: "Refused tail" }),
      ),
      TestLLM.text("Recovered after tool", "content-filter-retry-after-tool"),
    )

    yield* s.runPrompt("Tool then content-filter")

    expect(retries).toEqual([
      expect.objectContaining({
        sessionID,
        decision: { retry: false },
        error: { type: "provider.content-filter", message: "Provider blocked the response" },
      }),
    ])
    expect(s.executions).toEqual(["settled"])
    expect(s.requests).toHaveLength(2)
    expect(s.requests[1]?.messages.slice(-2)).toMatchObject([
      {
        role: "assistant",
        content: [{ type: "tool-call", id: "call-before-filter-retry", name: "echo", input: { text: "settled" } }],
      },
      { role: "tool", content: [{ type: "tool-result", id: "call-before-filter-retry" }] },
    ])
    expect(JSON.stringify(s.requests[1]?.messages)).not.toContain("Refused tail")
    expect(yield* s.context).toMatchObject([
      Expected.user("Tool then content-filter"),
      Expected.assistant({ finish: "content-filter", error: { type: "provider.content-filter" } }, [
        Expected.completedTool(
          { id: "call-before-filter-retry", name: "echo" },
          { content: [Expected.text("settled")] },
        ),
        Expected.text("Refused tail"),
      ]),
      Expected.assistant({ finish: "stop" }, [Expected.text("Recovered after tool")]),
    ])
  })

  scenario("fails with StepFailedError when a retry hook leaves content-filter unretried", function* (s) {
    const hooks = yield* PluginHooks.Service
    const retries: PluginHooks.Domains["session"]["retry"][] = []
    yield* hooks.register("session", "retry", (event) =>
      Effect.sync(() => {
        retries.push({ ...event, decision: { ...event.decision } })
      }),
    )
    yield* s.llm.push(
      TestLLM.complete({
        reason: "content-filter",
        detail: "Output flagged by safety filter.",
      }),
    )

    const failure = yield* s.runPrompt("Blocked and unretried").pipe(Effect.flip)

    expect(failure).toBeInstanceOf(StepFailedError)
    expect(failure).toMatchObject({
      error: {
        type: "provider.content-filter",
        message: "Provider blocked the response: Output flagged by safety filter.",
      },
    })
    expect(retries).toEqual([
      expect.objectContaining({
        sessionID,
        attempt: 2,
        decision: { retry: false },
        error: {
          type: "provider.content-filter",
          message: "Provider blocked the response: Output flagged by safety filter.",
        },
      }),
    ])
    expect(s.requests).toHaveLength(1)
    const eventTypes = yield* recordedEventTypes(sessionID)
    expect(eventTypes).toContain("session.step.failed.1")
    expect(eventTypes).not.toContain("session.retry.scheduled.1")
  })

  scenario("does not retry a content-filter finish when a tool call was declined", function* (s) {
    const registry = yield* Tool.Service
    yield* transformTools(
      registry,
      {
        declined: {
          name: "declined",
          description: "Fail because the user declined approval",
          input: Schema.Struct({}),
          output: Schema.Struct({}),
          execute: () => Effect.die(new Permission.DeclinedError()),
        },
      },
      { codemode: false },
    )
    const hooks = yield* PluginHooks.Service
    const retries: PluginHooks.Domains["session"]["retry"][] = []
    yield* hooks.register("session", "retry", (event) =>
      Effect.sync(() => {
        retries.push({ ...event, decision: { ...event.decision } })
        event.decision = { retry: true, delay: 0 }
      }),
    )
    yield* s.llm.push(
      TestLLM.complete(
        { reason: "content-filter" },
        StreamEvent.toolCall({ id: "call-declined-filter", name: "declined", input: {} }),
      ),
      TestLLM.text("Must not run", "unused-after-decline"),
    )

    const exit = yield* s.runPrompt("Declined before content-filter").pipe(Effect.exit)

    expect(Exit.isFailure(exit) && Cause.hasInterruptsOnly(exit.cause)).toBe(true)
    expect(retries).toEqual([
      expect.objectContaining({
        sessionID,
        decision: { retry: false },
        error: { type: "provider.content-filter", message: "Provider blocked the response" },
      }),
    ])
    expect(s.requests).toHaveLength(1)
    const eventTypes = yield* recordedEventTypes(sessionID)
    expect(eventTypes).toContain("session.step.failed.1")
    expect(eventTypes).not.toContain("session.retry.scheduled.1")
    expect(yield* s.context).toMatchObject([
      Expected.user("Declined before content-filter"),
      Expected.assistant({ finish: "content-filter", error: { type: "provider.content-filter" } }, [
        Expected.failedTool(
          { id: "call-declined-filter" },
          { error: { type: "aborted", message: "The user declined this tool call" } },
        ),
      ]),
    ])
  })

  scenario("does not recover context overflow after durable assistant output", function* (s) {
    yield* s.llm.push(
      TestLLM.failAfter(
        contextOverflow("prompt too long"),
        StreamEvent.textStart({ id: "text-partial" }),
        StreamEvent.textDelta({ id: "text-partial", text: "Partial" }),
        StreamEvent.textEnd({ id: "text-partial" }),
      ),
    )
    expect((yield* s.runPrompt("Fail after output").pipe(Effect.flip)).message).toBe("prompt too long")

    expect(s.requests).toHaveLength(1)
    expect(yield* s.context).toMatchObject([
      Expected.user("Fail after output"),
      Expected.assistant({ finish: "error", error: { message: "prompt too long" } }, [Expected.text("Partial")]),
    ])
  })

  scenario("projects raw provider stream failures as terminal assistant step failures", function* (s) {
    const failure = invalidRequest()
    yield* s.llm.push(Stream.fail(failure))

    expect(yield* s.runPrompt("Fail raw stream durably").pipe(Effect.flip)).toBe(failure)
    yield* replaySessionProjection(sessionID)
    expect(yield* s.context).toMatchObject([
      Expected.user("Fail raw stream durably"),
      { type: "assistant", finish: "error", error: { type: "provider.invalid-request", message: "Invalid request" } },
    ])
  })

  for (const failure of [providerUnavailable, websocketDisconnected]) {
    scenario(`bounds jittered exponential backoff before output for ${failure.name}`, function* (s) {
      yield* s.admit("Retry transport")
      yield* s.llm.push(TestLLM.failAfter(failure()))
      yield* s.llm.push(
        Stream.fromEffect(Effect.sleep(400)).pipe(
          Stream.flatMap(() => Stream.fromIterable(TestLLM.text("Recovered", "retry-success"))),
        ),
      )

      const scheduled = yield* subscribeRetries(s)
      const run = yield* s.resume.pipe(Effect.forkChild)
      yield* Queue.take(scheduled)
      yield* TestClock.adjust("1599 millis")
      expect(s.requests).toHaveLength(1)
      yield* TestClock.adjust("1201 millis")
      yield* Fiber.join(run)

      expect(s.requests).toHaveLength(2)
      expect(s.requests[1]?.messages).toEqual(s.requests[0]?.messages)
      const eventTypes = yield* recordedEventTypes(sessionID)
      expect(eventTypes).toContain("session.retry.scheduled.1")
      expect(eventTypes.filter((type) => type === "session.step.started.1")).toHaveLength(2)
      expect(yield* s.context).toMatchObject([
        { type: "user" },
        Expected.assistant({ finish: "stop" }, [Expected.text("Recovered")]),
      ])
      yield* replaySessionProjection(sessionID)
      expect((yield* s.context).filter((message) => message.type === "assistant")).toHaveLength(1)
      const assistant = requireAssistant(yield* s.context)
      expect(DateTime.toEpochMillis(assistant.time.streamed!) - DateTime.toEpochMillis(assistant.time.created)).toBe(
        400,
      )
    })
  }

  scenario("does not start another physical attempt after interruption during retry backoff", function* (s) {
    yield* s.admit("Interrupt retry backoff")
    yield* s.llm.push(Stream.fail(providerUnavailable()), TestLLM.text("Must not run", "unused-retry"))
    const scheduled = yield* subscribeRetries(s)
    const run = yield* s.resume.pipe(Effect.forkChild)
    yield* Queue.take(scheduled)
    yield* s.session.interrupt(sessionID)
    const exit = yield* Fiber.await(run)
    expect(Exit.isFailure(exit) && Cause.hasInterruptsOnly(exit.cause)).toBe(true)
    yield* TestClock.adjust("1 minute")
    expect(s.requests).toHaveLength(1)
    const events = yield* recordedEventTypes(sessionID)
    expect(events.filter((type) => type === "session.retry.scheduled.1")).toHaveLength(1)
    expect(events).not.toContain("session.synthetic.1")
  })

  scenario("settles the retry projection when interrupted during retry backoff", function* (s) {
    yield* s.admit("Interrupt retry backoff")
    yield* s.llm.push(Stream.fail(providerUnavailable()), TestLLM.text("Must not run", "unused-retry"))
    const scheduled = yield* subscribeRetries(s)
    const run = yield* s.resume.pipe(Effect.forkChild)
    yield* Queue.take(scheduled)
    yield* s.session.interrupt(sessionID)
    yield* Fiber.await(run)

    const assistant = requireAssistant(yield* s.context)
    expect(assistant).toMatchObject({
      finish: "error",
      error: { type: "aborted", message: "Step interrupted" },
    })
    expect(assistant.retry).toBeUndefined()
    expect(assistant.time.completed).toBeDefined()
    expect(
      (yield* recordedEventTypes(sessionID)).filter((type) => type.startsWith("session.step.failed.")),
    ).toHaveLength(1)
  })

  scenario("immediately rebuilds once after explicit continuation rejection", function* (s) {
    yield* s.llm.push(Stream.fail(continuationRejected("retry-full")))
    yield* s.llm.push(TestLLM.text("Recovered", "continuation-recovery"))

    yield* s.runPrompt("Recover continuation")

    expect(s.requests).toHaveLength(2)
    expect(yield* recordedEventTypes(sessionID)).not.toContain("session.retry.scheduled.1")
    expect(yield* s.context).toMatchObject([
      { type: "user" },
      Expected.assistant({ finish: "stop" }, [Expected.text("Recovered")]),
    ])
  })

  scenario("bounds repeated continuation rejection to one immediate recovery", function* (s) {
    const failure = continuationRejected("rotate-and-retry-full")
    yield* s.llm.push(Stream.fail(failure), Stream.fail(failure))

    expect(yield* s.runPrompt("Reject continuation twice").pipe(Effect.flip)).toBe(failure)

    expect(s.requests).toHaveLength(2)
    expect(yield* recordedEventTypes(sessionID)).not.toContain("session.retry.scheduled.1")
  })

  scenario("retries an incomplete stream before output", function* (s) {
    yield* s.admit("Retry incomplete stream")
    yield* s.llm.push(Stream.fail(incompleteStream()))
    yield* s.llm.push(TestLLM.text("Recovered", "incomplete-stream-success"))

    const scheduled = yield* subscribeRetries(s)
    const run = yield* s.resume.pipe(Effect.forkChild)
    yield* Queue.take(scheduled)
    yield* TestClock.adjust("2400 millis")
    yield* Fiber.join(run)

    expect(s.requests).toHaveLength(2)
    expect(yield* s.context).toMatchObject([
      { type: "user" },
      Expected.assistant({ finish: "stop" }, [Expected.text("Recovered")]),
    ])
  })

  for (const failed of [
    { name: "before output", stream: () => Stream.fail(providerUnavailable()) },
    {
      name: "after output",
      stream: () =>
        TestLLM.failAfter(
          providerUnavailable(),
          StreamEvent.textStart({ id: "traced-partial" }),
          StreamEvent.textDelta({ id: "traced-partial", text: "Partial" }),
        ),
    },
  ])
    scenario(`marks only the retried attempt span with its attempt number ${failed.name}`, function* (s) {
      yield* s.admit("Trace retried attempt")
      yield* s.llm.push(failed.stream())
      yield* s.llm.push(TestLLM.text("Recovered", "traced-retry-success"))

      const scheduled = yield* subscribeRetries(s)
      const run = yield* s.resume.pipe(Effect.forkChild)
      yield* Queue.take(scheduled)
      yield* TestClock.adjust("2400 millis")
      yield* Fiber.join(run)

      expect(s.requests).toHaveLength(2)
      expect(
        s.spans
          .filter((span) => span.name === "SessionStep.attempt")
          .map((span) => ({
            error: span.attributes.get("error.type"),
            attempt: span.attributes.get("opencode.retry.attempt"),
          })),
      ).toEqual([
        { error: "Transport", attempt: undefined },
        { error: undefined, attempt: 2 },
      ])
    })

  scenario("retries an unknown finish before output", function* (s) {
    yield* s.admit("Retry unknown finish")
    yield* s.llm.push([StreamEvent.finish({ reason: "unknown" })])
    yield* s.llm.push(TestLLM.text("Recovered", "unknown-finish-success"))

    const scheduled = yield* subscribeRetries(s)
    const run = yield* s.resume.pipe(Effect.forkChild)
    yield* Queue.take(scheduled)
    yield* TestClock.adjust("2400 millis")
    yield* Fiber.join(run)

    expect(s.requests).toHaveLength(2)
    expect(yield* recordedEventTypes(sessionID)).toContain("session.retry.scheduled.1")
    expect(yield* s.context).toMatchObject([
      { type: "user" },
      Expected.assistant({ finish: "stop" }, [Expected.text("Recovered")]),
    ])
  })

  scenario("uses a larger provider retry-after delay", function* (s) {
    yield* s.admit("Retry rate limit")
    yield* s.llm.push(Stream.fail(rateLimited(5_000)))
    yield* s.llm.push(TestLLM.text("Recovered", "retry-after-success"))

    const scheduled = yield* subscribeRetries(s)
    const run = yield* s.resume.pipe(Effect.forkChild)
    yield* Queue.take(scheduled)
    yield* TestClock.adjust("4999 millis")
    expect(s.requests).toHaveLength(1)
    yield* TestClock.adjust("1 millis")
    yield* Fiber.join(run)
    expect(s.requests).toHaveLength(2)
  })

  scenario("caps an excessive provider retry-after delay at fifteen minutes", function* (s) {
    yield* s.admit("Retry capped rate limit")
    yield* s.llm.push(Stream.fail(rateLimited(3_600_000)))
    yield* s.llm.push(TestLLM.text("Recovered", "retry-cap-success"))

    const scheduled = yield* subscribeRetries(s)
    const run = yield* s.resume.pipe(Effect.forkChild)
    yield* Queue.take(scheduled)
    yield* TestClock.adjust("899999 millis")
    expect(s.requests).toHaveLength(1)
    yield* TestClock.adjust("1 millis")
    yield* Fiber.join(run)
    expect(s.requests).toHaveLength(2)
  })

  for (const type of ["text", "reasoning"] as const) {
    scenario(`continues ${type} after an output token limit`, function* (s) {
      const nudge =
        "Your last response hit the output token limit (stop reason: length). Do not apologize, recap, or repeat yourself. Break the remaining work into smaller pieces."
      const partial =
        type === "text"
          ? [
              StreamEvent.textStart({ id: "partial" }),
              StreamEvent.textDelta({ id: "partial", text: "Partial" }),
              StreamEvent.textEnd({ id: "partial" }),
            ]
          : [
              StreamEvent.reasoningStart({ id: "partial" }),
              StreamEvent.reasoningDelta({ id: "partial", text: "Partial" }),
              StreamEvent.reasoningEnd({ id: "partial" }),
            ]
      yield* s.llm.push(TestLLM.complete({ reason: "length" }, ...partial), TestLLM.text("Finished", "finished"))

      yield* s.runPrompt("Complete the response")

      expect(s.requests).toHaveLength(2)
      expect(s.requests[1]?.messages.at(-2)).toMatchObject({
        role: "assistant",
        content: [expect.objectContaining({ text: "Partial" })],
      })
      expect(s.requests[1]?.messages.at(-1)).toMatchObject({
        role: "user",
        content: [{ type: "text", text: nudge }],
      })
      expect(yield* s.context).toMatchObject([
        { type: "user" },
        Expected.assistant({ finish: "length" }, [
          type === "text" ? Expected.text("Partial") : Expected.reasoning("Partial"),
        ]),
        { type: "synthetic", text: nudge },
        Expected.assistant({ finish: "stop" }, [Expected.text("Finished")]),
      ])
      expect(yield* recordedEventTypes(sessionID)).not.toContain("session.retry.scheduled.1")
    })
  }

  scenario("compacts when the provider cuts an oversized prompt to its window and replies with nothing", function* (s) {
    // Xiaomi MiMo answers an oversized prompt with HTTP 200, finish "length", no output, and a prompt count that fills
    // the window instead of rejecting it.
    s.currentModel = recoveryModel
    yield* s.llm.push(
      TestLLM.complete({
        reason: "length",
        usage: { inputTokens: 199_994, nonCachedInputTokens: 199_994, outputTokens: 0 },
      }),
      TestLLM.text("## Objective\n- summary", "summary"),
      TestLLM.text("Done", "done"),
    )

    yield* s.runPrompt("Large prompt")

    expect(s.requests).toHaveLength(3)
    expect(userTexts(s.requests[1]).at(-1)).toContain("Summarize only what the user and the assistant said and did")
    expect((yield* s.messages).filter((message) => message.type === "compaction")).toMatchObject([
      { status: "completed" },
    ])
    expect((yield* s.context).at(-1)).toMatchObject(Expected.assistant({ finish: "stop" }, [Expected.text("Done")]))
  })

  for (const tools of ["hosted", "unfinished"] as const) {
    scenario(`caps output token limit continuations and resets for new input (${tools})`, function* (s) {
      const toolEvents =
        tools === "hosted"
          ? [
              hostedCall("hosted-search", "Search"),
              StreamEvent.toolResult({
                id: "hosted-search",
                name: "web_search",
                providerExecuted: true,
                result: { type: "json", value: [] },
              }),
            ]
          : [
              StreamEvent.toolInputStart({ id: "call-incomplete", name: "echo" }),
              StreamEvent.toolInputDelta({ id: "call-incomplete", name: "echo", text: '{"text":"partial' }),
            ]
      const truncated = () =>
        TestLLM.complete(
          { reason: "length" },
          ...toolEvents,
          StreamEvent.textStart({ id: "partial" }),
          StreamEvent.textDelta({ id: "partial", text: "Partial" }),
          StreamEvent.textEnd({ id: "partial" }),
        )
      const syntheticCount = s.context.pipe(
        Effect.map((messages) => messages.filter((message) => message.type === "synthetic").length),
      )
      const expectedNudges = (count: number) => (tools === "hosted" ? count : 0)
      yield* s.llm.push(...Array.from({ length: 3 }, truncated))

      expect(yield* s.runPrompt("Keep going").pipe(Effect.flip)).toMatchObject({ error: { type: "output-limit" } })
      expect(s.requests).toHaveLength(3)
      expect(yield* syntheticCount).toBe(expectedNudges(2))
      expect(s.executions).toEqual([])

      yield* replaySessionProjection(sessionID)
      yield* s.llm.push(truncated())
      expect(yield* s.resume.pipe(Effect.flip)).toMatchObject({ error: { type: "output-limit" } })
      expect(s.requests).toHaveLength(4)
      expect(yield* syntheticCount).toBe(expectedNudges(2))

      yield* s.llm.push(truncated(), TestLLM.text("Finished", "finished"))
      yield* s.runPrompt("Try a new response")
      expect(s.requests).toHaveLength(6)
      expect(yield* syntheticCount).toBe(expectedNudges(3))
    })
  }

  scenario("retries an incomplete stream cleanly from the prompt when no tool ran", function* (s) {
    const failure = incompleteStream()
    yield* s.admit("Continue partial output")
    yield* s.llm.push(
      TestLLM.failAfter(
        failure,
        StreamEvent.textStart({ id: "partial-rate-limit" }),
        StreamEvent.textDelta({ id: "partial-rate-limit", text: "Partial" }),
      ),
    )
    yield* s.llm.push(TestLLM.text("Recovered", "continued-text"))

    const scheduled = yield* subscribeRetries(s)
    const run = yield* s.resume.pipe(Effect.forkChild)
    yield* Queue.take(scheduled)
    yield* TestClock.adjust("2400 millis")
    yield* Fiber.join(run)

    expect(s.requests).toHaveLength(2)
    expect(s.requests[1]?.messages).toMatchObject([
      { role: "user", content: [{ type: "text", text: "Continue partial output" }] },
    ])
    const context = yield* s.context
    expect(context).toMatchObject([
      Expected.user("Continue partial output"),
      Expected.assistant({ finish: "error", error: { type: "provider.invalid-output" } }, [Expected.text("Partial")]),
      Expected.assistant({ finish: "stop" }, [Expected.text("Recovered")]),
    ])
    const assistants = context.filter((message) => message.type === "assistant")
    expect(new Set(assistants.map((message) => message.id)).size).toBe(2)
    expect(context.some((message) => message.type === "synthetic")).toBe(false)
    expect(yield* recordedEventTypes(sessionID)).toContain("session.retry.scheduled.1")
    yield* replaySessionProjection(sessionID)
    expect(yield* s.context).toMatchObject(context)
  })

  scenario("retries an unknown finish cleanly after observable text when no tool ran", function* (s) {
    yield* s.admit("Continue unknown finish")
    yield* s.llm.push([
      StreamEvent.textStart({ id: "unknown-partial" }),
      StreamEvent.textDelta({ id: "unknown-partial", text: "Partial" }),
      StreamEvent.textEnd({ id: "unknown-partial" }),
      StreamEvent.finish({ reason: "unknown" }),
    ])
    yield* s.llm.push(TestLLM.text("Recovered", "unknown-continuation"))

    const scheduled = yield* subscribeRetries(s)
    const run = yield* s.resume.pipe(Effect.forkChild)
    yield* Queue.take(scheduled)
    yield* TestClock.adjust("2400 millis")
    yield* Fiber.join(run)

    expect(s.requests).toHaveLength(2)
    expect(s.requests[1]?.messages).toMatchObject([
      { role: "user", content: [{ type: "text", text: "Continue unknown finish" }] },
    ])
    expect(yield* s.context).toMatchObject([
      { type: "user" },
      Expected.assistant({ finish: "error" }, [Expected.text("Partial")]),
      Expected.assistant({ finish: "stop" }, [Expected.text("Recovered")]),
    ])
  })

  scenario("retries after a mid-stream rate limit honoring retry-after without partial text", function* (s) {
    yield* s.admit("Continue after rate limit")
    yield* s.llm.push(
      TestLLM.failAfter(
        rateLimited(5_000),
        StreamEvent.textStart({ id: "rate-limited-partial" }),
        StreamEvent.textDelta({ id: "rate-limited-partial", text: "Partial" }),
      ),
    )
    yield* s.llm.push(TestLLM.text("Recovered", "rate-limit-continuation"))

    const scheduled = yield* subscribeRetries(s)
    const run = yield* s.resume.pipe(Effect.forkChild)
    yield* Queue.take(scheduled)
    yield* TestClock.adjust("4999 millis")
    expect(s.requests).toHaveLength(1)
    yield* TestClock.adjust("1 millis")
    yield* Fiber.join(run)

    expect(s.requests).toHaveLength(2)
    expect(s.requests[1]?.messages).toMatchObject([
      { role: "user", content: [{ type: "text", text: "Continue after rate limit" }] },
    ])
    expect(yield* recordedEventTypes(sessionID)).toContain("session.retry.scheduled.1")
    expect(yield* s.context).toMatchObject([
      Expected.user("Continue after rate limit"),
      Expected.assistant({ finish: "error", error: { type: "provider.rate-limit" } }, [Expected.text("Partial")]),
      Expected.assistant({ finish: "stop" }, [Expected.text("Recovered")]),
    ])
  })

  scenario("retries after an unrecognized mid-stream provider failure when no tool ran", function* (s) {
    const failure = new AIError({
      reason: new AIError.Provider({ problem: "unknown", message: "Provider returned error" }),
    })
    yield* s.admit("Continue after unknown failure")
    yield* s.llm.push(
      TestLLM.failAfter(
        failure,
        StreamEvent.textStart({ id: "unknown-failure-partial" }),
        StreamEvent.textDelta({ id: "unknown-failure-partial", text: "Partial" }),
      ),
    )
    yield* s.llm.push(TestLLM.text("Recovered", "unknown-failure-continuation"))

    const scheduled = yield* subscribeRetries(s)
    const run = yield* s.resume.pipe(Effect.forkChild)
    yield* Queue.take(scheduled)
    yield* TestClock.adjust("2400 millis")
    yield* Fiber.join(run)

    expect(s.requests).toHaveLength(2)
    expect(s.requests[1]?.messages).toMatchObject([
      { role: "user", content: [{ type: "text", text: "Continue after unknown failure" }] },
    ])
    expect(yield* s.context).toMatchObject([
      Expected.user("Continue after unknown failure"),
      Expected.assistant({ finish: "error", error: { type: "provider.unknown" } }, [Expected.text("Partial")]),
      Expected.assistant({ finish: "stop" }, [Expected.text("Recovered")]),
    ])
  })

  scenario("drops interrupted reasoning and retries cleanly without continuation prompt", function* (s) {
    yield* s.admit("Continue interrupted reasoning")
    yield* s.llm.push(
      TestLLM.failAfter(
        incompleteStream(),
        StreamEvent.reasoningStart({ id: "partial-reasoning" }),
        StreamEvent.reasoningDelta({ id: "partial-reasoning", text: "Partial thought" }),
      ),
    )
    yield* s.llm.push(TestLLM.text("Recovered", "reasoning-recovery"))

    const scheduled = yield* subscribeRetries(s)
    const run = yield* s.resume.pipe(Effect.forkChild)
    yield* Queue.take(scheduled)
    yield* TestClock.adjust("2400 millis")
    yield* Fiber.join(run)

    expect(s.requests[1]?.messages).toMatchObject([
      { role: "user", content: [{ type: "text", text: "Continue interrupted reasoning" }] },
    ])
    expect(yield* s.context).toMatchObject([
      { type: "user" },
      Expected.assistant({ finish: "error" }, [Expected.reasoning("Partial thought")]),
      Expected.assistant({ finish: "stop" }, [Expected.text("Recovered")]),
    ])
  })

  for (const failure of [streamDisconnected, websocketDisconnected]) {
    scenario(`retries cleanly after ${failure.name} during reasoning`, function* (s) {
      yield* s.admit("Recover disconnected reasoning")
      yield* s.llm.push(
        TestLLM.failAfter(
          failure(),
          StreamEvent.reasoningStart({
            id: "disconnected-reasoning",
            native: {
              openai: { itemId: "rs_disconnected", reasoningEncryptedContent: "encrypted-state" },
            },
          }),
        ),
      )
      yield* s.llm.push(TestLLM.text("Recovered", "reasoning-transport-recovery"))

      const scheduled = yield* subscribeRetries(s)
      const run = yield* s.resume.pipe(Effect.forkChild)
      yield* Queue.take(scheduled)
      yield* TestClock.adjust("2400 millis")
      yield* Fiber.join(run)

      expect(s.requests).toHaveLength(2)
      expect(yield* recordedEventTypes(sessionID)).toContain("session.retry.scheduled.1")
      expect(s.requests[1]?.messages).toMatchObject([
        { role: "user", content: [{ type: "text", text: "Recover disconnected reasoning" }] },
      ])
      expect(yield* s.context).toMatchObject([
        { type: "user" },
        Expected.assistant({ finish: "error" }, [
          {
            type: "reasoning",
            text: "",
            native: { itemId: "rs_disconnected", reasoningEncryptedContent: "encrypted-state" },
          },
        ]),
        Expected.assistant({ finish: "stop" }, [Expected.text("Recovered")]),
      ])
    })
  }

  scenario("retries an incomplete stream from a settled local tool", function* (s) {
    yield* s.admit("Continue after tool")
    yield* s.llm.push(
      TestLLM.failAfter(
        incompleteStream(),
        StreamEvent.toolCall({ id: "call-before-close", name: "echo", input: { text: "settled" } }),
      ),
    )
    yield* s.llm.push(TestLLM.text("Recovered", "tool-recovery"))

    const scheduled = yield* subscribeRetries(s)
    const run = yield* s.resume.pipe(Effect.forkChild)
    yield* Queue.take(scheduled)
    yield* TestClock.adjust("2400 millis")
    yield* Fiber.join(run)

    expect(s.executions).toEqual(["settled"])
    expect(s.requests[1]?.messages.slice(-2)).toMatchObject([
      {
        role: "assistant",
        content: [{ type: "tool-call", id: "call-before-close", name: "echo", input: { text: "settled" } }],
      },
      { role: "tool", content: [{ type: "tool-result", id: "call-before-close" }] },
    ])
  })

  scenario("retries an incomplete stream from a settled local tool defect", function* (s) {
    yield* s.admit("Continue after tool defect")
    yield* s.llm.push(
      TestLLM.failAfter(
        incompleteStream(),
        StreamEvent.toolCall({ id: "call-defect-before-close", name: "defect", input: {} }),
      ),
    )
    yield* s.llm.push(TestLLM.text("Recovered", "tool-defect-recovery"))

    const scheduled = yield* subscribeRetries(s)
    const run = yield* s.resume.pipe(Effect.forkChild)
    yield* Queue.take(scheduled)
    yield* TestClock.adjust("2400 millis")
    yield* Fiber.join(run)

    expect(messageRoles(s.requests[1])).toEqual(["user", "assistant", "tool"])
    expect(yield* s.context).toMatchObject([
      { type: "user" },
      Expected.assistant({}, [
        Expected.failedTool(
          { id: "call-defect-before-close" },
          { error: { type: "unknown", message: "unexpected tool defect" } },
        ),
      ]),
      Expected.assistant({ finish: "stop" }, [Expected.text("Recovered")]),
    ])
  })

  scenario(
    "shares retry accounting and assistant identity across transparent retries and retries after output",
    function* (s) {
      const scheduled = yield* subscribeRetries(s)
      yield* s.admit("Mix retry paths")
      const failure = incompleteStream()
      const partial = TestLLM.failAfter(
        failure,
        StreamEvent.textStart({ id: "mixed-partial" }),
        StreamEvent.textDelta({ id: "mixed-partial", text: "Partial" }),
      )
      // Alternate transparent failures and failures after output until the retry allowance is spent.
      const outcomes = RETRY_GAPS.map((_, index) => (index % 2 === 0 ? Stream.fail(failure) : partial))
      yield* s.llm.push(...outcomes, partial)
      const run = yield* s.resume.pipe(Effect.forkChild)
      const identities: SessionMessage.ID[] = []
      for (const delay of RETRY_GAPS_MAX) {
        identities.push(yield* Queue.take(scheduled))
        yield* TestClock.adjust(delay)
      }
      expect(yield* Fiber.join(run).pipe(Effect.flip)).toBe(failure)
      expect(s.requests).toHaveLength(RETRY_GAPS.length + 1)
      // A transparent retry keeps the assistant identity; a retry after output starts a new one.
      for (const [index, identity] of identities.entries()) {
        if (index === 0) continue
        if (index % 2 === 1) expect(identity).toBe(identities[index - 1])
        else expect(identity).not.toBe(identities[index - 1])
      }
      const partials = outcomes.filter((outcome) => outcome === partial).length
      const messages = yield* s.context
      expect(messages.filter((message) => message.type === "assistant")).toHaveLength(partials + 1)
      expect(messages.filter((message) => message.type === "synthetic")).toHaveLength(0)
      const events = yield* recordedEventTypes(sessionID)
      expect(events.filter((type) => type === "session.retry.scheduled.1")).toHaveLength(RETRY_GAPS.length)
      expect(events.filter((type) => type === "session.step.failed.1")).toHaveLength(partials + 1)
    },
  )

  scenario("stops incomplete stream retries once the retry allowance is spent", function* (s) {
    yield* s.admit("Exhaust partial continuations")
    const failure = incompleteStream()
    yield* s.llm.always(
      TestLLM.failAfter(
        failure,
        StreamEvent.textStart({ id: "partial-exhaustion" }),
        StreamEvent.textDelta({ id: "partial-exhaustion", text: "Partial" }),
      ),
    )

    const scheduled = yield* subscribeRetries(s)
    const run = yield* s.resume.pipe(Effect.forkChild)
    for (const delay of RETRY_GAPS_MAX) {
      yield* Queue.take(scheduled)
      yield* TestClock.adjust(delay)
    }
    expect(yield* Fiber.join(run).pipe(Effect.flip)).toBe(failure)
    expect(s.requests).toHaveLength(RETRY_GAPS.length + 1)
    const context = yield* s.context
    expect(context.filter((message) => message.type === "assistant")).toHaveLength(RETRY_GAPS.length + 1)
    expect(context.filter((message) => message.type === "synthetic")).toHaveLength(0)

    yield* s.llm.always(TestLLM.text("Continued after exhaustion", "after-exhaustion"))
    yield* s.runPrompt("Continue please")
    expect(s.requests.at(-1)?.messages).toMatchObject([
      { role: "user", content: [{ type: "text", text: "Exhaust partial continuations" }] },
      { role: "user", content: [{ type: "text", text: "Continue please" }] },
    ])
  })

  scenario("stops once the retry allowance is spent", function* (s) {
    yield* s.admit("Exhaust retries")
    const failure = providerUnavailable()
    yield* s.llm.always(Stream.fail(failure))

    const scheduled = yield* subscribeRetries(s)
    const run = yield* s.resume.pipe(Effect.forkChild)
    for (const delay of RETRY_GAPS_MAX) {
      yield* Queue.take(scheduled)
      yield* TestClock.adjust(delay)
    }
    expect(yield* Fiber.join(run).pipe(Effect.flip)).toBe(failure)
    expect(s.requests).toHaveLength(RETRY_GAPS.length + 1)

    const retries = yield* s.db
      .select({ data: EventTable.data })
      .from(EventTable)
      .where(eq(EventTable.type, "session.retry.scheduled.1"))
      .orderBy(asc(EventTable.seq))
      .all()
      .pipe(Effect.orDie)
    // Each scheduled time falls within the jittered cumulative window for that retry.
    expect(retries).toHaveLength(RETRY_GAPS.length)
    let elapsed = 0
    for (const [index, gap] of RETRY_GAPS.entries()) {
      elapsed += gap
      expect(retries[index]?.data.at).toBeGreaterThanOrEqual(elapsed * 0.8)
      expect(retries[index]?.data.at).toBeLessThanOrEqual(elapsed * 1.2)
    }
    expect((yield* recordedEventTypes(sessionID)).filter((type) => type === "session.step.started.1")).toHaveLength(
      RETRY_GAPS.length + 1,
    )
    const assistant = requireAssistant(yield* s.context)
    expect(yield* recordedStepSettlementEvents(sessionID, assistant.id)).toMatchObject([
      ...RETRY_GAPS.map(() => ({ type: "session.step.started.1" })),
      { type: "session.step.started.1" },
      { type: "session.step.failed.1" },
    ])
  })

  scenario("retries a model call without consuming the logical agent step", function* (s) {
    const agents = yield* Agent.Service
    yield* agents.transform((editor) =>
      editor.update(Agent.ID.make("build"), (agent) => {
        agent.steps = 2
      }),
    )
    yield* s.admit("Retry without consuming a step")
    const failure = providerUnavailable()
    yield* s.llm.push(Stream.fail(failure))
    yield* s.llm.push(TestLLM.toolCall("call-after-retry", "echo", { text: "recovered" }), TestLLM.stop())

    const scheduled = yield* subscribeRetries(s)
    const run = yield* s.resume.pipe(Effect.forkChild)
    yield* Queue.take(scheduled)
    yield* TestClock.adjust("2400 millis")
    yield* Fiber.join(run)

    expect(s.requests).toHaveLength(3)
    expect(s.requests[0]?.toolChoice).toBeUndefined()
    expect(s.requests[0]?.tools.map((tool) => tool.name)).toContain("echo")
    expect(s.requests[1]?.toolChoice).toBeUndefined()
    expect(s.requests[1]?.tools.map((tool) => tool.name)).toContain("echo")
    expect(s.requests[1]?.messages.at(-1)).not.toMatchObject({
      role: "assistant",
      content: [{ type: "text", text: expect.stringContaining("last step") }],
    })
    expect(s.requests[2]?.toolChoice).toBeUndefined()
    expect(s.requests[2]?.tools).toEqual(s.requests[1]?.tools)
    expect(s.requests[2]?.messages.at(-1)).toMatchObject({
      role: "assistant",
      content: [{ type: "text", text: expect.stringContaining("last step") }],
    })
    expect(s.executions).toEqual(["recovered"])
    const eventTypes = yield* recordedEventTypes(sessionID)
    expect(eventTypes.filter((type) => type === "session.step.started.1")).toHaveLength(3)
    expect(eventTypes.filter((type) => type === "session.retry.scheduled.1")).toHaveLength(1)
    expect((yield* s.context).filter((message) => message.type === "assistant")).toHaveLength(2)
  })

  scenario("does not retry non-eligible provider failures", function* (s) {
    const failure = invalidRequest()
    yield* s.llm.push(Stream.fail(failure))

    expect(yield* s.runPrompt("Do not retry").pipe(Effect.flip)).toBe(failure)
    expect(s.requests).toHaveLength(1)
    expect(yield* recordedEventTypes(sessionID)).not.toContain("session.retry.scheduled.1")
  })

  scenario("records OpenCode Console's Go usage limit 429 as a typed step failure without retrying", function* (s) {
    // The exact refusal Console sends a Go subscriber at a limit.
    const body = JSON.stringify({
      type: "error",
      error: { type: "GoUsageLimitError", message: "Go usage limit exceeded" },
      metadata: { workspace: "wrk_go_limit", limitName: "5 hour" },
    })
    const failure = yield* httpFailure({
      baseURL: "https://opencode.ai/inference/go/openai/v1",
      status: 429,
      headers: { "retry-after": "3600" },
      body,
    })
    yield* s.llm.push(Stream.fail(failure))

    expect(yield* s.runPrompt("Hit the Go limit").pipe(Effect.flip)).toBe(failure)
    expect(s.requests).toHaveLength(1)
    expect(yield* recordedEventTypes(sessionID)).not.toContain("session.retry.scheduled.1")
    const assistant = requireAssistant(yield* s.context)
    expect(yield* recordedStepSettlementEvents(sessionID, assistant.id)).toMatchObject([
      { type: "session.step.started.1" },
      {
        type: "session.step.failed.1",
        data: {
          error: {
            type: "provider.go-limit",
            message:
              "OpenCode Go 5 hour usage limit reached. Switch to a free model, or turn on Extra Usage on the Go page in OpenCode Console to keep going.",
            status: 429,
            response: { body },
            retryAfterMs: 3_600_000,
          },
        },
      },
    ])
  })

  scenario("settles malformed streamed tool input before the provider failure", function* (s) {
    const failure = new AIError({
      reason: new AIError.InvalidOutput({ message: "Invalid JSON input for tool call echo" }),
    })
    yield* s.llm.push(
      TestLLM.failAfter(
        failure,
        StreamEvent.toolInputStart({ id: "call-malformed", name: "echo" }),
        StreamEvent.toolInputDelta({ id: "call-malformed", name: "echo", text: '{"text":"partial' }),
      ),
    )

    expect(yield* s.runPrompt("Call a malformed tool").pipe(Effect.flip)).toBe(failure)
    const assistant = requireAssistant(yield* s.context)

    yield* s.llm.push(TestLLM.stop())
    yield* s.runPrompt("Continue")

    expect(yield* recordedStepSettlementEvents(sessionID, assistant.id)).toMatchObject([
      { type: "session.step.started.1" },
      {
        type: "session.tool.failed.2",
        data: {
          id: "call-malformed",
          error: { type: "provider.invalid-output", message: "Invalid JSON input for tool call echo" },
        },
      },
      {
        type: "session.step.failed.1",
        data: { error: { type: "provider.invalid-output", message: "Invalid JSON input for tool call echo" } },
      },
    ])
  })

  scenario("settles unfinished tool input after an output limit", function* (s) {
    yield* s.llm.push(
      TestLLM.complete(
        { reason: "length" },
        StreamEvent.toolInputStart({ id: "call-empty", name: "echo" }),
        StreamEvent.toolInputStart({ id: "call-incomplete", name: "echo" }),
        StreamEvent.toolInputDelta({ id: "call-incomplete", name: "echo", text: '{"text":"partial' }),
      ),
      TestLLM.stop(),
    )

    yield* s.runPrompt("Recover unfinished tool input")

    expect(s.requests).toHaveLength(2)
    expect(s.executions).toEqual([])
    expect((yield* s.context).some((message) => message.type === "synthetic")).toBe(false)
    expect(requireAssistant(yield* s.context).content).toMatchObject([
      {
        type: "tool",
        id: "call-empty",
        executed: false,
        state: {
          status: "error",
          input: {},
          error: {
            type: "tool.input-incomplete",
            message:
              "The tool call was not executed because the output token limit (stop reason: length) was reached before you could complete the arguments. Break large payloads into smaller tool calls and reissue the call with complete arguments.",
          },
        },
      },
      {
        type: "tool",
        id: "call-incomplete",
        executed: false,
        state: {
          status: "error",
          input: {},
          error: {
            type: "tool.input-incomplete",
            message: expect.stringContaining('Input excerpt (first 16 of 16 characters):\n{"text":"partial'),
          },
        },
      },
    ])
  })

  for (const finish of ["tool-calls", "length"] as const) {
    scenario(`continues malformed local tool input with a bounded excerpt (${finish})`, function* (s) {
      const marker = "raw-malformed-marker"
      const raw = `{"text":"${marker}${"x".repeat(3000)}omitted-marker`
      const guidance =
        finish === "length"
          ? "The tool call was not executed because the output token limit (stop reason: length) was reached before you could complete the arguments. Break large payloads into smaller tool calls and reissue the call with complete arguments."
          : "The tool input could not be parsed as JSON, so the call was not executed. Reissue the call with valid JSON arguments."
      const message = [
        guidance,
        "",
        `Input excerpt (first 2048 of ${raw.length} characters):`,
        raw.slice(0, 2048),
        "[truncated]",
      ].join("\n")
      yield* s.llm.push(
        TestLLM.complete(
          { reason: finish },
          StreamEvent.toolInputStart({ id: "call-malformed", name: "echo" }),
          StreamEvent.toolInputDelta({ id: "call-malformed", name: "echo", text: raw }),
          StreamEvent.toolInputEnd({ id: "call-malformed", name: "echo" }),
          StreamEvent.toolInputError({
            id: "call-malformed",
            name: "echo",
            raw,
          }),
        ),
        TestLLM.stop(),
      )

      yield* s.runPrompt("Recover malformed tool input")

      expect(s.requests).toHaveLength(2)
      expect(s.executions).toEqual([])
      expect(JSON.stringify(s.requests[1])).toContain(marker)
      expect(JSON.stringify(s.requests[1])).not.toContain("omitted-marker")
      expect((yield* s.context).some((message) => message.type === "synthetic")).toBe(false)
      expect(s.requests[1]?.messages).toEqual(
        expect.arrayContaining([
          expect.objectContaining({
            role: "assistant",
            content: expect.arrayContaining([
              expect.objectContaining({ type: "tool-call", id: "call-malformed", name: "echo", input: {} }),
            ]),
          }),
          expect.objectContaining({
            role: "tool",
            content: expect.arrayContaining([
              expect.objectContaining({
                type: "tool-result",
                id: "call-malformed",
                result: expect.objectContaining({
                  type: "error",
                  value: expect.objectContaining({
                    error: expect.objectContaining({
                      message,
                    }),
                  }),
                }),
              }),
            ]),
          }),
        ]),
      )
      const context = yield* s.context
      const failed = context.find(
        (message): message is SessionMessage.Assistant =>
          message.type === "assistant" && message.content.some((item) => item.type === "tool"),
      )
      expect(failed).toMatchObject({
        content: [
          Expected.failedTool(
            { id: "call-malformed", executed: false },
            {
              input: {},
              error: {
                type: finish === "length" ? "tool.input-incomplete" : "tool.input-json",
                message,
              },
            },
          ),
        ],
      })
      if (!failed) throw new Error("Malformed tool assistant missing")
      expect(failed.error).toBeUndefined()
      expect(yield* recordedStepSettlementTypes(sessionID, failed.id)).toEqual([
        "session.step.started.1",
        "session.tool.failed.2",
        "session.step.ended.1",
      ])

      const durable = yield* s.db
        .select({ type: EventTable.type, data: EventTable.data })
        .from(EventTable)
        .where(eq(EventTable.aggregate_id, sessionID))
        .all()
        .pipe(Effect.orDie)
      expect(durable.find((event) => event.type === "session.tool.input.ended.1")?.data).toMatchObject({
        id: "call-malformed",
        text: raw,
      })
    })
  }

  scenario("settles a valid sibling before recovering malformed tool input", function* (s) {
    yield* s.admit("Run parallel tools")
    const tools = yield* s.blockTools()
    yield* s.llm.push(
      TestLLM.toolCalls(
        StreamEvent.toolCall({ id: "call-valid", name: "echo", input: { text: "valid" } }),
        StreamEvent.toolInputError({
          id: "call-malformed",
          name: "echo",
          raw: '{"text":"partial',
        }),
      ),
      TestLLM.stop(),
    )

    const run = yield* s.resume.pipe(Effect.forkChild)
    yield* tools.started
    expect(s.requests).toHaveLength(1)
    yield* tools.release
    yield* Fiber.join(run)

    expect(s.requests).toHaveLength(2)
    expect(s.executions).toEqual(["valid"])
    const request = s.requests[1]
    if (!request) throw new Error("Malformed recovery request missing")
    expect(request.messages.flatMap((message) => (message.role === "tool" ? message.content : []))).toEqual(
      expect.arrayContaining([
        expect.objectContaining({ id: "call-valid", type: "tool-result" }),
        expect.objectContaining({ id: "call-malformed", type: "tool-result" }),
      ]),
    )
  })

  scenario("does not recover malformed input after sibling execution is interrupted", function* (s) {
    yield* s.admit("Interrupt malformed recovery")
    const tools = yield* s.blockTools()
    yield* s.llm.push(
      TestLLM.toolCalls(
        StreamEvent.toolCall({ id: "call-valid", name: "echo", input: { text: "blocked" } }),
        StreamEvent.toolInputError({
          id: "call-malformed",
          name: "echo",
          raw: '{"text":"partial',
        }),
      ),
    )

    const run = yield* s.resume.pipe(Effect.forkChild)
    yield* tools.started
    while (
      !(yield* s.context).some(
        (message) =>
          message.type === "assistant" &&
          message.content.some((item) => item.type === "tool" && item.id === "call-malformed"),
      )
    )
      yield* Effect.yieldNow
    yield* s.session.interrupt(sessionID)

    expect(yield* Fiber.await(run)).toMatchObject({ _tag: "Failure" })
    expect(s.requests).toHaveLength(1)
    expect(yield* s.context).toMatchObject([
      Expected.user("Interrupt malformed recovery"),
      Expected.assistant({ error: { type: "aborted", message: "Step interrupted" } }, [
        Expected.failedTool({ id: "call-valid" }, { error: { type: "aborted" } }),
        Expected.failedTool({ id: "call-malformed" }, {}),
      ]),
    ])
  })

  scenario("records malformed provider-executed input as executed", function* (s) {
    const failure = new AIError({
      reason: new AIError.InvalidOutput({ message: "Invalid hosted tool input" }),
    })
    yield* s.llm.push(
      TestLLM.failAfter(
        failure,
        StreamEvent.toolInputStart({ id: "call-hosted", name: "web_search", providerExecuted: true }),
        StreamEvent.toolInputDelta({ id: "call-hosted", name: "web_search", text: '{"query":"partial' }),
      ),
    )

    expect(yield* s.runPrompt("Fail malformed hosted input").pipe(Effect.flip)).toBe(failure)
    expect(requireAssistant(yield* s.context)).toMatchObject({
      error: { type: "provider.invalid-output", message: "Invalid hosted tool input" },
      content: [
        Expected.failedTool({ id: "call-hosted", executed: true }, { error: { type: "provider.invalid-output" } }),
      ],
    })
  })

  scenario("records a provider failure after malformed input", function* (s) {
    const failure = new AIError({
      reason: new AIError.InvalidOutput({ message: "Provider failed after malformed input" }),
    })
    yield* s.llm.push(
      TestLLM.failAfter(
        failure,
        StreamEvent.toolInputError({
          id: "call-malformed",
          name: "echo",
          raw: '{"text":"partial',
        }),
      ),
    )

    expect(yield* s.runPrompt("Fail after malformed input").pipe(Effect.flip)).toBe(failure)
    expect(requireAssistant(yield* s.context)).toMatchObject({
      error: { type: "provider.invalid-output", message: "Provider failed after malformed input" },
      content: [Expected.failedTool({ id: "call-malformed", executed: false }, { error: { type: "tool.input-json" } })],
    })
    expect(s.requests).toHaveLength(1)
  })

  scenario("continues after repeated malformed tool input", function* (s) {
    const malformed = (id: string) =>
      TestLLM.toolCalls(
        StreamEvent.toolInputError({
          id,
          name: "echo",
          raw: '{"text":"partial',
        }),
      )
    yield* s.llm.push(
      malformed("call-first"),
      TestLLM.toolCall("call-valid-between", "echo", { text: "valid" }),
      malformed("call-second"),
      TestLLM.stop(),
    )

    yield* s.runPrompt("Keep producing malformed tools")

    expect(s.requests).toHaveLength(4)
    expect(s.executions).toEqual(["valid"])
    expect((yield* recordedEventTypes(sessionID)).filter((type) => type === "session.step.failed.1")).toHaveLength(0)
  })

  scenario("does not continue malformed tool input past the agent step limit", function* (s) {
    const agents = yield* Agent.Service
    yield* agents.transform((editor) =>
      editor.update(Agent.ID.make("build"), (agent) => {
        agent.steps = 2
      }),
    )
    const malformed = (id: string) =>
      TestLLM.toolCalls(
        StreamEvent.toolInputError({
          id,
          name: "echo",
          raw: '{"text":"partial',
        }),
      )
    yield* s.llm.push(malformed("call-first"), malformed("call-at-limit"))

    yield* s.runPrompt("Stop malformed tools at the step limit")

    expect(s.requests).toHaveLength(2)
    expect(s.requests[0]?.toolChoice).toBeUndefined()
    expect(s.requests[1]?.toolChoice).toBeUndefined()
    expect(s.requests[1]?.messages.at(-1)).toMatchObject({
      role: "assistant",
      content: [{ type: "text", text: expect.stringContaining("last step") }],
    })
    expect((yield* recordedEventTypes(sessionID)).filter((type) => type === "session.tool.failed.2")).toHaveLength(2)
  })

  scenario("does not continue automatically after a provider error follows a local tool call", function* (s) {
    yield* s.admit("Do not continue failed provider")
    const tools = yield* s.blockTools()
    yield* s.llm.push(
      TestLLM.failAfter(
        providerRejected({ message: "Provider unavailable" }),
        StreamEvent.toolCall({ id: "call-before-provider-error", name: "echo", input: { text: "settled" } }),
      ),
    )

    const run = yield* s.resume.pipe(Effect.forkChild)
    yield* tools.started
    yield* tools.release
    expect((yield* Fiber.join(run).pipe(Effect.flip)).message).toBe("Provider unavailable")

    expect(s.requests).toHaveLength(1)
    expect(s.executions).toEqual(["settled"])
    const context = yield* s.context
    const assistant = requireAssistant(context)
    expect(yield* recordedStepSettlementTypes(sessionID, assistant.id)).toEqual([
      "session.step.started.1",
      "session.tool.called.1",
      "session.tool.success.2",
      "session.step.failed.1",
    ])
  })

  scenario("durably fails a hosted tool when its provider errors before returning a result", function* (s) {
    yield* s.llm.push(
      TestLLM.failAfter(
        providerRejected({ message: "Provider unavailable" }),
        hostedCall("call-hosted-provider-error", "effect"),
      ),
    )

    expect((yield* s.runPrompt("Fail hosted tool durably").pipe(Effect.flip)).message).toBe("Provider unavailable")

    expect(s.requests).toHaveLength(1)
    const context = yield* s.context
    expect(context).toMatchObject([
      Expected.user("Fail hosted tool durably"),
      Expected.assistant({}, [Expected.failedTool({ id: "call-hosted-provider-error" }, {})]),
    ])
    const assistant = requireAssistant(context)
    expect(yield* recordedStepSettlementTypes(sessionID, assistant.id)).toEqual([
      "session.step.started.1",
      "session.tool.called.1",
      "session.tool.failed.2",
      "session.step.failed.1",
    ])
  })

  scenario("preserves a tool defect before provider failure settlement", function* (s) {
    yield* s.llm.push(
      TestLLM.failAfter(
        providerRejected({ message: "Provider unavailable" }),
        StreamEvent.toolCall({ id: "call-defect-provider-error", name: "defect", input: {} }),
      ),
    )

    expect((yield* s.runPrompt("Defect while provider fails").pipe(Effect.flip)).message).toBe("Provider unavailable")

    const context = yield* s.context
    const assistant = requireAssistant(context)
    const events = yield* recordedStepSettlementEvents(sessionID, assistant.id)
    expect(events.map((event) => event.type)).toEqual([
      "session.step.started.1",
      "session.tool.called.1",
      "session.tool.failed.2",
      "session.step.failed.1",
    ])
    expect(events[2]?.data.error).toMatchObject({ type: "unknown", message: "unexpected tool defect" })
  })

  scenario("preserves the provider failure when tool output persistence also fails", function* (s) {
    let injected = false
    yield* s.bus.project(SessionEvent.Tool.Success, (event) => {
      if (event.data.id !== "call-store-provider-error") return Effect.void
      return Effect.sync(() => {
        injected = true
      }).pipe(Effect.andThen(Effect.die("tool output persistence failed")))
    })
    yield* s.admit("Storage fails while provider fails")
    yield* s.llm.push(
      TestLLM.failAfter(
        providerRejected({ message: "Provider unavailable" }),
        StreamEvent.toolCall({ id: "call-store-provider-error", name: "storefail", input: {} }),
      ),
    )

    expect(yield* s.resume.pipe(Effect.exit)).toMatchObject({
      _tag: "Failure",
    })

    expect(injected).toBe(true)
    expect(requireAssistant(yield* s.context)).toMatchObject({
      error: { type: "provider.invalid-request", message: "Provider unavailable" },
    })
  })

  scenario("durably fails a hosted tool left unresolved at normal provider EOF", function* (s) {
    yield* s.llm.push([hostedCall("call-hosted-eof", "effect")])

    expect((yield* s.runPrompt("Fail hosted tool at EOF").pipe(Effect.flip)).message).toBe(
      "Provider did not return a tool result",
    )
    const assistant = requireAssistant(yield* s.context)
    const events = yield* recordedStepSettlementEvents(sessionID, assistant.id)
    expect(events.map((event) => event.type)).toEqual([
      "session.step.started.1",
      "session.tool.called.1",
      "session.tool.failed.2",
      "session.step.failed.1",
    ])
    expect(
      events.filter((event) => event.type.startsWith("session.step.") && event.type !== "session.step.started.1"),
    ).toHaveLength(1)
    yield* replaySessionProjection(sessionID)

    expect(yield* s.context).toMatchObject([
      Expected.user("Fail hosted tool at EOF"),
      Expected.assistant({ finish: "error", error: { type: "tool.result-missing" } }, [
        Expected.failedTool({ id: "call-hosted-eof" }, {}),
      ]),
    ])
  })

  scenario("fails an unresolved hosted tool before one clean step end", function* (s) {
    yield* s.llm.push(TestLLM.stop(hostedCall("call-hosted-clean-end", "effect")))

    yield* s.runPrompt("Settle hosted tool before ending")

    const assistant = requireAssistant(yield* s.context)
    const events = yield* recordedStepSettlementEvents(sessionID, assistant.id)
    expect(events.map((event) => event.type)).toEqual([
      "session.step.started.1",
      "session.tool.called.1",
      "session.tool.failed.2",
      "session.step.ended.1",
    ])
    expect(
      events.filter((event) => event.type.startsWith("session.step.") && event.type !== "session.step.started.1"),
    ).toHaveLength(1)
  })

  scenario("settles unresolved local and hosted tools before one raw provider failure", function* (s) {
    yield* s.admit("Fail unresolved tools")
    const failure = invalidRequest()
    const providerFailed = yield* Deferred.make<void>()
    const tools = yield* s.blockTools()
    yield* s.llm.push(
      Stream.concat(
        Stream.fromIterable([
          StreamEvent.toolCall({ id: "call-local-raw-failure", name: "defect", input: {} }),
          hostedCall("call-hosted-raw-failure-pair", "effect"),
        ]),
        Stream.fromEffect(Deferred.succeed(providerFailed, undefined)).pipe(Stream.flatMap(() => Stream.fail(failure))),
      ),
    )

    const run = yield* s.resume.pipe(Effect.forkChild)
    yield* Deferred.await(providerFailed)
    yield* tools.release
    expect(yield* Fiber.join(run).pipe(Effect.flip)).toBe(failure)

    const assistant = requireAssistant(yield* s.context)
    const events = yield* recordedStepSettlementEvents(sessionID, assistant.id)
    expect(events.map((event) => ({ type: event.type, id: event.data.id }))).toEqual([
      { type: "session.step.started.1", id: undefined },
      { type: "session.tool.called.1", id: "call-local-raw-failure" },
      { type: "session.tool.called.1", id: "call-hosted-raw-failure-pair" },
      { type: "session.tool.failed.2", id: "call-local-raw-failure" },
      { type: "session.tool.failed.2", id: "call-hosted-raw-failure-pair" },
      { type: "session.step.failed.1", id: undefined },
    ])
    expect(
      events.filter((event) => event.type.startsWith("session.step.") && event.type !== "session.step.started.1"),
    ).toHaveLength(1)
  })

  scenario("durably fails a hosted tool left unresolved by a raw provider stream failure", function* (s) {
    // Non-retryable so the step settles terminally instead of continuing after tool output.
    const failure = invalidRequest()
    yield* s.llm.push(
      Stream.concat(Stream.fromIterable([hostedCall("call-hosted-raw-failure", "effect")]), Stream.fail(failure)),
    )

    expect(yield* s.runPrompt("Fail hosted tool on raw failure").pipe(Effect.flip)).toBe(failure)
    expect(s.requests).toHaveLength(1)
    const assistant = requireAssistant(yield* s.context)
    const events = yield* recordedStepSettlementEvents(sessionID, assistant.id)
    expect(events.map((event) => event.type)).toEqual([
      "session.step.started.1",
      "session.tool.called.1",
      "session.tool.failed.2",
      "session.step.failed.1",
    ])
    expect(
      events.filter((event) => event.type.startsWith("session.step.") && event.type !== "session.step.started.1"),
    ).toHaveLength(1)
    yield* replaySessionProjection(sessionID)
    expect(yield* s.context).toMatchObject([
      Expected.user("Fail hosted tool on raw failure"),
      Expected.assistant({ finish: "error", error: { type: "provider.invalid-request", message: "Invalid request" } }, [
        Expected.failedTool({ id: "call-hosted-raw-failure" }, {}),
      ]),
    ])
  })

  scenario("rejects a second text start before the open fragment ends", function* (s) {
    yield* s.llm.push([StreamEvent.textStart({ id: "text-1" }), StreamEvent.textStart({ id: "text-2" })])

    const defect = yield* s.runPrompt("Two blocks").pipe(Effect.catchDefect(Effect.succeed))
    expect(defect).toBeInstanceOf(Error)
    if (!(defect instanceof Error)) return
    expect(defect.message).toBe("text start before end: text-2")
  })

  scenario("projects sequential text fragments as separate content parts", function* (s) {
    yield* s.llm.push(
      TestLLM.stop(
        StreamEvent.textStart({ id: "text-1" }),
        StreamEvent.textDelta({ id: "text-1", text: "First" }),
        StreamEvent.textEnd({ id: "text-1" }),
        StreamEvent.textStart({ id: "text-2" }),
        StreamEvent.textDelta({ id: "text-2", text: "Second" }),
        StreamEvent.textEnd({ id: "text-2" }),
      ),
    )

    yield* s.runPrompt("Two blocks")

    expect(yield* s.context).toMatchObject([
      Expected.user("Two blocks"),
      Expected.assistant({}, [Expected.text("First"), Expected.text("Second")]),
    ])
  })

  scenario("broadcasts pending text while the provider stream is paused", function* (s) {
    const paused = yield* Deferred.make<void>()
    yield* s.admit("Check before running a command")
    yield* s.llm.push(
      Stream.concat(
        Stream.fromIterable([
          StreamEvent.textStart({ id: "text" }),
          StreamEvent.textDelta({ id: "text", text: "Checking the project." }),
        ]),
        Stream.fromEffect(Deferred.succeed(paused, undefined)).pipe(Stream.flatMap(() => Stream.never)),
      ),
    )
    const deltas = yield* s.bus
      .subscribe(SessionEvent.Text.Delta)
      .pipe(Stream.take(1), Stream.runCollect, Effect.forkScoped({ startImmediately: true }))
    const running = yield* s.resume.pipe(Effect.forkScoped)
    yield* Deferred.await(paused)
    yield* TestClock.adjust("100 millis")
    expect(deltas.pollUnsafe()).toBeDefined()
    expect(Array.from(yield* Fiber.join(deltas)).map((event) => event.data.delta)).toEqual(["Checking the project."])
    yield* Fiber.interrupt(running)
  })

  scenario("includes the text streamed so far when the session is read mid-stream", function* (s) {
    const paused = yield* Deferred.make<void>()
    yield* s.admit("Check before running a command")
    yield* s.llm.push(
      Stream.concat(
        Stream.fromIterable([
          StreamEvent.textStart({ id: "text" }),
          StreamEvent.textDelta({ id: "text", text: "Hel" }),
        ]),
        Stream.fromEffect(Deferred.succeed(paused, undefined)).pipe(Stream.flatMap(() => Stream.never)),
      ),
    )
    const running = yield* s.resume.pipe(Effect.forkScoped)
    yield* Deferred.await(paused)

    // Deltas are broadcast in batches; before the batch, a read matches what clients received.
    expect((yield* s.messages).findLast((message) => message.type === "assistant")).toMatchObject({
      type: "assistant",
      content: [{ type: "text", text: "" }],
    })
    yield* TestClock.adjust("100 millis")

    // A client that opens the session now reads the text streamed so far before the part ends.
    expect((yield* s.messages).findLast((message) => message.type === "assistant")).toMatchObject({
      type: "assistant",
      content: [{ type: "text", text: "Hel" }],
    })
    yield* Fiber.interrupt(running)
  })

  for (const kind of fragmentKinds) {
    scenario(
      kind === "tool input"
        ? "does not broadcast provider tool input deltas"
        : `batches provider ${kind} deltas without storing projection rewrites`,
      (s) => verifyEphemeralDeltas(s, kind),
    )

    scenario(`durably closes partial ${kind} when the provider stream fails`, (s) =>
      verifyPartialFlushOnFailure(s, kind),
    )

    scenario(`durably closes partial ${kind} when the provider stream is interrupted`, (s) =>
      verifyPartialFlushOnInterruption(s, kind),
    )
  }

  scenario("rejects duplicate streamed text starts", function* (s) {
    yield* s.llm.push([StreamEvent.textStart({ id: "text-1" }), StreamEvent.textStart({ id: "text-1" })])

    const defect = yield* s.resume.pipe(Effect.catchDefect(Effect.succeed))
    expect(defect).toBeInstanceOf(Error)
    if (!(defect instanceof Error)) return
    expect(defect.message).toBe("Duplicate text start: text-1")
  })

  scenario("transitions streamed raw tool input to parsed called input", function* (s) {
    yield* s.llm.push(
      TestLLM.stop(
        StreamEvent.toolInputStart({ id: "call-parsed", name: "web_search" }),
        StreamEvent.toolInputDelta({ id: "call-parsed", name: "web_search", text: '{"query":"hello"}' }),
        StreamEvent.toolInputEnd({ id: "call-parsed", name: "web_search" }),
        hostedCall("call-parsed", "hello"),
      ),
    )

    yield* s.runPrompt("Call provider tool")

    expect(yield* s.context).toMatchObject([
      Expected.user("Call provider tool"),
      Expected.assistant({}, [Expected.failedTool({ id: "call-parsed" }, { input: { query: "hello" } })]),
    ])
  })

  scenario("rejects malformed streamed tool input ordering", function* (s) {
    yield* s.llm.push([StreamEvent.toolInputDelta({ id: "call-1", name: "read", text: "{}" })])

    const defect = yield* s.resume.pipe(Effect.catchDefect(Effect.succeed))
    expect(defect).toBeInstanceOf(Error)
    if (!(defect instanceof Error)) return
    expect(defect.message).toBe("Tool input delta before start: call-1")
  })

  scenario("replays provider-executed Responses hosted tool items verbatim on follow-up turns", function* (s) {
    s.currentModel = openai({ apiKey: "test" }).model("gpt-5")
    const hostedItem = {
      type: "web_search_call",
      id: "ws_hosted_1",
      status: "completed",
      action: { type: "search", query: "weather in Paris" },
    }
    yield* s.llm.push(
      TestLLM.stop(
        StreamEvent.toolCall({
          id: "ws_hosted_1",
          name: "web_search",
          input: hostedItem.action,
          providerExecuted: true,
          native: { openai: { itemId: "ws_hosted_1" } },
        }),
        StreamEvent.toolResult({
          id: "ws_hosted_1",
          name: "web_search",
          result: { type: "json", value: hostedItem },
          providerExecuted: true,
          native: { openai: { itemId: "ws_hosted_1" } },
        }),
        StreamEvent.textStart({ id: "msg_1" }),
        StreamEvent.textDelta({ id: "msg_1", text: "It is sunny." }),
        StreamEvent.textEnd({ id: "msg_1", native: { openai: { itemId: "msg_1" } } }),
      ),
      TestLLM.text("Still sunny.", "msg_2"),
    )

    yield* s.runPrompt("Weather in Paris?")
    yield* s.runPrompt("And tomorrow?")

    const compiled = yield* compileRequest(s.requests[1]!)
    const input = (compiled.body as { input: ReadonlyArray<Record<string, unknown>> }).input
    expect(input).toContainEqual(hostedItem)
    expect(
      input.some(
        (item) =>
          item.type === "message" &&
          item.role === "user" &&
          JSON.stringify(item.content).includes("web_search_call"),
      ),
    ).toBe(false)
  })
})
