import { AI, StreamEvent } from "@opencode/ai/effect"
import { ChatCompletions } from "@opencode/ai/apis"
import { TestLLM } from "../../../ai/test/lib/testing"
import { Agent } from "@opencode/core/agent"
import { CodeModeAgents } from "@opencode/core/codemode/agents"
import { CodeModeRepl } from "@opencode/core/codemode/repl"
import { Config } from "@opencode/core/config"
import { Flag } from "@opencode/core/flag"
import { Permission } from "@opencode/core/permission"
import { Skill } from "@opencode/core/skill"
import { Tool } from "@opencode/core/tool"
import { PluginSupervisor } from "@opencode/core/plugin/supervisor"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { CodeModeAgentsPlugin } from "@opencode/core/tool/plugin/codemode-agents"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { Plugin } from "@opencode/core/plugin"
import { SessionDoorbell } from "@opencode/core/session/doorbell"
import { SessionMessage } from "@opencode/core/session/message"
import { CallID } from "@opencode/schema/tool"
import { Bus } from "@opencode/core/bus"
import { WriteFence } from "@opencode/core/database/write-fence"
import { ExecutionLease } from "@opencode/core/session/execution/lease"
import { SessionContext } from "@opencode/core/session/context"
import { SessionEvent } from "@opencode/core/session/event"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { LayerNodePlatform } from "@opencode/core/effect/app-node-platform"
import { Database } from "@opencode/core/database/database"
import { Job } from "@opencode/core/job"
import { Location } from "@opencode/core/location"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { Model } from "@opencode/core/model"
import { Provider } from "@opencode/core/provider"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionExecution } from "@opencode/core/session/execution"
import { SessionRestart } from "@opencode/core/session/execution/restart"
import { SessionRunnerModel } from "@opencode/core/session/runner/model"
import { SessionStore } from "@opencode/core/session/store"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { Clock, Context, Effect, Exit, Layer, Queue, Ref, Scope } from "effect"
import { FetchHttpClient } from "effect/http"
import { languageModel } from "../../../ai/test/lib/model"
import { noToolCalls, registerToolPlugin } from "../lib/tool"
import { refuseNetwork } from "../lib/effect"
import { tempGlobalLayer } from "./global"
import { offlineModels } from "./models"

