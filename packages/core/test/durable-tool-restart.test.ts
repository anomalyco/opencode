// A direct durable tool call across a graceful restart: server 1 saves the call's data and hands over mid-call, server 2
// waits on the saved data in the background and tells the session how it ended.
import { describe, expect } from "bun:test"
import path from "path"
import { Context, Deferred, Effect, Exit, Layer, Schema, Scope } from "effect"
import type { ChildProcess } from "effect/process"
import { AI, LanguageModel } from "@opencode/ai/effect"
import { OpenAIChat } from "@opencode/ai/internal/protocols"
import { TestLLM } from "@opencode/ai/testing"
import { Agent } from "@opencode/core/agent"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { LayerNodePlatform } from "@opencode/core/effect/app-node-platform"
import { Watcher } from "@opencode/core/filesystem/watcher"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { Model } from "@opencode/core/model"
import { Permission } from "@opencode/core/permission"
import { PersistentPty } from "@opencode/core/persistent-pty"
import { Plugin } from "@opencode/core/plugin"
import { Provider } from "@opencode/core/provider"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionRestart } from "@opencode/core/session/execution/restart"
import { SessionRunnerModel } from "@opencode/core/session/runner/model"
import { Shell } from "@opencode/core/shell"
import { Tool } from "@opencode/core/tool"
import { durable } from "@opencode/schema/tool"
import { Environment } from "@opencode/core/environment/index"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { Job } from "@opencode/core/job"
import { fakeDaemon } from "./fixture/persistent-pty-daemon"
import { recordingEnvironmentLayer } from "./fixture/environment"
import { tempGlobalLayer } from "./fixture/global"
import { offlineModels } from "./fixture/models"
import { tmpdirScoped } from "./fixture/tmpdir"
import { testEffect } from "./lib/effect"
import { permissionLayer } from "./lib/permission"

const it = testEffect(tempGlobalLayer)

const model = SessionRunnerModel.node.replace(
  Layer.succeed(SessionRunnerModel.Service, {
    select: (session) => Effect.fail(new SessionRunnerModel.ModelNotSelectedError({ sessionID: session.id })),
    resolve: () =>
      Effect.succeed(
        SessionRunnerModel.resolved(LanguageModel.make({ id: "restart", provider: "test", route: OpenAIChat.route }), {
          capabilities: { tools: true, input: ["text"], output: ["text"] },
          cost: [],
          limit: { context: 200_000, output: 32_000 },
        }),
      ),
  }),
)

// Everything both servers share: the process daemon, the data directory, the database and the model.
const world = Effect.gen(function* () {
  const daemon = yield* fakeDaemon()
  const root = (yield* tmpdirScoped()).path
  const data = path.join(root, "data")
  const global = Global.layerWith({
    data,
    cache: path.join(root, "cache"),
    config: path.join(root, "config"),
    state: path.join(root, "state"),
    tmp: path.join(root, "tmp"),
    bin: path.join(root, "cache", "bin"),
    log: path.join(data, "log"),
    repos: path.join(data, "repos"),
  })
  const database = yield* Layer.build(Database.layer())
  const llm = yield* Layer.build(TestLLM.testLayer({ fallback: TestLLM.text("Done", "done") }))
  const project = (yield* tmpdirScoped()).path
  // Every command the servers spawn instead of handing to the daemon.
  const spawns: ChildProcess.Command[] = []
  // A server: the whole app on the shared pieces, torn down when its scope closes. The daemon comes first, as in the
  // server's routes, so it is released after the sessions and jobs.
  const server = (scope: Scope.Scope) =>
    Layer.buildWithScope(
      AppNodeBuilder.build(
        LayerNode.group([
          PersistentPty.node,
          Shell.daemonNode,
          Session.node,
          Job.node,
          LocationServiceMap.node,
          SessionRestart.node,
        ]),
        [
          Global.node.replace(global),
          Database.node.replace(Layer.succeedContext(database)),
          LayerNodePlatform.aiClient.replace(Layer.succeedContext(Context.pick(AI.Service)(llm))),
          PersistentPty.node.replace(PersistentPty.configured(daemon.options)),
          Environment.node.replace(recordingEnvironmentLayer(spawns)),
          Permission.node.replace(permissionLayer({ assert: () => Effect.void })),
          Watcher.node.replace(Watcher.configured({ enabled: false })),
          offlineModels,
          model,
        ],
      ),
      scope,
    )
  // Boots a server with the fake tools registered for the project's Location.
  const boot = Effect.fnUntraced(function* (
    tool: ReturnType<typeof fake>,
    location: Session.Info["location"],
    gate: Deferred.Deferred<void>,
    caller = false,
  ) {
    const scope = yield* Scope.make()
    const app = yield* server(scope)
    const services = Context.get(app, LocationServiceMap.Service).get(location)
    yield* Plugin.Service.use((plugins) => plugins.awaitActivation).pipe(Effect.provide(services))
    yield* tool.register(services, scope, gate)
    if (caller) yield* registerCaller(services, scope)
    return { scope, app }
  })
  return { llm: Context.get(llm, TestLLM.Test), project, server, boot }
})

