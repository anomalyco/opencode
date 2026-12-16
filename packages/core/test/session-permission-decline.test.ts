import { describe, expect } from "bun:test"
import { eq } from "drizzle-orm"
import { ChatCompletions } from "@opencode/ai/apis"
import { TestLLM } from "@opencode/ai/testing"
import { Agent } from "@opencode/core/agent"
import { Bus } from "@opencode/core/bus"
import { Config } from "@opencode/core/config"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { LayerNodePlatform } from "@opencode/core/effect/app-node-platform"
import { Environment } from "@opencode/core/environment/index"
import { FileAccess } from "@opencode/core/file-access"
import { Flag } from "@opencode/core/flag"
import { Job } from "@opencode/core/job"
import { KV } from "@opencode/core/kv"
import { Location } from "@opencode/core/location"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { Model } from "@opencode/core/model"
import { Permission } from "@opencode/core/permission"
import { Plugin } from "@opencode/core/plugin"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { PluginSupervisor } from "@opencode/core/plugin/supervisor"
import { Provider } from "@opencode/core/provider"
import { RipgrepBinary } from "@opencode/core/ripgrep/binary"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionEvent } from "@opencode/core/session/event"
import { SessionExecution } from "@opencode/core/session/execution"
import { SessionRestart } from "@opencode/core/session/execution/restart"
import { SessionRunnerModel } from "@opencode/core/session/runner/model"
import { SessionTable } from "@opencode/core/session/sql"
import { SessionStore } from "@opencode/core/session/store"
import { Shell } from "@opencode/core/shell"
import { ShellSelect } from "@opencode/core/shell/select"
import { Tool } from "@opencode/core/tool"
import { ShellTool } from "@opencode/core/tool/plugin/shell"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { Context, Effect, Layer, Schema, Stream } from "effect"
import { tempGlobalLayer } from "./fixture/global"
import { offlineModels } from "./fixture/models"
import { tmpdirScoped } from "./fixture/tmpdir"
import { testEffect } from "./lib/effect"
import { registerToolPlugin } from "./lib/tool"
import { languageModel } from "../../ai/test/lib/model"

const e2e = testEffect(Layer.empty)

const pluginSupervisor = makeLocationNode({
  name: "test/session-permission-decline-plugins",
  layer: Layer.effectDiscard(
    Effect.gen(function* () {
      const hooks = yield* PluginHooks.Service
      yield* registerToolPlugin(ShellTool.Plugin, {}, (name, callback) => hooks.register("tool", name, callback))
    }),
  ),
  deps: [
    Agent.node,
    Bus.node,
    Config.node,
    Environment.node,
    FileAccess.node,
    Flag.node,
    Job.node,
    Location.node,
    Model.node,
    Permission.node,
    PluginHooks.node,
    RipgrepBinary.node,
    Session.node,
    Shell.node,
    ShellSelect.node,
    Tool.node,
  ],
})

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
])

