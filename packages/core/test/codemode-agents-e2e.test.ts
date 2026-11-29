import { describe, expect } from "bun:test"
import path from "path"
import { AIError, InvalidRequestError, LLMEvent, LanguageModel } from "@opencode/ai/effect"
import type { LLMClientService, LLMRequest } from "@opencode/ai/effect"
import { OpenAIChat } from "@opencode/ai/protocols"
import { TestLLM } from "@opencode/ai/testing"
import { Agent } from "@opencode/core/agent"
import { Bus } from "@opencode/core/bus"
import { CodeModeAgents } from "@opencode/core/codemode/agents"
import { Config } from "@opencode/core/config"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { LayerNodePlatform } from "@opencode/core/effect/app-node-platform"
import { Environment } from "@opencode/core/environment/index"
import { FileAccess } from "@opencode/core/file-access"
import { Flag } from "@opencode/core/flag"
import { Job } from "@opencode/core/job"
import { JobTable } from "@opencode/core/job/sql"
import { KV } from "@opencode/core/kv"
import { Location } from "@opencode/core/location"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { Model } from "@opencode/core/model"
import { Permission } from "@opencode/core/permission"
import { Plugin } from "@opencode/core/plugin"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { PluginSupervisor } from "@opencode/core/plugin/supervisor"
import { Provider } from "@opencode/core/provider"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionEvent } from "@opencode/core/session/event"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionExecution } from "@opencode/core/session/execution"
import { SessionRestart } from "@opencode/core/session/execution/restart"
import { SessionRunnerModel } from "@opencode/core/session/runner/model"
import { SessionStore } from "@opencode/core/session/store"
import { SubagentJob } from "@opencode/core/session/subagent-job"
import { Shell } from "@opencode/core/shell"
import { ShellResult } from "@opencode/core/shell/result"
import { ShellSelect } from "@opencode/core/shell/select"
import { Skill } from "@opencode/core/skill"
import { Tool } from "@opencode/core/tool"
import { CodeModeAgentsPlugin } from "@opencode/core/tool/plugin/codemode-agents"
import { ShellTool } from "@opencode/core/tool/plugin/shell"
import { SubagentTool } from "@opencode/core/tool/plugin/subagent"
import { ID, type Info } from "@opencode/schema/shell"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { Clock, Context, Deferred, Effect, Fiber, Layer, Queue, Scope, Stream } from "effect"
import { TestClock } from "effect/testing"
import { tempGlobalLayer } from "./fixture/global"
import { offlineModels } from "./fixture/models"
import { tmpdirScoped } from "./fixture/tmpdir"
import { testEffect } from "./lib/effect"
import { registerToolPlugin } from "./lib/tool"

const e2e = testEffect(Layer.empty)

