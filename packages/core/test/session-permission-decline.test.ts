import { describe, expect } from "bun:test"
import { eq } from "drizzle-orm"
import { ChatCompletions } from "@opencode/ai/apis"
import { TestLLM } from "@opencode/ai/testing"
import { StreamEvent } from "@opencode/ai/effect"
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
import { Context, Deferred, Effect, Layer, Stream } from "effect"
import { tempGlobalLayer } from "./fixture/global"
import { offlineModels } from "./fixture/models"
import { tmpdirScoped } from "./fixture/tmpdir"
import { testEffect } from "./lib/effect"
import { eventually } from "./lib/eventually"
import { registerToolPlugin } from "./lib/tool"
import { languageModel } from "../../ai/test/lib/model"

const e2e = testEffect(Layer.empty)

const pluginSupervisor = makeLocationNode({
  name: "test/session-permission-decline-plugins",
  layer: Layer.effectDiscard(
    Effect.gen(function* () {
      const agents = yield* Agent.Service
      yield* agents.transform((editor) => {
        editor.update(Agent.ID.make("build"), (agent) => {
          agent.permissions = [{ action: "shell", resource: "*", effect: "ask" }]
        })
      })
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

const harness = Effect.fnUntraced(function* (full = false) {
  const dir = yield* tmpdirScoped()
  const location = Location.Ref.make({ directory: AbsolutePath.make(dir.path) })
  const global = yield* Layer.buildWithScope(tempGlobalLayer, yield* Effect.scope)
  const llmContext = yield* Layer.buildWithScope(llmLayer, yield* Effect.scope)
  const context = yield* Layer.buildWithScope(
    AppNodeBuilder.build(nodes, [
      Database.node.replace(Database.configured({ path: ":memory:" })),
      Global.node.replace(Layer.succeedContext(global)),
      offlineModels,
      Flag.node.replace(Flag.testLayer([], { overrides: full ? "full_codemode" : "-full_codemode" })),
      PluginSupervisor.node.replace(pluginSupervisor),
      LayerNodePlatform.aiClient.replace(Layer.succeedContext(llmContext)),
      SessionRunnerModel.node.replace(modelLayer),
    ]),
    yield* Effect.scope,
  )
  const locations = Context.get(context, LocationServiceMap.Service)
  const services = locations.get(location)
  yield* Plugin.Service.use((plugins) => plugins.awaitActivation).pipe(Effect.provide(services))
  const sessions = Context.get(context, Session.Service)
  const parent = yield* sessions.create({
    location,
    model: Model.Ref.make({ id: Model.ID.make("build"), providerID: Provider.ID.make("test") }),
  })
  return {
    sessions,
    locations,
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

const pending = (h: Harness) =>
  eventually(
    Effect.gen(function* () {
      const permission = yield* Permission.Service
      return yield* permission.forSession(h.parent.id)
    }).pipe(Effect.provide(h.services)),
    (requests) => requests.length > 0,
  )

/** Starts a turn whose shell call waits for permission, then rejects it. */
const decline = Effect.fnUntraced(function* (h: Harness) {
  yield* h.sessions.prompt({ sessionID: h.parent.id, text: "Run it" })
  const asked = yield* pending(h)
  yield* Effect.gen(function* () {
    const permission = yield* Permission.Service
    yield* permission.reply({ requestID: asked[0]!.id, reply: "reject" })
  }).pipe(Effect.provide(h.services))
  yield* h.sessions.wait(h.parent.id)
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

describe("location reload during a model request", () => {
  const cancelled = {
    type: "error",
    value: { error: { type: "aborted", message: "Permission request cancelled because the location shut down." } },
  }
  const success = { type: "text", value: expect.stringMatching(/^hello\s*$/) }
  for (const mode of ["shell", "execute", "full_codemode"] as const) {
    for (const effect of ["allow", "ask"] as const) {
      e2e.live(`handles ${mode} with ${effect} permission`, () =>
        Effect.gen(function* () {
          const h = yield* harness(mode === "full_codemode")
          const sessionID = h.parent.id
          yield* h.sessions.setPermissions({
            sessionID,
            permissions: [{ action: "shell", resource: "*", effect }],
          })
          const gate = yield* h.llm.gate()
          yield* h.llm.push(
            mode === "shell"
              ? TestLLM.toolCall("call-shell", "shell", { command: "echo hello" })
              : TestLLM.toolCall("call-shell", "execute", {
                  code: 'return (await tools.shell({command:"echo hello"})).output.trim()',
                }),
            TestLLM.text("done", "answer"),
          )
          yield* h.sessions.prompt({ sessionID, text: "Run it" })
          yield* gate.started
          yield* h.locations.reload
          yield* gate.release
          yield* h.sessions.wait(sessionID)

          const requests = yield* h.llm.requests()
          expect(requests).toHaveLength(2)
          const result =
            effect === "allow"
              ? success
              : mode === "shell"
                ? cancelled
                : { type: "text", value: expect.stringContaining("location shut down") }
          expect(requests[1].messages.at(-1)).toMatchObject({
            role: "tool",
            content: [{ result }],
          })
        }),
      )
    }
  }

  e2e.live("can retry a shell call after reload cancels its pending prompt", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const sessionID = h.parent.id
      yield* h.llm.push(
        TestLLM.toolCall("call-shell", "shell", { command: "echo hello" }),
        TestLLM.toolCall("retry", "shell", { command: "echo hello" }),
        TestLLM.text("done", "answer"),
      )
      yield* h.sessions.prompt({ sessionID, text: "Run it" })
      const [first] = yield* pending(h)
      yield* h.locations.reload
      const [retry] = yield* pending(h)
      expect(retry.id).not.toBe(first.id)
      yield* Permission.Service.use((permission) => permission.reply({ requestID: retry.id, reply: "once" })).pipe(
        Effect.provide(h.services),
      )
      yield* h.sessions.wait(sessionID)
      const requests = yield* h.llm.requests()
      expect(requests).toHaveLength(3)
      expect(requests[1].messages.at(-1)).toMatchObject({
        role: "tool",
        content: [{ result: cancelled }],
      })
      expect(requests[2].messages.at(-1)).toMatchObject({ role: "tool", content: [{ id: "retry", result: success }] })
    }),
  )
})

describe("declining a permission", () => {
  for (const ended of [false, true])
  e2e.live(`stops pending siblings when result delivery throws after stream ${ended ? "ends" : "waits"}`, () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const results: unknown[] = []
      const streamed = yield* Deferred.make<void>()
      yield* h.bus.subscribe(SessionEvent.Step.Streamed).pipe(
        Stream.filter((event) => event.data.sessionID === h.parent.id),
        Stream.runForEach(() => Deferred.succeed(streamed, undefined).pipe(Effect.asVoid)),
        Effect.forkScoped({ startImmediately: true }),
      )
      const replies: Array<{ sessionID: string; requestID: string; reply: string }> = []
      yield* h.bus.subscribe(Permission.Event.Replied).pipe(
        Stream.filter((event) => event.data.sessionID === h.parent.id),
        Stream.runForEach((event) => Effect.sync(() => void replies.push(event.data))),
        Effect.forkScoped({ startImmediately: true }),
      )
      const invoke = (id: string) => StreamEvent.toolCall({ id, name: "shell", input: { command: "printf done" } })
      const failing = Object.defineProperty(invoke("failing"), Symbol.for("@opencode/plugin/tool-settlement"), {
        value: () => {
          throw new Error("delivery failed")
        },
      })
      const sibling = Object.defineProperty(invoke("sibling"), Symbol.for("@opencode/plugin/tool-settlement"), {
        value: (result: unknown) => results.push(result),
      })
      yield* h.llm.push(ended ? Stream.fromIterable([failing, sibling]) : TestLLM.hangAfter(failing, sibling))
      yield* h.sessions.prompt({ sessionID: h.parent.id, text: "Run both" })
      const siblingID = yield* Effect.gen(function* () {
        const permission = yield* Permission.Service
        const asks = yield* eventually(permission.forSession(h.parent.id), (requests) => requests.length === 2)
        const first = asks.find((ask) => ask.source?.type === "tool" && ask.source.id === "failing")
        const other = asks.find((ask) => ask.source?.type === "tool" && ask.source.id === "sibling")
        if (!first || !other) return yield* Effect.die(new Error("Missing permission request"))
        if (ended) yield* Deferred.await(streamed).pipe(Effect.timeout("5 seconds"))
        yield* permission.reply({ requestID: first.id, reply: "once" })
        return other.id
      }).pipe(Effect.provide(h.services))
      yield* h.sessions.wait(h.parent.id).pipe(Effect.timeout("5 seconds"))
      expect(results).toEqual([{ status: "interrupted" }])
      expect(yield* Permission.Service.use((permission) => permission.forSession(h.parent.id)).pipe(Effect.provide(h.services))).toEqual([])
      expect(replies).toContainEqual({ sessionID: h.parent.id, requestID: siblingID, reply: "withdrawn" })
    }),
  )

  e2e.live("a pre-withdrawn call settles in the same stream without asking permission", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const results: unknown[] = []
      const received = yield* Deferred.make<void>()
      const part = StreamEvent.toolCall({ id: "stale", name: "shell", input: { command: "printf pending" } })
      Object.defineProperty(part, Symbol.for("@opencode/plugin/tool-withdrawal"), { value: AbortSignal.abort() })
      Object.defineProperty(part, Symbol.for("@opencode/plugin/tool-settlement"), {
        value: (result: unknown) => {
          results.push(result)
          Deferred.doneUnsafe(received, Effect.void)
        },
      })
      yield* h.llm.push(
        Stream.concat(
          Stream.succeed(part),
          Stream.unwrap(Deferred.await(received).pipe(Effect.as(Stream.fromIterable(TestLLM.text("done", "answer"))))),
        ),
      )
      yield* h.sessions.prompt({ sessionID: h.parent.id, text: "Run it" })
      yield* h.sessions.wait(h.parent.id).pipe(Effect.timeout("5 seconds"))
      expect(results).toEqual([{ status: "error", message: "Tool call withdrawn by provider" }])
      expect(yield* h.llm.requests()).toHaveLength(1)
      expect(yield* row(h)).toMatchObject({ outcome: "succeeded" })
    }),
  )

  e2e.live("returns a correction once to the waiting stream without a second model request", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const results: unknown[] = []
      const received = yield* Deferred.make<void>()
      const part = StreamEvent.toolCall({ id: "corrected", name: "shell", input: { command: "printf pending" } })
      Object.defineProperty(part, Symbol.for("@opencode/plugin/tool-settlement"), {
        value: (result: unknown) => {
          results.push(result)
          Deferred.doneUnsafe(received, Effect.void)
        },
      })
      yield* h.llm.push(
        Stream.concat(
          Stream.succeed(part),
          Stream.unwrap(Deferred.await(received).pipe(Effect.as(Stream.fromIterable(TestLLM.text("done", "answer"))))),
        ),
      )
      yield* h.sessions.prompt({ sessionID: h.parent.id, text: "Run it" })
      const [ask] = yield* pending(h)
      yield* Permission.Service.use((permission) =>
        permission.reply({ requestID: ask!.id, reply: "reject", message: "List files instead" }),
      ).pipe(Effect.provide(h.services))
      yield* h.sessions.wait(h.parent.id).pipe(Effect.timeout("5 seconds"))
      expect(results).toEqual([{ status: "error", message: "List files instead" }])
      expect(yield* h.llm.requests()).toHaveLength(1)
      expect(yield* row(h)).toMatchObject({ outcome: "succeeded" })
    }),
  )

  e2e.live("declining an ordinary sibling releases a provider waiting on another call", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const results: unknown[] = []
      const invoke = (id: string) => StreamEvent.toolCall({ id, name: "shell", input: { command: "printf pending" } })
      const parked = Object.defineProperty(invoke("waiting"), Symbol.for("@opencode/plugin/tool-settlement"), {
        value: (result: unknown) => results.push(result),
      })
      yield* h.llm.push(TestLLM.hangAfter(parked, invoke("ordinary")))
      yield* h.sessions.prompt({ sessionID: h.parent.id, text: "Run both" })
      yield* Effect.gen(function* () {
        const permission = yield* Permission.Service
        const asks = yield* eventually(permission.forSession(h.parent.id), (requests) => requests.length === 2)
        const ordinary = asks.find((ask) => ask.source?.type === "tool" && ask.source.id === "ordinary")
        if (!ordinary) return yield* Effect.die(new Error("Missing ordinary request"))
        yield* permission.reply({ requestID: ordinary.id, reply: "reject" })
      }).pipe(Effect.provide(h.services))
      yield* h.sessions.wait(h.parent.id).pipe(Effect.timeout("5 seconds"))
      expect(yield* row(h)).toMatchObject({ outcome: "interrupted" })
      expect(results).toEqual([{ status: "interrupted" }])
    }),
  )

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

  e2e.live("leaves input admitted during the permission wait parked", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      yield* h.llm.push(TestLLM.toolCall("call-decline", "shell", { command: "printf declined" }))
      yield* h.sessions.prompt({ sessionID: h.parent.id, text: "Run it" })
      const asked = yield* pending(h)
      // Admitted while the permission waits, so it belongs behind the declined turn.
      yield* h.sessions.prompt({ sessionID: h.parent.id, text: "Follow up" })
      yield* Effect.gen(function* () {
        const permission = yield* Permission.Service
        yield* permission.reply({ requestID: asked[0]!.id, reply: "reject" })
      }).pipe(Effect.provide(h.services))
      yield* h.sessions.wait(h.parent.id)

      expect(yield* h.llm.requests()).toHaveLength(1)
    }),
  )
})
