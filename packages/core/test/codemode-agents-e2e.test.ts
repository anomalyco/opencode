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
import { ShellSelect } from "@opencode/core/shell/select"
import { Skill } from "@opencode/core/skill"
import { Tool } from "@opencode/core/tool"
import { CodeModeAgentsPlugin } from "@opencode/core/tool/plugin/codemode-agents"
import { ShellTool } from "@opencode/core/tool/plugin/shell"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { Context, Deferred, Effect, Layer, Stream } from "effect"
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

const harness = Effect.fnUntraced(function* (options?: { readonly fullCodeMode?: boolean }) {
  const dir = yield* tmpdirScoped()
  yield* Effect.promise(() =>
    Bun.write(
      path.join(dir.path, "opencode.json"),
      JSON.stringify({
        experimental: {
          codemode_agents: true,
          ...(options?.fullCodeMode ? { full_codemode: true } : {}),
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
  const context = yield* Layer.buildWithScope(
    AppNodeBuilder.build(nodes, [
      Database.node.replace(Database.configured({ path: ":memory:" })),
      Global.node.replace(Layer.succeedContext(global)),
      offlineModels,
      PluginSupervisor.node.replace(pluginSupervisor),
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
  return { sessions, parent, llm, run, store, restart, jobs, bus, db }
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
        `return await Promise.all([1, 2].map((n) => agent("Say hi " + n, { agent: "reviewer" })))`,
        {
          reviewer: [TestLLM.text("hi", "child-1"), TestLLM.text("hi", "child-2")],
        },
      )
      expect(JSON.parse(result)).toEqual(["hi", "hi"])
      // The script has both answers, so neither child also reports to the parent session.
      expect((yield* h.sessions.context(h.parent.id)).filter((message) => message.type === "synthetic")).toEqual([])
    }),
  )

  e2e.live("stops a background command its child left running, so nothing wakes the child or the parent later", () =>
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
      yield* Deferred.await(stopped).pipe(Effect.timeout("5 seconds"))
      expect(yield* h.jobs.runningBackground).toEqual([])
      expect((yield* h.sessions.context(h.parent.id)).filter((message) => message.type === "synthetic")).toEqual([])
    }),
  )

  e2e.live("gives workers a wait tool (hidden from non-workers) that holds the turn until background commands finish", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const scope = yield* Effect.scope
      const release = yield* Deferred.make<void>()
      let activeDuringWait = false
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
          // Release the job only once the wait tool call is running, proving the worker stays active instead of going idle.
          yield* h.bus
            .subscribe(SessionEvent.Tool.Called)
            .pipe(
              Stream.filter((event) => event.data.sessionID === child.id && event.data.id === "call-wait"),
              Stream.take(1),
              Stream.runDrain,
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

  e2e.live("wait({ ids }) waits only for the requested IDs and rejects IDs owned by another session", () =>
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
      yield* Deferred.await(secondStopped).pipe(Effect.timeout("5 seconds"))
      yield* h.jobs.cancel(parentJob.id)
    }),
  )

  e2e.live(
    "shell background instruction in workers points to wait instead of going idle, and wait collects real shell output",
    () =>
      Effect.gen(function* () {
        const h = yield* harness()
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

  e2e.live("non-worker sessions still get the standard shell tool text and background instruction", () =>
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
      yield* h.sessions.wait(h.parent.id)
      const parentRequests = (yield* h.llm.requests()).filter((request) => request.model.id === "build")
      const parentShellTool = parentRequests[0]?.tools.find((tool) => tool.name === "shell")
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
      expect(text(parentRequests[1]!)).toContain("end your response; you will be resumed automatically")
    }),
  )

  e2e.live(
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

  e2e.live("wait({ timeout }) returns running commands on timeout without acknowledging them and enforces bounds", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const release = yield* Deferred.make<void>()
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
          return Stream.fromIterable(TestLLM.toolCall("call-wait-timeout", "wait", { timeout: 50 }))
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

  e2e.live("wait() acknowledges and returns a stale DB-only shell job row with no live in-memory job", () =>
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

  e2e.live("concurrent wait() calls in one step covering the same command both return its real result", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const scope = yield* Effect.scope
      const releaseOverlapping = yield* Deferred.make<void>()
      const releaseSequential = yield* Deferred.make<void>()
      const firstSequentialDone = yield* Deferred.make<void>()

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
          // Release only once both concurrent wait tool calls have been started in this step.
          yield* h.bus
            .subscribe(SessionEvent.Tool.Called)
            .pipe(
              Stream.filter(
                (event) =>
                  event.data.sessionID === child.id &&
                  (event.data.id === "call-overlap-id" || event.data.id === "call-overlap-all"),
              ),
              Stream.take(2),
              Stream.runDrain,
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

  e2e.live("concurrent wait() calls with different timeouts let the short one time out while the longer one collects", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const scope = yield* Effect.scope
      const release = yield* Deferred.make<void>()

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
          // Release the job only after the short-timeout wait call has already returned "running".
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
                input: { ids: ["job_mixed_timeout"], timeout: 50 },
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

  e2e.live("wait() verifies session ownership and generation when another session holds a live job with the same ID", () =>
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
      expect(remaining.some((row) => row.id === "job_collide" && row.recovery.kind === "shell" && row.recovery.sessionID === h.parent.id)).toBe(true)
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