const pluginSupervisor = makeLocationNode({
  name: "test/codemode-agents-plugins",
  layer: Layer.effectDiscard(
    Effect.gen(function* () {
      const hooks = yield* PluginHooks.Service
      yield* registerToolPlugin(CodeModeAgentsPlugin.Plugin, {
        session: { hook: (name, callback, options) => hooks.register("session", name, callback, options) },
      })
      yield* registerToolPlugin(ShellTool.Plugin)
      yield* registerToolPlugin(SubagentTool.Plugin, {}, (name, callback) => hooks.register("tool", name, callback))
    }),
  ),
  deps: [
    Agent.node,
    CodeModeAgents.node,
    Config.node,
    Environment.node,
    FileAccess.node,
    Flag.node,
    Job.node,
    Location.node,
    Model.node,
    Permission.node,
    PluginHooks.node,
    Session.node,
    Shell.node,
    ShellSelect.node,
    Skill.node,
    Bus.node,
    SubagentJob.node,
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

// Each agent gets a model named after it, so a responder can answer the parent and its children apart.
const modelLayer = Layer.succeed(
  SessionRunnerModel.Service,
  SessionRunnerModel.Service.of({
    select: (session) => Effect.fail(new SessionRunnerModel.ModelNotSelectedError({ sessionID: session.id })),
    resolve: (_session, _available, request) =>
      Effect.succeed(
        SessionRunnerModel.resolved(
          LanguageModel.make({ id: request.agent, provider: "test", route: OpenAIChat.route }),
          {
            capabilities: { tools: true, input: ["text"], output: ["text"] },
            cost: [],
            limit: { context: 200_000, output: 32_000 },
          },
        ),
      ),
  }),
)

type Response = TestLLM.Response

const script = (responses: Record<string, ReadonlyArray<Response>>) => {
  const queues = new Map(Object.entries(responses).map(([agent, queue]) => [agent, [...queue]]))
  return (request: { readonly model: { readonly id: string } }) =>
    queues.get(request.model.id)?.shift() ?? TestLLM.text("unexpected request", "unexpected")
}

interface FakeShellEntry {
  info: Info
  readonly done: Deferred.Deferred<ShellResult.Result>
}

interface FakeShellOptions {
  readonly onStop?: (id: ID, reason: Shell.StopReason) => Effect.Effect<void>
}

const makeFakeShell = (dir: string, scope: Scope.Scope, options?: FakeShellOptions) =>
  Effect.gen(function* () {
    const entries = new Map<ID, FakeShellEntry>()
    const created = yield* Queue.unbounded<Info>()

    const finish = (id: ID, output: string, exit = 0) =>
      Effect.gen(function* () {
        const entry = entries.get(id)
        if (!entry) throw new Error(`Unknown fake shell: ${id}`)
        const completed = yield* Clock.currentTimeMillis
        entry.info = {
          ...entry.info,
          status: "exited",
          exit,
          time: { ...entry.info.time, completed },
        }
        yield* Deferred.succeed(entry.done, {
          info: entry.info,
          capture: { output, truncated: false },
        })
      })

    const service = Shell.Service.of({
      create: (input, before) =>
        Effect.gen(function* () {
          const invocation = {
            command: input.command,
            cwd: input.cwd ?? dir,
            shell: input.shell ?? "/bin/sh",
            env: {} as Record<string, string>,
            timeout: input.timeout ?? 0,
          }
          if (before) yield* before(invocation)
          const id = ID.create()
          const started = yield* Clock.currentTimeMillis
          const info: Info = {
            id,
            status: "running",
            command: invocation.command,
            cwd: invocation.cwd,
            shell: invocation.shell,
            file: path.join(dir, `${id}.log`),
            metadata: input.metadata ?? {},
            time: { started },
          }
          entries.set(id, { info, done: Deferred.makeUnsafe<ShellResult.Result>() })
          yield* Queue.offer(created, info)
          return info
        }),
      list: () => Effect.sync(() => [...entries.values()].filter((e) => e.info.status === "running").map((e) => e.info)),
      get: (id) =>
        Effect.suspend(() => {
          const entry = entries.get(id)
          if (!entry) return Effect.fail(new Shell.NotFoundError({ id }))
          return Effect.succeed(entry.info)
        }),
      wait: (id) =>
        Effect.suspend(() => {
          const entry = entries.get(id)
          if (!entry) return Effect.fail(new Shell.NotFoundError({ id }))
          return Deferred.await(entry.done).pipe(Effect.map((result) => result.info))
        }),
      result: (started) =>
        Effect.suspend(() => {
          const entry = entries.get(started.id)
          if (!entry) return Effect.succeed({ info: started, capture: undefined })
          return Deferred.await(entry.done)
        }),
      timeout: (id) =>
        Effect.suspend(() => {
          const entry = entries.get(id)
          if (!entry) return Effect.fail(new Shell.NotFoundError({ id }))
          return Effect.succeed(entry.info)
        }),
      stop: (id, reason) =>
        Effect.gen(function* () {
          const entry = entries.get(id)
          if (!entry) return yield* new Shell.NotFoundError({ id })
          if (options?.onStop) yield* options.onStop(id, reason)
          if (entry.info.status === "running") {
            const completed = yield* Clock.currentTimeMillis
            entry.info = { ...entry.info, status: reason, time: { ...entry.info.time, completed } }
            yield* Deferred.succeed(entry.done, {
              info: entry.info,
              capture: { output: "", truncated: false },
            })
          }
          return entry.info
        }),
      byToolCall: () => Effect.succeed(undefined),
      output: () => Effect.succeed(ShellResult.unavailable),
      remove: (id) =>
        Effect.sync(() => {
          entries.delete(id)
        }),
      watch: (effect) => effect.pipe(Effect.forkIn(scope, { startImmediately: true }), Effect.asVoid),
      handoffPrepared: () => false,
    })

    return {
      layer: Layer.succeed(Shell.Service, service),
      nextCreated: Queue.take(created),
      finish,
    }
  })

interface HarnessOptions {
  readonly fullCodeMode?: boolean
  readonly codemodeAgents?: boolean
  readonly subagentDepth?: number
  readonly onShellStop?: FakeShellOptions["onStop"]
  readonly onJobWait?: (input: { readonly id: string; readonly timeout?: number }) => Effect.Effect<void>
  readonly onJobWaitSettled?: (input: { readonly id: string; readonly timeout?: number }) => Effect.Effect<void>
  readonly onJobBlock?: (input: { readonly id: string; readonly sessionID: Session.ID }) => Effect.Effect<void>
}

const harness = Effect.fnUntraced(function* (options?: HarnessOptions) {
  const dir = yield* tmpdirScoped()
  const codemodeAgents = options?.codemodeAgents ?? true
  yield* Effect.promise(() =>
    Bun.write(
      path.join(dir.path, "opencode.json"),
      JSON.stringify({
        experimental: {
          codemode_agents: codemodeAgents,
          ...(options?.fullCodeMode ? { full_codemode: true } : {}),
          ...(options?.subagentDepth === undefined ? {} : { subagent_depth: options.subagentDepth }),
        },
      }),
    ),
  )
  const location = Location.Ref.make({ directory: AbsolutePath.make(dir.path) })
  const scope = yield* Effect.scope
  const global = yield* Layer.buildWithScope(tempGlobalLayer, scope)
  const llmContext = yield* Layer.buildWithScope(
    TestLLM.testLayer({ fallback: TestLLM.text("fallback", "fallback") }),
    scope,
  )
  const fakeShell = yield* makeFakeShell(dir.path, scope, { onStop: options?.onShellStop })
  const baseContext = yield* Layer.buildWithScope(
    AppNodeBuilder.build(LayerNode.group([Database.node, Bus.node, Job.node]), [
      Database.node.replace(Database.configured({ path: ":memory:" })),
      Global.node.replace(Layer.succeedContext(global)),
    ]),
    scope,
  )
  const baseJobs = Context.get(baseContext, Job.Service)
  const wrappedJobs =
    options?.onJobWait !== undefined || options?.onJobWaitSettled !== undefined || options?.onJobBlock !== undefined
      ? Job.Service.of({
          ...baseJobs,
          wait: (input) =>
            (options.onJobWait ? options.onJobWait(input) : Effect.void).pipe(
              Effect.andThen(baseJobs.wait(input)),
              Effect.tap(() => (options.onJobWaitSettled ? options.onJobWaitSettled(input) : Effect.void)),
            ),
          block: (input) =>
            (options.onJobBlock ? options.onJobBlock(input) : Effect.void).pipe(Effect.andThen(baseJobs.block(input))),
        })
      : baseJobs
  const context = yield* Layer.buildWithScope(
    AppNodeBuilder.build(nodes, [
      Database.node.replace(Layer.succeed(Database.Service, Context.get(baseContext, Database.Service))),
      Bus.node.replace(Layer.succeed(Bus.Service, Context.get(baseContext, Bus.Service))),
      Job.node.replace(Layer.succeed(Job.Service, wrappedJobs)),
      Global.node.replace(Layer.succeedContext(global)),
      offlineModels,
      PluginSupervisor.node.replace(pluginSupervisor),
      Shell.node.replace(fakeShell.layer),
      LayerNodePlatform.llmClient.replace(Layer.succeedContext(llmContext as Context.Context<LLMClientService>)),
      SessionRunnerModel.node.replace(modelLayer),
    ]),
    scope,
  )
  const locations = Context.get(context, LocationServiceMap.Service)
  yield* Plugin.Service.use((plugins) => plugins.awaitActivation).pipe(Effect.provide(locations.get(location)))
  yield* Agent.Service.use((agents) =>
    agents.transform((editor) => {
      editor.update(Agent.ID.make("build"), (agent) => {
        agent.permissions.push({ action: "*", resource: "*", effect: "allow" })
      })
      editor.update(Agent.ID.make("reviewer"), (agent) => {
        agent.mode = "subagent"
        agent.permissions.push({ action: "*", resource: "*", effect: "allow" })
      })
      editor.update(Agent.ID.make("helper"), (agent) => {
        agent.mode = "subagent"
        agent.permissions.push({ action: "*", resource: "*", effect: "allow" })
      })
      editor.update(Agent.ID.make("readonly"), (agent) => {
        agent.mode = "subagent"
        agent.permissions.push({ action: "*", resource: "*", effect: "deny" })
      })
    }),
  ).pipe(Effect.provide(locations.get(location)))
  const sessions = Context.get(context, Session.Service)
  const parent = yield* sessions.create({
    location,
    model: Model.Ref.make({ id: Model.ID.make("build"), providerID: Provider.ID.make("test") }),
  })
  const llm = Context.get(llmContext, TestLLM.Test)
  // Runs `code` as the parent's execute call and returns what the script returned, as the model reads it.
  const run = (code: string, responses: Record<string, ReadonlyArray<Response>>) =>
    Effect.gen(function* () {
      yield* llm.serve(
        script({
          ...responses,
          build: [
            TestLLM.toolCall("call-execute", "execute", { code }),
            ...(responses.build ?? []),
            TestLLM.text("done", "done"),
          ],
        }),
      )
      yield* sessions.prompt({ sessionID: parent.id, text: "Run the script" })
      yield* sessions.wait(parent.id)
      const part = (yield* sessions.context(parent.id))
        .flatMap((message) => (message.type === "assistant" ? message.content : []))
        .find((item) => item.type === "tool" && item.id === "call-execute")
      if (part?.type !== "tool" || part.state.status !== "completed")
        throw new Error(`execute did not complete: ${JSON.stringify(part)}`)
      return part.state.content.flatMap((item) => (item.type === "text" ? [item.text] : [])).join("\n")
    })
  const store = Context.get(context, SessionStore.Service)
  const restart = Context.get(context, SessionRestart.Service)
  const jobs = Context.get(context, Job.Service)
  const bus = Context.get(context, Bus.Service)
  const db = Context.get(context, Database.Service).db
  return { sessions, parent, location, llm, run, store, restart, jobs, bus, db, fakeShell }
})

const toolNames = (request: LLMRequest) => request.tools.map((tool) => tool.name)
const text = (request: LLMRequest) => JSON.stringify(request.messages)
const systemText = (request: LLMRequest) => request.system.map((part) => part.text).join("\n")

describe("agent()", () => {
  e2e.live("returns the value a child recorded through structured_output, after it fixed what failed the schema", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const result = yield* h.run(
        `return await agent("Find bugs in src", { agent: "reviewer", label: "bug hunt", schema: { type: "object", properties: { bugs: { type: "array", items: { type: "string" } } }, required: ["bugs"], additionalProperties: false } })`,
        {
          reviewer: [
            TestLLM.toolCall("call-bad", "structured_output", { bugs: "off by one" }),
            TestLLM.toolCall("call-good", "structured_output", { bugs: ["off by one"] }),
            TestLLM.text("Recorded", "child-done"),
          ],
        },
      )
      expect(JSON.parse(result)).toEqual({ bugs: ["off by one"] })

      const requests = yield* h.llm.requests()
      const child = requests.filter((request) => request.model.id === "reviewer")
      // Accepted structured_output ends the child's turn immediately: no 3rd model step.
      expect(child).toHaveLength(2)
      expect(child[0]?.tools.find((tool) => tool.name === "structured_output")).toMatchObject({
        inputSchema: {
          type: "object",
          properties: { bugs: { type: "array", items: { type: "string" } } },
          required: ["bugs"],
          additionalProperties: false,
        },
      })
      expect(text(child[0]!)).toContain("Find bugs in src")
      expect(text(child[1]!)).toContain("does not match the required schema")
      // Only children with a schema see the tool.
      expect(requests.filter((request) => request.model.id === "build").flatMap(toolNames)).not.toContain(
        "structured_output",
      )
      const [session] = (yield* h.sessions.list({ parentID: h.parent.id })).data
      expect(session?.title).toBe("bug hunt")
    }),
  )

  e2e.live("lets a deny-by-default subagent (like explore) call structured_output", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const result = yield* h.run(
        `return await agent("Check auth", { agent: "readonly", schema: { type: "object", properties: { ok: { type: "boolean" } }, required: ["ok"], additionalProperties: false } })`,
        {
          readonly: [
            TestLLM.toolCall("call-ok", "structured_output", { ok: true }),
            TestLLM.text("Done", "readonly-done"),
          ],
        },
      )
      expect(JSON.parse(result)).toEqual({ ok: true })
      const child = (yield* h.llm.requests()).filter((request) => request.model.id === "readonly")
      expect(child).toHaveLength(1)
    }),
  )

  e2e.effect("lets a deny-by-default subagent (like explore) see and call wait", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const startJobAndWait = Stream.unwrap(
        Effect.gen(function* () {
          const [child] = (yield* h.sessions.list({ parentID: h.parent.id })).data
          if (!child) throw new Error("missing worker")
          const job = yield* h.jobs.start({
            id: "job_readonly_wait",
            type: "shell",
            title: "readonly cmd",
            recovery: { kind: "shell", sessionID: child.id, shellID: "job_readonly_wait", command: "readonly cmd" },
            run: Effect.succeed("readonly-bg-ok"),
          })
          yield* h.jobs.background(job.id)
          return Stream.fromIterable(TestLLM.toolCall("call-readonly-wait", "wait", {}))
        }).pipe(Effect.orDie),
      )
      const result = yield* h.run('return await agent("Check bg", { agent: "readonly" })', {
        readonly: [startJobAndWait, TestLLM.text("readonly waited", "readonly-done")],
      })
      expect(result).toBe("readonly waited")
      const childRequests = (yield* h.llm.requests()).filter((request) => request.model.id === "readonly")
      expect(childRequests).toHaveLength(2)
      expect(toolNames(childRequests[0]!)).toContain("wait")
      expect(text(childRequests[1]!)).toContain("readonly-bg-ok")
      expect(yield* h.jobs.pendingBackground).toEqual([])
    }),
  )

  e2e.live("releases an orphaned agent() child on restart instead of reviving it", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const childID = Session.ID.create()
      yield* h.sessions.create({
        id: childID,
        parentID: h.parent.id,
        title: "orphan",
        agent: Agent.ID.make("reviewer"),
        metadata: { [CodeModeAgents.METADATA_KEY]: { childID, structured: false } },
      })
      yield* h.store.claim(childID)
      expect(yield* h.store.listSuspended()).toContain(childID)

      yield* h.restart.resumeSuspendedSessions
      expect(yield* h.store.listSuspended()).not.toContain(childID)
      expect(yield* h.llm.requests()).toHaveLength(0)
    }),
  )

  e2e.live("without a schema returns the child's final text; calls started together all finish", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const result = yield* h.run(
        `return await Promise.all([agent("Say hi", { agent: "reviewer" }), agent("Say hi", { agent: "reviewer" })])`,
        {
          reviewer: [TestLLM.text("hi", "a"), TestLLM.text("hi", "b")],
        },
      )
      expect(JSON.parse(result)).toEqual(["hi", "hi"])
      // The script has both answers, so neither child also reports to the parent session.
      expect((yield* h.sessions.context(h.parent.id)).filter((message) => message.type === "synthetic")).toEqual([])
    }),
  )

  e2e.effect("stops a background command its child left running, so nothing wakes the child or the parent later", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const stopped = yield* Deferred.make<void>()
      // The child answers while a command it started is still running in the background.
      const answerWithCommandRunning = Stream.unwrap(
        Effect.gen(function* () {
          const [child] = (yield* h.sessions.list({ parentID: h.parent.id })).data
          if (!child) throw new Error("agent() created no child session")
          const job = yield* h.jobs.start({
            id: "job_left_running",
            type: "shell",
            recovery: { kind: "shell", sessionID: child.id, shellID: "job_left_running", command: "git log" },
            run: Effect.never.pipe(Effect.ensuring(Deferred.succeed(stopped, undefined))),
          })
          yield* h.jobs.background(job.id)
          return Stream.fromIterable(TestLLM.text("hi", "child-1"))
        }).pipe(Effect.orDie),
      )
      const result = yield* h.run(`return await agent("Say hi", { agent: "reviewer" })`, {
        reviewer: [answerWithCommandRunning],
      })
      expect(result).toBe("hi")
      yield* Deferred.await(stopped)
      expect(yield* h.jobs.runningBackground).toEqual([])
      expect((yield* h.sessions.context(h.parent.id)).filter((message) => message.type === "synthetic")).toEqual([])
    }),
  )

  e2e.effect("stops background commands when a worker fails", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const stopped = yield* Deferred.make<void>()
      const startJobThenFail = Stream.unwrap(
        Effect.gen(function* () {
          const [child] = (yield* h.sessions.list({ parentID: h.parent.id })).data
          if (!child) throw new Error("missing worker")
          const job = yield* h.jobs.start({
            id: "job_on_fail",
            type: "shell",
            recovery: { kind: "shell", sessionID: child.id, shellID: "job_on_fail", command: "bun dev" },
            run: Effect.never.pipe(Effect.ensuring(Deferred.succeed(stopped, undefined))),
          })
          yield* h.jobs.background(job.id)
          return TestLLM.failAfter(new AIError({ reason: new InvalidRequestError({ message: "worker boom" }) }))
        }).pipe(Effect.orDie),
      )
      const result = yield* h.run(
        `try { await agent("Fail", { agent: "reviewer" }); return "unexpected" } catch (e) { return e.message }`,
        { reviewer: [startJobThenFail] },
      )
      expect(result).toContain("worker boom")
      yield* Deferred.await(stopped)
      expect(yield* h.jobs.runningBackground).toEqual([])
      expect(yield* h.jobs.pendingBackground).toEqual([])
    }),
  )

  e2e.effect("stop() awaits dying worker teardown on interruption before agent() settles", () =>
    Effect.gen(function* () {
      const scope = yield* Effect.scope
      const workerStreaming = yield* Deferred.make<void>()
      const cleanupEntered = yield* Deferred.make<void>()
      const releaseCleanup = yield* Deferred.make<void>()
      const lateJobStopped = yield* Deferred.make<void>()
      let cleanupFinished = false
      const h = yield* harness()
      const dyingStep = Stream.unwrap(
        Effect.gen(function* () {
          const [child] = (yield* h.sessions.list({ parentID: h.parent.id })).data
          if (!child) throw new Error("missing worker")
          yield* Deferred.succeed(workerStreaming, undefined)
          return Stream.fromEffect(Effect.never).pipe(
            Stream.ensuring(
              Deferred.succeed(cleanupEntered, undefined).pipe(
                Effect.andThen(Deferred.await(releaseCleanup)),
                // Simulate a job started while the dying step unwinds; the post-wait cancelSession must still catch it.
                Effect.andThen(
                  h.jobs
                    .start({
                      id: "job_late_teardown",
                      type: "shell",
                      recovery: {
                        kind: "shell",
                        sessionID: child.id,
                        shellID: "job_late_teardown",
                        command: "late teardown",
                      },
                      background: true,
                      run: Effect.never.pipe(Effect.ensuring(Deferred.succeed(lateJobStopped, undefined))),
                    })
                    .pipe(Effect.asVoid),
                ),
                Effect.andThen(
                  Effect.sync(() => {
                    cleanupFinished = true
                  }),
                ),
              ),
            ),
          )
        }).pipe(Effect.orDie),
      )
      yield* h.llm.serve(
        script({
          build: [
            TestLLM.toolCall("call-execute", "execute", {
              code: 'return await agent("Stream until stopped", { agent: "reviewer" })',
            }),
            TestLLM.text("done", "done"),
          ],
          reviewer: [dyingStep],
        }),
      )
      yield* h.sessions.prompt({ sessionID: h.parent.id, text: "Run the script" })
      yield* Deferred.await(workerStreaming)
      const [child] = (yield* h.sessions.list({ parentID: h.parent.id })).data
      if (!child) throw new Error("missing worker")

      // Interrupt the parent while the worker is mid-step with an async finalizer.
      yield* h.sessions.interrupt(h.parent.id)
      const parentSettled = yield* h.sessions.wait(h.parent.id).pipe(Effect.forkIn(scope, { startImmediately: true }))
      yield* Deferred.await(cleanupEntered)
      // Give the parent fiber turns to settle prematurely if stop() did not await the worker going idle.
      yield* Effect.yieldNow
      yield* Effect.yieldNow
      expect(cleanupFinished).toBe(false)
      expect(parentSettled.pollUnsafe()).toBeUndefined()

      yield* Deferred.succeed(releaseCleanup, undefined)
      yield* Fiber.join(parentSettled)
      expect(cleanupFinished).toBe(true)
      expect(yield* Deferred.isDone(lateJobStopped)).toBe(true)
      expect((yield* h.sessions.active).has(child.id)).toBe(false)
      expect(yield* h.jobs.runningBackground).toEqual([])
      expect(yield* h.jobs.pendingBackground).toEqual([])
    }),
  )

  e2e.effect("stopping a worker with a subagent descendant stops it without waking the finished worker", () =>
    Effect.gen(function* () {
      const h = yield* harness({ subagentDepth: 2 })
      const helperStarted = yield* Deferred.make<void>()
      const helperShellStopped = yield* Deferred.make<void>()
      const helperStream = Stream.unwrap(
        Effect.gen(function* () {
          const [worker] = (yield* h.sessions.list({ parentID: h.parent.id })).data
          if (!worker) throw new Error("missing worker")
          const [helper] = (yield* h.sessions.list({ parentID: worker.id })).data
          if (!helper) throw new Error("missing helper descendant")
          const job = yield* h.jobs.start({
            id: "job_helper_bg",
            type: "shell",
            recovery: { kind: "shell", sessionID: helper.id, shellID: "job_helper_bg", command: "helper watch" },
            run: Effect.never.pipe(Effect.ensuring(Deferred.succeed(helperShellStopped, undefined))),
          })
          yield* h.jobs.background(job.id)
          yield* Deferred.succeed(helperStarted, undefined)
          return Stream.fromEffect(Effect.never)
        }).pipe(Effect.orDie),
      )
      const workerFinish = Stream.unwrap(
        Deferred.await(helperStarted).pipe(Effect.as(Stream.fromIterable(TestLLM.text("worker done", "worker-final")))),
      )

      const result = yield* h.run('return await agent("Delegate work", { agent: "reviewer" })', {
        reviewer: [
          TestLLM.toolCall("call-subagent", "subagent", {
            agent: "helper",
            description: "background helper",
            prompt: "Do long work",
          }),
          workerFinish,
          TestLLM.text("unexpected second turn", "worker-woken"),
        ],
        helper: [helperStream],
      })
      expect(result).toBe("worker done")

      const [worker] = (yield* h.sessions.list({ parentID: h.parent.id })).data
      if (!worker) throw new Error("missing worker")
      const [helper] = (yield* h.sessions.list({ parentID: worker.id })).data
      if (!helper) throw new Error("missing helper")

      // Both descendant session and its background job are stopped and idle before agent() returns.
      yield* Deferred.await(helperShellStopped)
      const active = yield* h.sessions.active
      expect(active.has(worker.id)).toBe(false)
      expect(active.has(helper.id)).toBe(false)
      // Give any stray wake a chance to run before asserting the worker never woke back up.
      yield* Effect.yieldNow
      yield* h.sessions.wait(worker.id)

      const workerRequests = (yield* h.llm.requests()).filter((request) => request.model.id === "reviewer")
      expect(workerRequests).toHaveLength(2)
      expect((yield* h.sessions.context(worker.id)).filter((message) => message.type === "synthetic")).toEqual([])
      expect((yield* h.sessions.context(h.parent.id)).filter((message) => message.type === "synthetic")).toEqual([])
      expect(yield* h.jobs.runningBackground).toEqual([])
      expect(yield* h.jobs.pendingBackground).toEqual([])
    }),
  )

  e2e.effect("stopping a worker does not wake an idle descendant whose shell-tool command it cancels", () =>
    Effect.gen(function* () {
      const h = yield* harness({ subagentDepth: 2 })
      const helperAnswering = yield* Deferred.make<void>()
      // The helper starts a background command with the real shell tool, then ends its turn and sits idle.
      const helperEndsTurn = Stream.unwrap(
        Deferred.succeed(helperAnswering, undefined).pipe(
          Effect.as(Stream.fromIterable(TestLLM.text("watching", "helper-idle"))),
        ),
      )
      // The worker answers only once the helper is idle, so the helper's command is cancelled by teardown alone.
      const workerFinish = Stream.unwrap(
        Effect.gen(function* () {
          yield* Deferred.await(helperAnswering)
          const [worker] = (yield* h.sessions.list({ parentID: h.parent.id })).data
          if (!worker) throw new Error("missing worker")
          const [helper] = (yield* h.sessions.list({ parentID: worker.id })).data
          if (!helper) throw new Error("missing helper")
          yield* h.sessions.wait(helper.id)
          return Stream.fromIterable(TestLLM.text("worker done", "worker-final"))
        }).pipe(Effect.orDie),
      )
      const result = yield* h.run('return await agent("Delegate work", { agent: "reviewer" })', {
        reviewer: [
          TestLLM.toolCall("call-subagent", "subagent", {
            agent: "helper",
            description: "background helper",
            prompt: "Watch the build",
          }),
          workerFinish,
          // The helper's own idle report may reach the worker before it finishes; that turn says the same thing.
          TestLLM.text("worker done", "worker-final-2"),
        ],
        helper: [
          TestLLM.toolCall("call-helper-bg", "shell", { command: "helper watch", background: true }),
          helperEndsTurn,
          TestLLM.text("unexpected turn after cancel", "helper-woken"),
        ],
      })
      expect(result).toBe("worker done")

      const [worker] = (yield* h.sessions.list({ parentID: h.parent.id })).data
      if (!worker) throw new Error("missing worker")
      const [helper] = (yield* h.sessions.list({ parentID: worker.id })).data
      if (!helper) throw new Error("missing helper")
      yield* h.sessions.wait(helper.id)
      yield* h.sessions.wait(worker.id)

      // The cancelled command told nobody: the helper got no notice, nothing is queued for it, and it ran no turn.
      expect((yield* h.llm.requests()).filter((request) => request.model.id === "helper")).toHaveLength(2)
      expect((yield* h.sessions.context(helper.id)).filter((message) => message.type === "synthetic")).toEqual([])
      expect(yield* h.sessions.inbox(helper.id)).toEqual([])
      expect(yield* h.sessions.inbox(worker.id)).toEqual([])
      expect((yield* h.sessions.context(h.parent.id)).filter((message) => message.type === "synthetic")).toEqual([])
      expect(yield* h.jobs.runningBackground).toEqual([])
      expect(yield* h.jobs.pendingBackground).toEqual([])
    }),
  )

  e2e.effect("gives workers a wait tool (hidden from non-workers) that holds the turn until background commands finish", () =>
    Effect.gen(function* () {
      const release = yield* Deferred.make<void>()
      const waitEntered = yield* Deferred.make<void>()
      let activeDuringWait = false
      const h = yield* harness({
        onJobWait: (input) =>
          input.id === "job_worker_wait" ? Deferred.succeed(waitEntered, undefined).pipe(Effect.asVoid) : Effect.void,
      })
      const scope = yield* Effect.scope
      const startCommandAndWait = Stream.unwrap(
        Effect.gen(function* () {
          const [child] = (yield* h.sessions.list({ parentID: h.parent.id })).data
          if (!child) throw new Error("agent() created no child session")
          const job = yield* h.jobs.start({
            id: "job_worker_wait",
            type: "shell",
            title: "run suite",
            recovery: { kind: "shell", sessionID: child.id, shellID: "job_worker_wait", command: "run suite" },
            run: Deferred.await(release).pipe(Effect.as("42 passed")),
          })
          yield* h.jobs.background(job.id)
          // Release the job only once waitForOwnedJob actually enters jobs.wait, proving the worker stays active.
          yield* Deferred.await(waitEntered).pipe(
            Effect.andThen(
              Effect.gen(function* () {
                activeDuringWait = (yield* h.sessions.active).has(child.id)
                yield* Deferred.succeed(release, undefined)
              }),
            ),
            Effect.forkIn(scope, { startImmediately: true }),
          )
          return Stream.fromIterable(TestLLM.toolCall("call-wait", "wait", {}))
        }).pipe(Effect.orDie),
      )
      const result = yield* h.run('return await agent("Run tests", { agent: "reviewer" })', {
        reviewer: [startCommandAndWait, TestLLM.text("suite ok", "child-after-wait")],
      })
      expect(result).toBe("suite ok")
      expect(activeDuringWait).toBe(true)

      const requests = yield* h.llm.requests()
      const parentRequests = requests.filter((request) => request.model.id === "build")
      const childRequests = requests.filter((request) => request.model.id === "reviewer")
      // Non-workers never see wait; workers do, and their framing prompt tells them to collect or stop commands.
      expect(parentRequests.flatMap(toolNames)).not.toContain("wait")
      expect(toolNames(childRequests[0]!)).toContain("wait")
      expect(text(childRequests[0]!)).toContain("Collect or stop every command you started before you finish")
      // The second child request carries the result returned by wait.
      expect(childRequests).toHaveLength(2)
      expect(text(childRequests[1]!)).toContain("job_worker_wait")
      expect(text(childRequests[1]!)).toContain("42 passed")
      expect(yield* h.jobs.runningBackground).toEqual([])
    }),
  )

  e2e.effect("wait({ ids }) waits only for the requested IDs and rejects IDs owned by another session", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const secondStopped = yield* Deferred.make<void>()
      const releaseFirst = yield* Deferred.make<void>()
      const parentJob = yield* h.jobs.start({
        id: "job_parent_owned",
        type: "shell",
        title: "parent cmd",
        recovery: { kind: "shell", sessionID: h.parent.id, shellID: "job_parent_owned", command: "parent cmd" },
        run: Effect.never,
      })
      yield* h.jobs.background(parentJob.id)

      const startTwoAndWaitForParentJob = Stream.unwrap(
        Effect.gen(function* () {
          const [child] = (yield* h.sessions.list({ parentID: h.parent.id })).data
          if (!child) throw new Error("agent() created no child session")
          const first = yield* h.jobs.start({
            id: "job_first",
            type: "shell",
            title: "first cmd",
            recovery: { kind: "shell", sessionID: child.id, shellID: "job_first", command: "first cmd" },
            run: Deferred.await(releaseFirst).pipe(Effect.as("first done")),
          })
          const second = yield* h.jobs.start({
            id: "job_second",
            type: "shell",
            title: "second cmd",
            recovery: { kind: "shell", sessionID: child.id, shellID: "job_second", command: "second cmd" },
            run: Effect.never.pipe(Effect.ensuring(Deferred.succeed(secondStopped, undefined))),
          })
          yield* h.jobs.background(first.id)
          yield* h.jobs.background(second.id)
          yield* Deferred.succeed(releaseFirst, undefined)
          return Stream.fromIterable(TestLLM.toolCall("call-bad-wait", "wait", { ids: ["job_parent_owned"] }))
        }).pipe(Effect.orDie),
      )

      const result = yield* h.run('return await agent("Check jobs", { agent: "reviewer" })', {
        reviewer: [
          startTwoAndWaitForParentJob,
          TestLLM.toolCall("call-good-wait", "wait", { ids: ["job_first"] }),
          TestLLM.text("got first", "child-done"),
        ],
      })
      expect(result).toBe("got first")
      const childRequests = (yield* h.llm.requests()).filter((request) => request.model.id === "reviewer")
      expect(childRequests).toHaveLength(3)
      expect(text(childRequests[1]!)).toContain("Unknown background command ID: job_parent_owned")
      expect(text(childRequests[2]!)).toContain("first done")
      expect(text(childRequests[2]!)).not.toContain("job_second")
      yield* Deferred.await(secondStopped)
      yield* h.jobs.cancel(parentJob.id)
    }),
  )

  e2e.effect(
    "shell background instruction in workers points to wait instead of going idle, and wait collects shell output",
    () =>
      Effect.gen(function* () {
        const waitEntered = yield* Deferred.make<void>()
        const h = yield* harness({
          onJobWait: () => Deferred.succeed(waitEntered, undefined).pipe(Effect.asVoid),
        })
        const scope = yield* Effect.scope
        // Complete the fake background shell only once the worker enters wait().
        yield* h.fakeShell.nextCreated.pipe(
          Effect.flatMap((info) =>
            Deferred.await(waitEntered).pipe(Effect.andThen(h.fakeShell.finish(info.id, "worker-bg-output\n"))),
          ),
          Effect.forkIn(scope, { startImmediately: true }),
        )

        const result = yield* h.run('return await agent("Run background echo", { agent: "reviewer" })', {
          reviewer: [
            TestLLM.toolCall("call-bg-shell", "shell", { command: "echo worker-bg-output", background: true }),
            TestLLM.toolCall("call-wait-all", "wait", {}),
            TestLLM.text("collected", "child-done"),
          ],
        })
        expect(result).toBe("collected")
        const childRequests = (yield* h.llm.requests()).filter((request) => request.model.id === "reviewer")
        expect(childRequests).toHaveLength(3)
        const workerShellTool = childRequests[0]?.tools.find((tool) => tool.name === "shell")
        expect(workerShellTool?.description).toContain("wait")
        expect(workerShellTool?.description).not.toContain("you will be notified when they complete")
        const workerShellSchema =
          workerShellTool !== undefined && "inputSchema" in workerShellTool ? workerShellTool.inputSchema : undefined
        expect(JSON.stringify(workerShellSchema)).toContain("wait")
        expect(JSON.stringify(workerShellSchema)).not.toContain("You will be notified when it completes")
        const afterShell = text(childRequests[1]!)
        expect(afterShell).toContain("wait")
        expect(afterShell).toContain("Stop any background command that no longer matters")
        expect(afterShell).not.toContain("end your response; you will be resumed automatically")
        expect(text(childRequests[2]!)).toContain("worker-bg-output")
        const [child] = (yield* h.sessions.list({ parentID: h.parent.id })).data
        expect((yield* h.sessions.context(child!.id)).filter((message) => message.type === "synthetic")).toEqual([])
        expect((yield* h.sessions.context(h.parent.id)).filter((message) => message.type === "synthetic")).toEqual([])
      }),
  )

  e2e.effect("foreground shell timeout in a worker moves to background with wait instruction and no auto-notify", () =>
    Effect.gen(function* () {
      const blockEntered = yield* Deferred.make<void>()
      const waitEntered = yield* Deferred.make<void>()
      const h = yield* harness({
        onJobBlock: () => Deferred.succeed(blockEntered, undefined).pipe(Effect.asVoid),
        onJobWait: () => Deferred.succeed(waitEntered, undefined).pipe(Effect.asVoid),
      })
      const scope = yield* Effect.scope
      yield* h.fakeShell.nextCreated.pipe(
        Effect.flatMap((info) =>
          Deferred.await(blockEntered).pipe(
            Effect.andThen(TestClock.adjust("5 seconds")),
            Effect.andThen(Deferred.await(waitEntered)),
            Effect.andThen(h.fakeShell.finish(info.id, "fg-timed-out-output\n")),
          ),
        ),
        Effect.forkIn(scope, { startImmediately: true }),
      )

      const result = yield* h.run('return await agent("Run slow foreground command", { agent: "reviewer" })', {
        reviewer: [
          TestLLM.toolCall("call-fg-timeout", "shell", { command: "slow build", timeout: 5_000 }),
          TestLLM.toolCall("call-wait-fg", "wait", {}),
          TestLLM.text("collected after fg timeout", "child-done"),
        ],
      })
      expect(result).toBe("collected after fg timeout")
      const childRequests = (yield* h.llm.requests()).filter((request) => request.model.id === "reviewer")
      expect(childRequests).toHaveLength(3)
      const afterTimeout = text(childRequests[1]!)
      expect(afterTimeout).toContain("wait")
      expect(afterTimeout).toContain("Stop any background command that no longer matters")
      expect(afterTimeout).not.toContain("end your response; you will be resumed automatically")
      expect(text(childRequests[2]!)).toContain("fg-timed-out-output")
      const [child] = (yield* h.sessions.list({ parentID: h.parent.id })).data
      expect((yield* h.sessions.context(child!.id)).filter((message) => message.type === "synthetic")).toEqual([])
      expect(yield* h.jobs.pendingBackground).toEqual([])
      expect(yield* h.jobs.runningBackground).toEqual([])
    }),
  )

  e2e.effect("non-worker sessions still get the standard shell tool text, background instruction, and notification", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      yield* h.llm.serve(
        script({
          build: [
            TestLLM.toolCall("call-parent-bg", "shell", { command: "echo parent-bg-output", background: true }),
            TestLLM.text("waiting on parent", "parent-1"),
            TestLLM.text("saw parent bg", "parent-2"),
          ],
        }),
      )
      yield* h.sessions.prompt({ sessionID: h.parent.id, text: "Run a background command" })
      const shellInfo = yield* h.fakeShell.nextCreated
      // The fake shell stays running until we finish it, so sessions.wait settles cleanly after step 2.
      yield* h.sessions.wait(h.parent.id)

      const beforeNotify = (yield* h.llm.requests()).filter((request) => request.model.id === "build")
      expect(beforeNotify).toHaveLength(2)
      const parentShellTool = beforeNotify[0]?.tools.find((tool) => tool.name === "shell")
      expect(parentShellTool?.description).toContain(
        "Background commands return immediately, and you will be notified when they complete.",
      )
      const parentShellSchema =
        parentShellTool !== undefined && "inputSchema" in parentShellTool
          ? (parentShellTool.inputSchema as { properties?: { background?: { description?: string } } })
          : undefined
      expect(parentShellSchema?.properties?.background?.description).toBe(
        "Run the command in the background and return immediately (useful for dev servers and long-running builds). You do not need to use '&' at the end of the command when using this parameter. You will be notified when it completes. DO NOT poll for completion.",
      )
      expect(text(beforeNotify[1]!)).toContain("end your response; you will be resumed automatically")

      const [pending] = yield* h.jobs.pendingBackground
      if (!pending) throw new Error("expected pending parent shell job")
      const delivered = yield* h.bus
        .subscribe(SessionEvent.InboxDelivered)
        .pipe(
          Stream.filter((event) => event.data.sessionID === h.parent.id && event.data.inboxID === pending.notificationID),
          Stream.runHead,
          Effect.forkScoped({ startImmediately: true }),
        )
      yield* h.fakeShell.finish(shellInfo.id, "parent-bg-output\n")
      yield* Fiber.join(delivered)
      yield* h.sessions.wait(h.parent.id)

      const afterNotify = (yield* h.llm.requests()).filter((request) => request.model.id === "build")
      expect(afterNotify).toHaveLength(3)
      expect(text(afterNotify[2]!)).toContain("parent-bg-output")
      expect(yield* h.jobs.pendingBackground).toEqual([])
    }),
  )

  e2e.effect("with codemode_agents disabled, a marked session gets standard shell notifications and no wait tool", () =>
    Effect.gen(function* () {
      const h = yield* harness({ codemodeAgents: false })
      const markedID = Session.ID.create()
      const marked = yield* h.sessions.create({
        id: markedID,
        location: h.location,
        agent: Agent.ID.make("build"),
        model: Model.Ref.make({ id: Model.ID.make("build"), providerID: Provider.ID.make("test") }),
        metadata: { [CodeModeAgents.METADATA_KEY]: { childID: markedID, structured: false } },
      })
      yield* h.llm.serve(
        script({
          build: [
            TestLLM.toolCall("call-marked-bg", "shell", { command: "echo flagged-off", background: true }),
            TestLLM.text("waiting flagged off", "marked-1"),
            TestLLM.text("got flagged off notify", "marked-2"),
          ],
        }),
      )
      yield* h.sessions.prompt({ sessionID: marked.id, text: "Run bg with flag off" })
      const shellInfo = yield* h.fakeShell.nextCreated
      yield* h.sessions.wait(marked.id)

      const beforeNotify = (yield* h.llm.requests()).filter((request) => request.model.id === "build")
      expect(beforeNotify).toHaveLength(2)
      expect(toolNames(beforeNotify[0]!)).not.toContain("wait")
      expect(text(beforeNotify[1]!)).toContain("end your response; you will be resumed automatically")
      expect(text(beforeNotify[1]!)).not.toContain("Stop any background command that no longer matters")

      const [pending] = yield* h.jobs.pendingBackground
      if (!pending) throw new Error("expected pending shell job")
      const delivered = yield* h.bus
        .subscribe(SessionEvent.InboxDelivered)
        .pipe(
          Stream.filter((event) => event.data.sessionID === marked.id && event.data.inboxID === pending.notificationID),
          Stream.runHead,
          Effect.forkScoped({ startImmediately: true }),
        )
      yield* h.fakeShell.finish(shellInfo.id, "flagged-off-output\n")
      yield* Fiber.join(delivered)
      yield* h.sessions.wait(marked.id)

      const afterNotify = (yield* h.llm.requests()).filter((request) => request.model.id === "build")
      expect(afterNotify).toHaveLength(3)
      expect(text(afterNotify[2]!)).toContain("flagged-off-output")
      expect(yield* h.jobs.pendingBackground).toEqual([])
    }),
  )

  e2e.effect(
    "shellID output description in Code Mode catalog points to wait for workers and matches origin/dev for non-workers",
    () =>
      Effect.gen(function* () {
        const h = yield* harness({ fullCodeMode: true })
        const result = yield* h.run('return await agent("Say hi", { agent: "reviewer" })', {
          reviewer: [TestLLM.text("hi", "child-hi")],
        })
        expect(result).toBe("hi")
        const requests = yield* h.llm.requests()
        const parentRequest = requests.find((request) => request.model.id === "build")
        const childRequest = requests.find((request) => request.model.id === "reviewer")
        expect(systemText(parentRequest!)).toContain(
          "Present only while the command is still running in the background. You will be notified when it exits. A result without shellID is final.",
        )
        expect(systemText(childRequest!)).toContain(
          "Present only while the command is still running in the background. Call the `wait` tool when your answer depends on its result. A result without shellID is final.",
        )
        expect(systemText(childRequest!)).not.toContain("You will be notified when it exits.")
      }),
  )

  e2e.effect("wait({ timeout }) returns running commands on timeout without acknowledging them and enforces bounds", () =>
    Effect.gen(function* () {
      const waitEntered = yield* Deferred.make<void>()
      const release = yield* Deferred.make<void>()
      const h = yield* harness({
        onJobWait: (input) =>
          input.id === "job_timeout_dev" && input.timeout === 5_000
            ? Deferred.succeed(waitEntered, undefined).pipe(Effect.asVoid)
            : Effect.void,
      })
      const scope = yield* Effect.scope
      yield* Deferred.await(waitEntered).pipe(
        Effect.andThen(TestClock.adjust("5 seconds")),
        Effect.forkIn(scope, { startImmediately: true }),
      )

      let stillRunningAfterTimeout = false
      const startLongAndWaitShort = Stream.unwrap(
        Effect.gen(function* () {
          const [child] = (yield* h.sessions.list({ parentID: h.parent.id })).data
          if (!child) throw new Error("missing worker")
          const job = yield* h.jobs.start({
            id: "job_timeout_dev",
            type: "shell",
            title: "dev server",
            recovery: { kind: "shell", sessionID: child.id, shellID: "job_timeout_dev", command: "bun dev" },
            run: Deferred.await(release).pipe(Effect.as("timeout-then-done")),
          })
          yield* h.jobs.background(job.id)
          return Stream.fromIterable(TestLLM.toolCall("call-wait-timeout", "wait", { timeout: 5_000 }))
        }).pipe(Effect.orDie),
      )
      const inspectAndWaitAgain = Stream.unwrap(
        Effect.gen(function* () {
          const running = yield* h.jobs.runningBackground
          stillRunningAfterTimeout = running.some((item) => item.kind === "shell" && item.shellID === "job_timeout_dev")
          yield* Deferred.succeed(release, undefined)
          return Stream.fromIterable(
            TestLLM.toolCalls(
              LLMEvent.toolCall({ id: "call-wait-too-large", name: "wait", input: { timeout: 600_001 } }),
              LLMEvent.toolCall({ id: "call-wait-collect", name: "wait", input: { ids: ["job_timeout_dev"] } }),
            ),
          )
        }).pipe(Effect.orDie),
      )
      const result = yield* h.run('return await agent("Start dev server", { agent: "reviewer" })', {
        reviewer: [startLongAndWaitShort, inspectAndWaitAgain, TestLLM.text("saw timeout and collected", "done")],
      })
      expect(result).toBe("saw timeout and collected")
      expect(stillRunningAfterTimeout).toBe(true)
      const requests = (yield* h.llm.requests()).filter((request) => request.model.id === "reviewer")
      expect(requests).toHaveLength(3)
      expect(text(requests[1]!)).toContain("Command job_timeout_dev (bun dev): running")
      expect(text(requests[2]!)).toContain("Command job_timeout_dev (bun dev): completed")
      expect(text(requests[2]!)).toContain("timeout-then-done")
      const [child] = (yield* h.sessions.list({ parentID: h.parent.id })).data
      const toolParts = (yield* h.sessions.context(child!.id)).flatMap((message) =>
        message.type === "assistant" ? message.content.filter((part) => part.type === "tool") : [],
      )
      const invalidCall = toolParts.find((part) => part.id === "call-wait-too-large")
      expect(invalidCall?.state.status).toBe("error")
      expect(yield* h.jobs.pendingBackground).toEqual([])
      expect(yield* h.jobs.runningBackground).toEqual([])
    }),
  )

  e2e.effect("interrupted multi-target wait() does not acknowledge an already-finished fast command", () =>
    Effect.gen(function* () {
      const releaseFast = yield* Deferred.make<void>()
      const releaseSlow = yield* Deferred.make<void>()
      const multiFastEntered = yield* Deferred.make<void>()
      const shortFastEntered = yield* Deferred.make<void>()
      const slowEntered = yield* Deferred.make<void>()
      const multiFastSettled = yield* Deferred.make<void>()
      const h = yield* harness({
        onJobWait: (input) => {
          if (input.id === "job_multi_fast" && input.timeout === 5_000)
            return Deferred.succeed(shortFastEntered, undefined).pipe(Effect.asVoid)
          if (input.id === "job_multi_fast") return Deferred.succeed(multiFastEntered, undefined).pipe(Effect.asVoid)
          if (input.id === "job_multi_slow") return Deferred.succeed(slowEntered, undefined).pipe(Effect.asVoid)
          return Effect.void
        },
        onJobWaitSettled: (input) =>
          input.id === "job_multi_fast" && input.timeout !== 5_000
            ? Deferred.succeed(multiFastSettled, undefined).pipe(Effect.asVoid)
            : Effect.void,
      })

      const workerID = Session.ID.create()
      const worker = yield* h.sessions.create({
        id: workerID,
        location: h.location,
        agent: Agent.ID.make("reviewer"),
        model: Model.Ref.make({ id: Model.ID.make("reviewer"), providerID: Provider.ID.make("test") }),
        metadata: { [CodeModeAgents.METADATA_KEY]: { childID: workerID, structured: false } },
      })

      const fastJob = yield* h.jobs.start({
        id: "job_multi_fast",
        type: "shell",
        title: "fast cmd",
        metadata: { sessionID: worker.id },
        recovery: { kind: "shell", sessionID: worker.id, shellID: "job_multi_fast", command: "fast cmd" },
        run: Deferred.await(releaseFast).pipe(Effect.as("fast-real-output")),
      })
      const slowJob = yield* h.jobs.start({
        id: "job_multi_slow",
        type: "shell",
        title: "slow cmd",
        metadata: { sessionID: worker.id },
        recovery: { kind: "shell", sessionID: worker.id, shellID: "job_multi_slow", command: "slow cmd" },
        run: Deferred.await(releaseSlow).pipe(Effect.as("slow-real-output")),
      })
      yield* h.jobs.background(fastJob.id)
      yield* h.jobs.background(slowJob.id)

      yield* h.llm.serve(
        script({
          reviewer: [
            TestLLM.toolCalls(
              LLMEvent.toolCall({ id: "call-short-fast", name: "wait", input: { ids: ["job_multi_fast"], timeout: 5_000 } }),
              LLMEvent.toolCall({ id: "call-multi-wait", name: "wait", input: { ids: ["job_multi_fast", "job_multi_slow"] } }),
            ),
            TestLLM.toolCall("call-retry-wait", "wait", { ids: ["job_multi_fast"] }),
            TestLLM.text("collected fast after interrupt", "done"),
          ],
        }),
      )

      const shortTimedOut = yield* h.bus
        .subscribe(SessionEvent.Tool.Success)
        .pipe(
          Stream.filter((event) => event.data.sessionID === worker.id && event.data.id === "call-short-fast"),
          Stream.runHead,
          Effect.forkScoped({ startImmediately: true }),
        )

      yield* h.sessions.prompt({ sessionID: worker.id, text: "Wait for both" })
      yield* Deferred.await(shortFastEntered)
      yield* Deferred.await(multiFastEntered)
      yield* Deferred.await(slowEntered)

      // Let the concurrent short-timeout wait time out with "running" while the multi-target wait keeps waiting.
      yield* TestClock.adjust("5 seconds")
      yield* Fiber.join(shortTimedOut)

      // Finish the fast job and wait for its jobs.wait() call to settle while the slow job still blocks wait().
      yield* Deferred.succeed(releaseFast, undefined)
      yield* Deferred.await(multiFastSettled)
      yield* Effect.yieldNow

      // Interrupt the worker before wait() returns: fast job must remain unacknowledged!
      yield* h.sessions.interrupt(worker.id)
      yield* h.sessions.wait(worker.id)

      const pendingAfterInterrupt = yield* h.jobs.pendingBackground
      expect(pendingAfterInterrupt.some((row) => row.id === "job_multi_fast")).toBe(true)
      expect((yield* h.jobs.get("job_multi_fast"))?.output).toBe("fast-real-output")

      // A follow-up wait() in the next turn still collects and acknowledges the fast job.
      yield* h.sessions.prompt({ sessionID: worker.id, text: "Collect fast" })
      yield* h.sessions.wait(worker.id)

      const requests = (yield* h.llm.requests()).filter((request) => request.model.id === "reviewer")
      expect(requests).toHaveLength(3)
      expect(text(requests[2]!)).toContain("fast-real-output")
      expect((yield* h.jobs.pendingBackground).some((row) => row.id === "job_multi_fast")).toBe(false)

      yield* h.jobs.cancel(slowJob.id)
      if (slowJob.notificationID) yield* h.jobs.completeBackground(slowJob.notificationID)
    }),
  )

  e2e.effect("wait() acknowledges and returns a stale DB-only shell job row with no live in-memory job", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const seedDbOnlyAndWait = Stream.unwrap(
        Effect.gen(function* () {
          const [child] = (yield* h.sessions.list({ parentID: h.parent.id })).data
          if (!child) throw new Error("missing worker")
          yield* h.db
            .insert(JobTable)
            .values({
              notification_id: SessionMessage.ID.create(),
              id: "job_db_only",
              session_id: child.id,
              child_session_id: null,
              kind: "shell",
              title: "stale shell",
              status: "completed",
              output: "persisted-db-output",
              error: null,
              recovery: { kind: "shell", sessionID: child.id, shellID: "job_db_only", command: "echo persisted" },
              time_created: Date.now(),
              time_updated: Date.now(),
            })
            .run()
            .pipe(Effect.orDie)
          return Stream.fromIterable(TestLLM.toolCall("call-wait-db-only", "wait", {}))
        }).pipe(Effect.orDie),
      )
      const result = yield* h.run('return await agent("Collect db job", { agent: "reviewer" })', {
        reviewer: [seedDbOnlyAndWait, TestLLM.text("collected db row", "db-done")],
      })
      expect(result).toBe("collected db row")
      const requests = (yield* h.llm.requests()).filter((request) => request.model.id === "reviewer")
      expect(requests).toHaveLength(2)
      expect(text(requests[1]!)).toContain("persisted-db-output")
      expect(text(requests[1]!)).toContain("Command job_db_only (echo persisted): completed")
      expect(yield* h.jobs.pendingBackground).toEqual([])
    }),
  )

  e2e.effect("concurrent wait() calls in one step covering the same command both return its real result", () =>
    Effect.gen(function* () {
      const releaseOverlapping = yield* Deferred.make<void>()
      const releaseSequential = yield* Deferred.make<void>()
      const firstSequentialDone = yield* Deferred.make<void>()
      const bothWaiting = yield* Deferred.make<void>()
      let overlapWaiters = 0
      const h = yield* harness({
        onJobWait: (input) =>
          Effect.gen(function* () {
            if (input.id !== "job_shared_overlap") return
            overlapWaiters += 1
            if (overlapWaiters === 2) yield* Deferred.succeed(bothWaiting, undefined)
          }),
      })
      const scope = yield* Effect.scope

      const overlappingCalls = Stream.unwrap(
        Effect.gen(function* () {
          const [child] = (yield* h.sessions.list({ parentID: h.parent.id })).data
          if (!child) throw new Error("missing worker")
          const job = yield* h.jobs.start({
            id: "job_shared_overlap",
            type: "shell",
            title: "shared overlap",
            metadata: { sessionID: child.id },
            recovery: { kind: "shell", sessionID: child.id, shellID: "job_shared_overlap", command: "run overlap" },
            run: Deferred.await(releaseOverlapping).pipe(Effect.as("overlap-real-output")),
          })
          yield* h.jobs.background(job.id)
          // Release only once BOTH concurrent wait calls have actually entered jobs.wait (so both hold the wait slot).
          yield* Deferred.await(bothWaiting).pipe(
            Effect.andThen(Deferred.succeed(releaseOverlapping, undefined)),
            Effect.forkIn(scope, { startImmediately: true }),
          )
          return Stream.fromIterable(
            TestLLM.toolCalls(
              LLMEvent.toolCall({ id: "call-overlap-id", name: "wait", input: { ids: ["job_shared_overlap"] } }),
              LLMEvent.toolCall({ id: "call-overlap-all", name: "wait", input: {} }),
            ),
          )
        }).pipe(Effect.orDie),
      )

      // Also prove a second wait() emitted later in the same step (after the first already completed and
      // acknowledged the job) still returns the real result instead of failing or fabricating "cancelled".
      const sequentialCallsInOneStep = Stream.unwrap(
        Effect.gen(function* () {
          const [child] = (yield* h.sessions.list({ parentID: h.parent.id })).data
          if (!child) throw new Error("missing worker")
          const job = yield* h.jobs.start({
            id: "job_shared_seq",
            type: "shell",
            title: "shared seq",
            metadata: { sessionID: child.id },
            recovery: { kind: "shell", sessionID: child.id, shellID: "job_shared_seq", command: "run seq" },
            run: Deferred.await(releaseSequential).pipe(Effect.as("seq-real-output")),
          })
          yield* h.jobs.background(job.id)
          yield* Deferred.succeed(releaseSequential, undefined)
          yield* h.bus
            .subscribe(SessionEvent.Tool.Success)
            .pipe(
              Stream.filter((event) => event.data.sessionID === child.id && event.data.id === "call-seq-first"),
              Stream.take(1),
              Stream.runDrain,
              Effect.andThen(Deferred.succeed(firstSequentialDone, undefined)),
              Effect.forkIn(scope, { startImmediately: true }),
            )
          return Stream.concat(
            Stream.fromIterable([
              LLMEvent.stepStart({ index: 0 }),
              LLMEvent.toolCall({ id: "call-seq-first", name: "wait", input: { ids: ["job_shared_seq"] } }),
            ]),
            Stream.unwrap(
              Deferred.await(firstSequentialDone).pipe(
                Effect.as(
                  Stream.fromIterable([
                    LLMEvent.toolCall({ id: "call-seq-second", name: "wait", input: {} }),
                    LLMEvent.stepFinish({ index: 0, reason: { normalized: "tool-calls" } }),
                    LLMEvent.finish({ reason: { normalized: "tool-calls" } }),
                  ]),
                ),
              ),
            ),
          )
        }).pipe(Effect.orDie),
      )

      const result = yield* h.run('return await agent("Wait twice in one step", { agent: "reviewer" })', {
        reviewer: [
          overlappingCalls,
          sequentialCallsInOneStep,
          // A subsequent step must see no leftover cached commands.
          TestLLM.toolCall("call-next-step", "wait", {}),
          TestLLM.text("all waits ok", "done"),
        ],
      })
      expect(result).toBe("all waits ok")
      expect(overlapWaiters).toBe(2)
      const [child] = (yield* h.sessions.list({ parentID: h.parent.id })).data
      const toolParts = (yield* h.sessions.context(child!.id)).flatMap((message) =>
        message.type === "assistant" ? message.content.filter((part) => part.type === "tool") : [],
      )
      const partText = (id: string) => {
        const part = toolParts.find((item) => item.id === id)
        if (part?.state.status !== "completed") throw new Error(`Tool ${id} did not complete: ${JSON.stringify(part)}`)
        return part.state.content.flatMap((item) => (item.type === "text" ? [item.text] : [])).join("\n")
      }
      for (const id of ["call-overlap-id", "call-overlap-all"]) {
        const out = partText(id)
        expect(out).toContain("Command job_shared_overlap (run overlap): completed")
        expect(out).toContain("overlap-real-output")
        expect(out).not.toContain("cancelled")
      }
      for (const id of ["call-seq-first", "call-seq-second"]) {
        const out = partText(id)
        expect(out).toContain("Command job_shared_seq (run seq): completed")
        expect(out).toContain("seq-real-output")
        expect(out).not.toContain("cancelled")
      }
      expect(partText("call-next-step")).toContain("No background commands are running or pending.")
      expect(yield* h.jobs.pendingBackground).toEqual([])
    }),
  )

  e2e.effect("concurrent wait() calls with different timeouts let the short one time out while the longer one collects", () =>
    Effect.gen(function* () {
      const release = yield* Deferred.make<void>()
      const shortEntered = yield* Deferred.make<void>()
      const longEntered = yield* Deferred.make<void>()
      const h = yield* harness({
        onJobWait: (input) => {
          if (input.id !== "job_mixed_timeout") return Effect.void
          if (input.timeout === 5_000) return Deferred.succeed(shortEntered, undefined).pipe(Effect.asVoid)
          if (input.timeout === 60_000) return Deferred.succeed(longEntered, undefined).pipe(Effect.asVoid)
          return Effect.void
        },
      })
      const scope = yield* Effect.scope

      const startAndWaitTwoTimeouts = Stream.unwrap(
        Effect.gen(function* () {
          const [child] = (yield* h.sessions.list({ parentID: h.parent.id })).data
          if (!child) throw new Error("missing worker")
          const job = yield* h.jobs.start({
            id: "job_mixed_timeout",
            type: "shell",
            title: "mixed timeout",
            metadata: { sessionID: child.id },
            recovery: { kind: "shell", sessionID: child.id, shellID: "job_mixed_timeout", command: "run mixed" },
            run: Deferred.await(release).pipe(Effect.as("mixed-done-output")),
          })
          yield* h.jobs.background(job.id)
          // Advance TestClock past the short timeout only after BOTH waiters have entered jobs.wait, then release
          // the job only after the short-timeout wait call has already returned "running".
          yield* Deferred.await(shortEntered).pipe(
            Effect.andThen(Deferred.await(longEntered)),
            Effect.andThen(TestClock.adjust("5 seconds")),
            Effect.forkIn(scope, { startImmediately: true }),
          )
          yield* h.bus
            .subscribe(SessionEvent.Tool.Success)
            .pipe(
              Stream.filter((event) => event.data.sessionID === child.id && event.data.id === "call-short-timeout"),
              Stream.take(1),
              Stream.runDrain,
              Effect.andThen(Deferred.succeed(release, undefined)),
              Effect.forkIn(scope, { startImmediately: true }),
            )
          return Stream.fromIterable(
            TestLLM.toolCalls(
              LLMEvent.toolCall({
                id: "call-short-timeout",
                name: "wait",
                input: { ids: ["job_mixed_timeout"], timeout: 5_000 },
              }),
              LLMEvent.toolCall({
                id: "call-long-timeout",
                name: "wait",
                input: { ids: ["job_mixed_timeout"], timeout: 60_000 },
              }),
            ),
          )
        }).pipe(Effect.orDie),
      )

      const result = yield* h.run('return await agent("Mixed wait timeouts", { agent: "reviewer" })', {
        reviewer: [startAndWaitTwoTimeouts, TestLLM.text("mixed ok", "mixed-done")],
      })
      expect(result).toBe("mixed ok")
      const [child] = (yield* h.sessions.list({ parentID: h.parent.id })).data
      const toolParts = (yield* h.sessions.context(child!.id)).flatMap((message) =>
        message.type === "assistant" ? message.content.filter((part) => part.type === "tool") : [],
      )
      const partText = (id: string) => {
        const part = toolParts.find((item) => item.id === id)
        if (part?.state.status !== "completed") throw new Error(`Tool ${id} did not complete: ${JSON.stringify(part)}`)
        return part.state.content.flatMap((item) => (item.type === "text" ? [item.text] : [])).join("\n")
      }
      expect(partText("call-short-timeout")).toContain("Command job_mixed_timeout (run mixed): running")
      expect(partText("call-long-timeout")).toContain("Command job_mixed_timeout (run mixed): completed")
      expect(partText("call-long-timeout")).toContain("mixed-done-output")
      expect(yield* h.jobs.pendingBackground).toEqual([])
    }),
  )

  e2e.effect("wait() verifies session ownership and generation when another session holds a live job with the same ID", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const parentRelease = yield* Deferred.make<void>()
      const parentJob = yield* h.jobs.start({
        id: "job_collide",
        type: "shell",
        title: "parent secret",
        metadata: { sessionID: h.parent.id },
        recovery: { kind: "shell", sessionID: h.parent.id, shellID: "job_collide", command: "parent secret" },
        run: Deferred.await(parentRelease).pipe(Effect.as("PARENT-SECRET-OUTPUT")),
      })
      yield* h.jobs.background(parentJob.id)
      yield* Deferred.succeed(parentRelease, undefined)
      yield* h.jobs.wait({ id: parentJob.id })

      const childNotificationID = SessionMessage.ID.create()
      const seedWorkerRowAndWait = Stream.unwrap(
        Effect.gen(function* () {
          const [child] = (yield* h.sessions.list({ parentID: h.parent.id })).data
          if (!child) throw new Error("missing worker")
          yield* h.db
            .insert(JobTable)
            .values({
              notification_id: childNotificationID,
              id: "job_collide",
              session_id: child.id,
              child_session_id: null,
              kind: "shell",
              title: "worker own",
              status: "completed",
              output: "WORKER-OWN-OUTPUT",
              error: null,
              recovery: { kind: "shell", sessionID: child.id, shellID: "job_collide", command: "worker own" },
              time_created: Date.now(),
              time_updated: Date.now(),
            })
            .run()
            .pipe(Effect.orDie)
          return Stream.fromIterable(TestLLM.toolCall("call-wait-collide", "wait", { ids: ["job_collide"] }))
        }).pipe(Effect.orDie),
      )

      const result = yield* h.run('return await agent("Collect own colliding job", { agent: "reviewer" })', {
        reviewer: [seedWorkerRowAndWait, TestLLM.text("got own output", "collide-done")],
      })
      expect(result).toBe("got own output")
      const requests = (yield* h.llm.requests()).filter((request) => request.model.id === "reviewer")
      expect(requests).toHaveLength(2)
      expect(text(requests[1]!)).toContain("WORKER-OWN-OUTPUT")
      expect(text(requests[1]!)).not.toContain("PARENT-SECRET-OUTPUT")
      // Worker acknowledged only its own row; the parent's live job and pending row remain untouched.
      const remaining = yield* h.jobs.pendingBackground
      expect(remaining.some((row) => row.notificationID === childNotificationID)).toBe(false)
      expect(
        remaining.some(
          (row) => row.id === "job_collide" && row.recovery.kind === "shell" && row.recovery.sessionID === h.parent.id,
        ),
      ).toBe(true)
      const parentLive = yield* h.jobs.get("job_collide")
      expect(parentLive?.output).toBe("PARENT-SECRET-OUTPUT")
      if (parentLive?.notificationID) yield* h.jobs.completeBackground(parentLive.notificationID)
    }),
  )
})