const [database, directory] = process.argv.slice(2)
if (!database || !directory) throw new Error("Expected database and directory")
const send = (message: unknown) => process.send?.(message)
const model = Model.Ref.make({ id: Model.ID.make("fixture"), providerID: Provider.ID.make("test") })
const modelLayer = Layer.succeed(
  SessionRunnerModel.Service,
  SessionRunnerModel.Service.of({
    select: (session) => Effect.fail(new SessionRunnerModel.ModelNotSelectedError({ sessionID: session.id })),
    resolve: () =>
      Effect.succeed(
        SessionRunnerModel.resolved(
          languageModel({
            id: "fixture",
            provider: "test",
            api: ChatCompletions.with({ baseURL: "https://example.invalid/v1", metadataKey: "openai" }),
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

await Effect.runPromise(
  Effect.gen(function* () {
    const global = yield* Layer.build(tempGlobalLayer)
    const ai = yield* Layer.build(TestLLM.layer())
    const llm = Context.get(ai, TestLLM.Test)
    const gate = yield* llm.gate()
    yield* llm.always(TestLLM.text("continued", "answer"))
    yield* gate.started.pipe(
      Effect.tap(() => Effect.sync(() => send({ type: "model" }))),
      Effect.forkScoped,
    )

    const captured = yield* Ref.make<CodeModeAgents.Implementation | undefined>(undefined)
    const workerPlugins = makeLocationNode({
      name: "test/recovery-worker-plugins",
      layer: Layer.effectDiscard(
        Effect.gen(function* () {
          const hooks = yield* PluginHooks.Service
          const registry = yield* CodeModeAgents.Service
          yield* registerToolPlugin(CodeModeAgentsPlugin.Plugin, {
            session: { hook: (name, callback, options) => hooks.register("session", name, callback, options) },
          })
          yield* Ref.set(captured, yield* registry.current)
        }),
      ),
      deps: [
        Agent.node,
        Bus.node,
        CodeModeAgents.node,
        CodeModeRepl.node,
        Config.node,
        Database.node,
        Flag.node,
        Job.node,
        LayerNodePlatform.aiClient,
        Model.node,
        Permission.node,
        PluginHooks.node,
        Session.node,
        SessionContext.node,
        SessionStore.node,
        Skill.node,
        Tool.node,
      ],
    })
    const context = yield* Layer.build(
      AppNodeBuilder.build(
        LayerNode.group([
          Session.node,
          SessionExecution.node,
          SessionRestart.node,
          LocationServiceMap.node,
          SessionStore.node,
          Database.node,
          Bus.node,
          Job.node,
        ]),
        [
          Database.node.replace(Database.configured({ path: database })),
          Global.node.replace(Layer.succeedContext(global)),
          offlineModels,
          ...((yield* Effect.promise(() => Bun.file(`${directory}/opencode.json`).exists()))
            ? [PluginSupervisor.node.replace(workerPlugins)]
            : []),
          LayerNodePlatform.aiClient.replace(
            Layer.succeedContext(Context.make(AI.Service, Context.get(ai, AI.Service))),
          ),
          SessionRunnerModel.node.replace(modelLayer),
        ],
      ),
    )
    const sessions = Context.get(context, Session.Service)
    const db = Context.get(context, Database.Service).db
    const bus = Context.get(context, Bus.Service)
    const jobs = Context.get(context, Job.Service)
    const execution = Context.get(context, SessionExecution.Service)
    const store = Context.get(context, SessionStore.Service)
    const restart = Context.get(context, SessionRestart.Service)
    const locations = Context.get(context, LocationServiceMap.Service)
    const sweeps = yield* Queue.unbounded<void>()
    const run = Effect.runForkWith(Context.add(yield* Effect.context(), Scope.Scope, yield* Effect.scope))
    process.on("message", (input: { type: string; sessionID: string; generation?: string }) => {
      run(
        Effect.gen(function* () {
          const sessionID = Session.ID.make(input.sessionID ?? "ses_unused")
          if (input.type === "start") {
            yield* gate.release
            yield* llm.push(
              TestLLM.hangAfter(
                StreamEvent.toolCall({
                  id: "abandoned",
                  name: "fixture",
                  input: {},
                  providerExecuted: true,
                }),
              ),
            )
            yield* llm.serve(() => {
              send({ type: "unexpected-model" })
              return TestLLM.text("unexpected", "unexpected")
            })

            const session = yield* sessions.create({
              location: Location.Ref.make({ directory: AbsolutePath.make(directory) }),
              model,
              title: "Execution fixture",
            })
            yield* sessions.prompt({ sessionID: session.id, text: "Say hello" })
            const job = yield* jobs.start({
              id: "fixture-background",
              type: "generate_image",
              background: true,
              recovery: { kind: "image", sessionID: session.id, path: "fixture.png", model: "fixture" },
              run: Effect.never,
            })
            send({ type: "started", sessionID: session.id, notificationID: job.notificationID })
          }
          if (input.type === "start-worker") {
            yield* gate.release
            const parent = input.sessionID
              ? yield* sessions.get(sessionID)
              : yield* sessions.create({
                  location: Location.Ref.make({ directory: AbsolutePath.make(directory) }),
                  model,
                  permissions: [{ action: "*", resource: "*", effect: "allow" }],
                })
            const worker = yield* Effect.gen(function* () {
              const plugins = yield* Plugin.Service
              yield* plugins.awaitActivation
              const agents = yield* Agent.Service
              yield* agents.transform((editor) => {
                editor.update(Agent.ID.make("fixture-worker"), (agent) => {
                  agent.mode = "subagent"
                })
              })
              const implementation = yield* Ref.get(captured)
              if (!implementation) throw new Error("Code Mode agents plugin did not load")
              return yield* implementation.start(
                { agent: "fixture-worker", gate: (work) => work },
                {
                  sessionID: parent.id,
                  agent: Agent.ID.make("build"),
                  messageID: SessionMessage.ID.make("msg_worker_fixture"),
                  id: CallID.make("call_worker_fixture"),
                  progress: () => Effect.void,
                  tool: noToolCalls,
                  signal: new AbortController().signal,
                },
              )
            }).pipe(Effect.provide(locations.get(parent.location)))
            const workerID = Session.ID.make(worker.id)
            yield* worker.ask({ message: "First request" })
            yield* execution.awaitIdle(workerID)
            const child = yield* sessions.create({ parentID: workerID })
            yield* store.claim(child.id)
            yield* SessionDoorbell.ring(db, workerID)
            const job = yield* jobs.start({
              id: `worker-background-${workerID}`,
              type: "generate_image",
              background: true,
              recovery: { kind: "image", sessionID: child.id, path: "fixture.png", model: "fixture" },
              run: Effect.never,
            })
            send({
              type: "worker-started",
              sessionID: workerID,
              parentID: parent.id,
              childID: child.id,
              notificationID: job.notificationID,
            })
          }
          if (input.type === "wake") {
            yield* execution.wake(sessionID)
            yield* execution.awaitIdle(sessionID)
            send({ type: "woke" })
          }
          if (input.type === "recover") {
            yield* restart.resumeSuspendedSessions
            send({ type: "recovered" })
          }
          if (input.type === "run-recovery") {
            const clock = yield* Clock.Clock
            yield* Effect.withFiber((recovery) => {
              const sleep: Clock.Clock["sleep"] = (duration) =>
                Effect.withFiber((fiber) =>
                  fiber === recovery
                    ? Effect.sync(() => send({ type: "swept" })).pipe(Effect.andThen(Queue.take(sweeps)))
                    : clock.sleep(duration),
                )
              // Hold the delay between sweeps while lease heartbeats and child fibers keep real time.
              const sweepClock: Clock.Clock = Object.assign(Object.create(clock), { sleep })
              return restart.run.pipe(Effect.provideService(Clock.Clock, sweepClock))
            })
            throw new Error("Scheduled recovery stopped")
          }
          if (input.type === "advance-sweep") {
            yield* Queue.offer(sweeps, undefined)
          }
          if (input.type === "finish") {
            yield* gate.release
            yield* execution.awaitIdle(sessionID)
            send({ type: "finished" })
          }
          if (input.type === "stale" && input.generation) {
            const key = ExecutionLease.sessionKey(sessionID)
            const token = { key, generation: input.generation }
            const stale = yield* bus
              .publish(SessionEvent.Synthetic, {
                sessionID,
                text: "stale write",
                metadata: { notice: "stale" },
              })
              .pipe(
                Effect.provideService(WriteFence, (client) => ExecutionLease.check(client, new Map([[key, token]]))),
                Effect.exit,
              )
            const terminal = yield* bus
              .publish(
                SessionEvent.Execution.Succeeded,
                { sessionID },
                {
                  commit: () => store.release(sessionID),
                },
              )
              .pipe(
                Effect.provideService(WriteFence, (client) => ExecutionLease.check(client, new Map([[key, token]]))),
                Effect.exit,
              )
            yield* ExecutionLease.release(db, token)
            send({ type: "stale-result", rejected: Exit.isFailure(stale) && Exit.isFailure(terminal) })
          }
          if (input.type === "read") {
            const messages = yield* store.context(sessionID)
            send({
              type: "history",
              restarts: messages.filter(
                (message) => message.type === "synthetic" && message.metadata?.notice === "restart",
              ).length,
              requests: (yield* llm.requests()).length,
              tools: messages.flatMap((message) =>
                message.type === "assistant"
                  ? message.content.flatMap((part) => (part.type === "tool" ? [part.state.status] : []))
                  : [],
              ),
              outcome: (yield* store.get(sessionID))?.outcome,
              stale: messages.some((message) => message.type === "synthetic" && message.metadata?.notice === "stale"),
            })
          }
        }).pipe(Effect.catchCause((cause) => Effect.sync(() => send({ type: "error", error: String(cause) })))),
      )
    })
    send({ type: "ready" })
    yield* Effect.never
  }).pipe(Effect.scoped, Effect.provideService(FetchHttpClient.Fetch, refuseNetwork([]))),
)