// A durable tool whose work outlives the process: `start` saves a token, and `wait` in any process settles on it.
const fake = () => {
  const starts: string[] = []
  const waits: unknown[] = []
  const cancels: unknown[] = []
  return {
    starts,
    waits,
    cancels,
    register: (
      services: ReturnType<LocationServiceMap.Interface["get"]>,
      scope: Scope.Scope,
      gate: Deferred.Deferred<void>,
    ) =>
      Tool.Service.use((tools) =>
        tools.transform((editor) =>
          editor.add({
            name: "fake_durable",
            description: "Runs long work that survives a restart.",
            input: Schema.Struct({}),
            options: { codemode: false },
            execute: durable<{}, undefined, { token: string }>({
              start: () => Effect.sync(() => (starts.push("work-1"), { token: "work-1" })),
              wait: (data) =>
                Effect.sync(() => waits.push(data)).pipe(
                  Effect.andThen(Deferred.await(gate)),
                  Effect.as({ content: `waited on ${data.token}` }),
                ),
              cancel: (data) => Effect.sync(() => void cancels.push(data)),
            }),
          }),
        ),
      ).pipe(Effect.provide(services), Scope.provide(scope)),
  }
}

// A plain tool that runs fake_durable as a nested call and waits on it.
const registerCaller = (services: ReturnType<LocationServiceMap.Interface["get"]>, scope: Scope.Scope) =>
  Tool.Service.use((tools) =>
    tools.transform((editor) =>
      editor.add({
        name: "fake_caller",
        description: "Calls fake_durable.",
        input: Schema.Struct({}),
        options: { codemode: false },
        execute: (_input, context) => context.tool.call("fake_durable", {}).pipe(Effect.as({ content: "called" })),
      }),
    ),
  ).pipe(Effect.provide(services), Scope.provide(scope))

const toolParts = (sessions: Session.Interface, sessionID: Session.ID) =>
  sessions
    .context(sessionID)
    .pipe(
      Effect.map((messages) =>
        messages.flatMap((message) =>
          message.type === "assistant" ? message.content.filter((part) => part.type === "tool") : [],
        ),
      ),
    )

const until = (check: () => boolean) =>
  Effect.gen(function* () {
    while (!check()) yield* Effect.sleep(5)
  })