describe("llm()", () => {
  e2e.live("asks again with the schema problems until the answer fits, with no session history", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const result = yield* h.run(
        `return await llm("Classify: the app crashes on save", { schema: { type: "object", properties: { kind: { enum: ["bug", "feature"] } }, required: ["kind"], additionalProperties: false } })`,
        {
          build: [
            TestLLM.toolCall("call-1", "respond", { kind: "crash" }),
            TestLLM.toolCall("call-2", "respond", { kind: "bug" }),
          ],
        },
      )
      expect(JSON.parse(result)).toEqual({ kind: "bug" })
      const calls = (yield* h.llm.requests()).filter((request) => toolNames(request).includes("respond"))
      expect(calls).toHaveLength(2)
      expect(calls[0]?.messages).toHaveLength(1)
      expect(text(calls[0]!)).not.toContain("Run the script")
      expect(text(calls[1]!)).toContain("did not match the required schema")
    }),
  )

  e2e.live("falls back to toolChoice auto when a provider rejects named tool_choice", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const result = yield* h.run(
        `return await llm("Say ok", { schema: { type: "object", properties: { ok: { type: "boolean" } }, required: ["ok"] } })`,
        {
          build: [
            TestLLM.failAfter(
              new AIError({
                reason: new InvalidRequestError({ message: "Only tool_choice: auto is supported by this gateway" }),
              }),
            ),
            TestLLM.toolCall("call-auto", "respond", { ok: true }),
          ],
        },
      )
      expect(JSON.parse(result)).toEqual({ ok: true })
      const calls = (yield* h.llm.requests()).filter((request) => toolNames(request).includes("respond"))
      expect(calls).toHaveLength(2)
      expect(calls[0]?.toolChoice?.type).toBe("tool")
      expect(calls[1]?.toolChoice?.type).toBe("auto")
    }),
  )
})