const modelLayer = Layer.succeed(
  SessionRunnerModel.Service,
  SessionRunnerModel.Service.of({
    select: (session) => Effect.fail(new SessionRunnerModel.ModelNotSelectedError({ sessionID: session.id })),
    resolve: () =>
      Effect.succeed(
        SessionRunnerModel.resolved(
          languageModel({
            id: "build",
            provider: "test",
            api: ChatCompletions.with({ baseURL: "https://api.openai.com/v1", metadataKey: "openai" }),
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

const llmLayer = TestLLM.layer({ fallback: TestLLM.text("unexpected request", "unexpected") })

const harness = Effect.fnUntraced(function* (flags = "-full_codemode") {
  const dir = yield* tmpdirScoped()
  const location = Location.Ref.make({ directory: AbsolutePath.make(dir.path) })
  const global = yield* Layer.buildWithScope(tempGlobalLayer, yield* Effect.scope)
  const llmContext = yield* Layer.buildWithScope(llmLayer, yield* Effect.scope)
  const context = yield* Layer.buildWithScope(
    AppNodeBuilder.build(nodes, [
      Database.node.replace(Database.configured({ path: ":memory:" })),
      Global.node.replace(Layer.succeedContext(global)),
      offlineModels,
      Flag.node.replace(Flag.testLayer([], { overrides: flags })),
      PluginSupervisor.node.replace(pluginSupervisor),
      LayerNodePlatform.aiClient.replace(Layer.succeedContext(llmContext)),
      SessionRunnerModel.node.replace(modelLayer),
    ]),
    yield* Effect.scope,
  )
  const services = Context.get(context, LocationServiceMap.Service).get(location)
  yield* Plugin.Service.use((plugins) => plugins.awaitActivation).pipe(Effect.provide(services))
  yield* Agent.Service.use((agents) =>
    agents.transform((editor) => {
      editor.update(Agent.ID.make("build"), (agent) => {
        agent.permissions = [
          { action: "*", resource: "*", effect: "ask" },
          { action: "webfetch", resource: "https://example.invalid/blocked", effect: "deny" },
        ]
      })
    }),
  ).pipe(Effect.provide(services))
  const sessions = Context.get(context, Session.Service)
  const parent = yield* sessions.create({
    location,
    model: Model.Ref.make({ id: Model.ID.make("build"), providerID: Provider.ID.make("test") }),
  })
  return {
    sessions,
    parent,
    services,
    bus: Context.get(context, Bus.Service),
    llm: Context.get(llmContext, TestLLM.Test),
    store: Context.get(context, SessionStore.Service),
    restart: Context.get(context, SessionRestart.Service),
    database: Context.get(context, Database.Service),
  }
})

type Harness = Effect.Success<ReturnType<typeof harness>>

/** Reject even an unexpected second request so a script that keeps running fails the assertion instead of hanging. */
const decline = Effect.fnUntraced(function* (h: Harness, options?: { message?: string; followUp?: "queue" | "steer" }) {
  const sessionID = h.parent.id
  const asked: string[] = []
  yield* h.bus.subscribe(Permission.Event.Asked).pipe(
    Stream.filter((event) => event.data.sessionID === sessionID),
    Stream.runForEach((event) =>
      Effect.gen(function* () {
        asked.push(event.data.action)
        if (options?.followUp && asked.length === 1)
          yield* h.sessions.prompt({ sessionID, text: "Follow up", delivery: options.followUp })
        const permission = yield* Permission.Service
        yield* permission.reply({ requestID: event.data.id, reply: "reject", message: options?.message })
      }).pipe(Effect.provide(h.services)),
    ),
    Effect.forkScoped({ startImmediately: true }),
  )
  yield* h.sessions.prompt({ sessionID, text: "Run it" })
  yield* h.sessions.wait(sessionID)
  return asked
})

const row = (h: Harness) =>
  h.database.db
    .select({
      suspended: SessionTable.time_suspended,
      idle: SessionTable.time_idle,
      outcome: SessionTable.idle_outcome,
    })
    .from(SessionTable)
    .where(eq(SessionTable.id, h.parent.id))
    .get()
    .pipe(
      Effect.orDie,
      Effect.map((value) => value!),
    )

describe("declining a permission", () => {
  e2e.live("settles as a user interruption and releases the execution claim", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const interruptions: string[] = []
      yield* h.bus.subscribe(SessionEvent.Execution.Interrupted).pipe(
        Stream.filter((event) => event.data.sessionID === h.parent.id),
        Stream.runForEach((event) => Effect.sync(() => void interruptions.push(event.data.reason))),
        Effect.forkScoped({ startImmediately: true }),
      )
      yield* h.llm.push(TestLLM.toolCall("call-decline", "shell", { command: "printf declined" }))
      yield* decline(h)

      // Declining is the user stopping the turn: one interrupted terminal, no durable claim.
      expect(interruptions).toEqual(["user"])
      expect(yield* h.store.listSuspended()).not.toContain(h.parent.id)
      expect(yield* row(h)).toMatchObject({ suspended: null, outcome: "interrupted" })
      expect((yield* row(h)).idle).not.toBeNull()
      expect(yield* h.llm.requests()).toHaveLength(1)

      // A restart does not mistake the declined turn for one that was interrupted by a shutdown.
      yield* h.restart.resumeSuspendedSessions
      yield* h.sessions.wait(h.parent.id)
      expect(yield* h.llm.requests()).toHaveLength(1)
      expect(yield* h.sessions.context(h.parent.id)).not.toContainEqual(
        expect.objectContaining({
          type: "synthetic",
          metadata: expect.objectContaining({ notice: "restart" }),
        }),
      )
    }),
  )

  for (const [action, call, flags] of [
    ["shell", 'tools.shell({ command: "printf declined" })', "full_codemode,codemode_repl"],
    ["edit", 'Bun.write("declined.txt", "no")', "full_codemode,-codemode_repl"],
    ["webfetch", 'fetch("https://example.invalid/first")', "-full_codemode"],
  ]) {
    e2e.live(`stops execute on a declined ${action} even if the script catches errors`, () =>
      Effect.gen(function* () {
        const h = yield* harness(flags)
        const code = `try { await ${call} } catch {} await fetch("https://example.invalid/second")`
        yield* h.llm.push(TestLLM.toolCall("call-execute", "execute", { code }))
        const asked = yield* decline(h, { followUp: "queue" })

        expect(asked).toEqual([action])
        expect(yield* h.llm.requests()).toHaveLength(1)
        expect(yield* row(h)).toMatchObject({ suspended: null, outcome: "interrupted" })
        expect(yield* h.sessions.inbox(h.parent.id)).toMatchObject([{ type: "user", delivery: "queue" }])
        const parts = (yield* h.sessions.context(h.parent.id)).flatMap((m) => (m.type === "assistant" ? m.content : []))
        expect(parts.find((part) => part.type === "tool")).toMatchObject({
          id: "call-execute",
          state: { status: "error", error: { type: "aborted", message: "The user declined this tool call" } },
        })
      }),
    )
  }

  e2e.live("stops execute on a decline wrapped by a plugin tool", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      yield* Tool.Service.use((tools) =>
        tools.transform((editor) =>
          editor.add({
            name: "wrapped",
            description: "A plugin reporting a declined permission",
            input: Schema.Struct({}),
            execute: () =>
              Effect.fail(new Tool.Error({ message: "Wrapped decline", error: new Permission.DeclinedError() })),
          }),
        ),
      ).pipe(Effect.provide(h.services))
      yield* h.llm.push(TestLLM.toolCall("call-execute", "execute", { code: "await tools.wrapped()" }))
      yield* h.sessions.prompt({ sessionID: h.parent.id, text: "Run it" })
      yield* h.sessions.wait(h.parent.id)
      expect(yield* h.llm.requests()).toHaveLength(1)
      expect(yield* row(h)).toMatchObject({ outcome: "interrupted" })
    }),
  )

  e2e.live("lets execute catch a policy denial and a rejection with feedback", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const code = `
        const messages = []
        try { await fetch("https://example.invalid/blocked") } catch (e) { messages.push(e.message) }
        try { await fetch("https://example.invalid/ask") } catch (e) { messages.push(e.message) }
        return messages
      `
      yield* h.llm.push(TestLLM.toolCall("call-execute", "execute", { code }))
      expect(yield* decline(h, { message: "Use a local file instead" })).toEqual(["webfetch"])
      const requests = yield* h.llm.requests()
      expect(requests).toHaveLength(2)
      expect(JSON.stringify(requests[1].messages)).toContain("Permission denied: webfetch")
      expect(JSON.stringify(requests[1].messages)).toContain("Use a local file instead")
    }),
  )

  e2e.live("leaves input admitted during the permission wait parked", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      yield* h.llm.push(TestLLM.toolCall("call-decline", "shell", { command: "printf declined" }))
      expect(yield* decline(h, { followUp: "steer" })).toEqual(["shell"])
      expect(yield* h.llm.requests()).toHaveLength(1)
    }),
  )
})