describe("durable tool calls across a graceful restart", () => {
  it.live("moves a running call to the background and delivers its wait's result", () =>
    Effect.gen(function* () {
      const { llm, project, server } = yield* world
      const tool = fake()
      let turns = 0
      yield* llm.serve((request) =>
        request.tools.some((item) => item.name === "fake_durable") && turns++ === 0
          ? TestLLM.toolCall("call-durable", "fake_durable", {})
          : TestLLM.text("Done", "done"),
      )

      const first = yield* Scope.make()
      const one = yield* server(first)
      const sessions = Context.get(one, Session.Service)
      const session = yield* sessions.create({
        location: { directory: AbsolutePath.make(project) },
        agent: Agent.ID.make("build"),
        model: Model.Ref.make({ id: Model.ID.make("restart"), providerID: Provider.ID.make("test") }),
      })
      const located = (app: Context.Context<LocationServiceMap.Service>) =>
        Context.get(app, LocationServiceMap.Service).get(session.location)
      yield* Plugin.Service.use((plugins) => plugins.awaitActivation).pipe(Effect.provide(located(one)))
      yield* tool.register(located(one), first, yield* Deferred.make<void>())
      yield* sessions.prompt({ sessionID: session.id, text: "run it" })
      yield* until(() => tool.waits.length === 1)
      expect(yield* toolParts(sessions, session.id)).toMatchObject([
        { id: "call-durable", state: { status: "running", data: { token: "work-1" } } },
      ])

      // A graceful restart leaves the call running instead of cancelling it.
      expect(yield* Context.get(one, PersistentPty.Service).handoff()).not.toBeNull()
      yield* Scope.close(first, Exit.void)
      expect(tool.cancels).toEqual([])
      expect(turns).toBe(1)

      const second = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(second, Exit.void))
      const two = yield* server(second)
      const resumed = Context.get(two, Session.Service)
      const gate = yield* Deferred.make<void>()
      yield* Plugin.Service.use((plugins) => plugins.awaitActivation).pipe(Effect.provide(located(two)))
      yield* tool.register(located(two), second, gate)
      yield* Context.get(two, SessionRestart.Service).resumeSuspendedSessions
      yield* until(() => tool.waits.length === 2)
      expect(tool.waits[1]).toEqual({ token: "work-1" })
      expect(tool.starts).toEqual(["work-1"])
      expect(yield* toolParts(resumed, session.id)).toMatchObject([
        {
          id: "call-durable",
          state: {
            status: "completed",
            content: [{ type: "text", text: expect.stringContaining("moved to the background") }],
          },
        },
      ])

      yield* until(() => turns >= 2)
      yield* resumed.wait(session.id)
      yield* Deferred.succeed(gate, undefined)
      const notices = Effect.map(resumed.context(session.id), (messages) =>
        messages.filter((message) => message.type === "synthetic" && message.metadata?.source === "durable"),
      )
      while ((yield* notices).length === 0) yield* Effect.sleep(5)
      expect((yield* notices)[0]).toMatchObject({
        text: expect.stringContaining("waited on work-1"),
        metadata: { tool: "fake_durable", state: "completed", callID: "call-durable" },
      })
      yield* until(() => turns >= 3)
      yield* resumed.wait(session.id)
      expect(tool.cancels).toEqual([])
    }),
  )

  const create = (sessions: Session.Interface, project: string) =>
    sessions.create({
      location: { directory: AbsolutePath.make(project) },
      agent: Agent.ID.make("build"),
      model: Model.Ref.make({ id: Model.ID.make("restart"), providerID: Provider.ID.make("test") }),
    })

  const durableNotices = (sessions: Session.Interface, sessionID: Session.ID) =>
    Effect.map(sessions.context(sessionID), (messages) =>
      messages.filter((message) => message.type === "synthetic" && message.metadata?.source === "durable"),
    )

  it.live("cancels a nested durable call a handoff interrupts instead of saving it", () =>
    Effect.gen(function* () {
      const { llm, project, boot } = yield* world
      const tool = fake()
      let turns = 0
      yield* llm.serve((request) =>
        request.tools.some((item) => item.name === "fake_caller") && turns++ === 0
          ? TestLLM.toolCall("call-caller", "fake_caller", {})
          : TestLLM.text("Done", "done"),
      )
      const location = { directory: AbsolutePath.make(project) }
      const one = yield* boot(tool, location, yield* Deferred.make<void>(), true)
      const sessions = Context.get(one.app, Session.Service)
      const session = yield* create(sessions, project)
      yield* sessions.prompt({ sessionID: session.id, text: "run it" })
      yield* until(() => tool.waits.length === 1)
      const parts = yield* toolParts(sessions, session.id)
      expect(parts).toMatchObject([{ id: "call-caller", state: { status: "running" } }])
      expect(parts[0]?.state).not.toHaveProperty("data")

      expect(yield* Context.get(one.app, PersistentPty.Service).handoff()).not.toBeNull()
      yield* Scope.close(one.scope, Exit.void)
      expect(tool.cancels).toEqual([{ token: "work-1" }])
    }),
  )

  it.live("waits on a taken-over call again after a second restart without a second notice", () =>
    Effect.gen(function* () {
      const { llm, project, boot } = yield* world
      const tool = fake()
      let turns = 0
      yield* llm.serve((request) =>
        request.tools.some((item) => item.name === "fake_durable") && turns++ === 0
          ? TestLLM.toolCall("call-durable", "fake_durable", {})
          : TestLLM.text("Done", "done"),
      )
      const location = { directory: AbsolutePath.make(project) }
      const one = yield* boot(tool, location, yield* Deferred.make<void>())
      const first = Context.get(one.app, Session.Service)
      const session = yield* create(first, project)
      yield* first.prompt({ sessionID: session.id, text: "run it" })
      yield* until(() => tool.waits.length === 1)
      expect(yield* Context.get(one.app, PersistentPty.Service).handoff()).not.toBeNull()
      yield* Scope.close(one.scope, Exit.void)

      const two = yield* boot(tool, location, yield* Deferred.make<void>())
      yield* Context.get(two.app, SessionRestart.Service).resumeSuspendedSessions
      yield* until(() => tool.waits.length === 2)
      yield* until(() => turns >= 2)
      yield* Context.get(two.app, Session.Service).wait(session.id)
      expect(yield* Context.get(two.app, PersistentPty.Service).handoff()).not.toBeNull()
      yield* Scope.close(two.scope, Exit.void)
      expect(tool.cancels).toEqual([])

      const gate = yield* Deferred.make<void>()
      const three = yield* boot(tool, location, gate)
      yield* Effect.addFinalizer(() => Scope.close(three.scope, Exit.void))
      const third = Context.get(three.app, Session.Service)
      yield* Context.get(three.app, SessionRestart.Service).resumeSuspendedSessions
      yield* until(() => tool.waits.length === 3)
      expect(tool.waits[2]).toEqual({ token: "work-1" })
      expect(tool.starts).toEqual(["work-1"])
      const moved = (yield* toolParts(third, session.id)).filter((part) => part.state.status === "completed")
      expect(moved).toHaveLength(1)
      yield* Deferred.succeed(gate, undefined)
      while ((yield* durableNotices(third, session.id)).length === 0) yield* Effect.sleep(5)
      yield* until(() => turns >= 3)
      yield* third.wait(session.id)
      expect(yield* durableNotices(third, session.id)).toHaveLength(1)
      expect(tool.cancels).toEqual([])
    }),
  )

  it.live("recovers a takeover whose job started before the server crashed", () =>
    Effect.gen(function* () {
      const { llm, project, boot } = yield* world
      const tool = fake()
      let turns = 0
      yield* llm.serve((request) =>
        request.tools.some((item) => item.name === "fake_durable") && turns++ === 0
          ? TestLLM.toolCall("call-durable", "fake_durable", {})
          : TestLLM.text("Done", "done"),
      )
      const location = { directory: AbsolutePath.make(project) }
      const one = yield* boot(tool, location, yield* Deferred.make<void>())
      const first = Context.get(one.app, Session.Service)
      const session = yield* create(first, project)
      yield* first.prompt({ sessionID: session.id, text: "run it" })
      yield* until(() => tool.waits.length === 1)
      const assistantMessageID = (yield* first.context(session.id)).find((message) => message.type === "assistant")!.id
      // What a takeover leaves when the server dies right after starting its job: the job row, and the part running.
      yield* Context.get(one.app, Job.Service).start({
        id: "call-durable",
        type: "durable",
        title: "fake_durable",
        recovery: {
          kind: "durable",
          sessionID: session.id,
          assistantMessageID,
          callID: "call-durable",
          name: "fake_durable",
          data: { token: "work-1" },
        },
        background: true,
        run: Effect.never,
      })
      expect(yield* Context.get(one.app, PersistentPty.Service).handoff()).not.toBeNull()
      yield* Scope.close(one.scope, Exit.void)

      const gate = yield* Deferred.make<void>()
      const two = yield* boot(tool, location, gate)
      yield* Effect.addFinalizer(() => Scope.close(two.scope, Exit.void))
      const second = Context.get(two.app, Session.Service)
      yield* Context.get(two.app, SessionRestart.Service).resumeSuspendedSessions
      yield* until(() => tool.waits.length === 2)
      expect(yield* toolParts(second, session.id)).toMatchObject([
        {
          id: "call-durable",
          state: {
            status: "completed",
            content: [{ type: "text", text: expect.stringContaining("moved to the background") }],
          },
        },
      ])
      yield* until(() => turns >= 2)
      yield* second.wait(session.id)
      yield* Deferred.succeed(gate, undefined)
      while ((yield* durableNotices(second, session.id)).length === 0) yield* Effect.sleep(5)
      yield* until(() => turns >= 3)
      yield* second.wait(session.id)
      expect(yield* durableNotices(second, session.id)).toHaveLength(1)
      expect(tool.waits).toHaveLength(2)
      expect(tool.cancels).toEqual([])
    }),
  )
})
