import { SubagentTool } from "@opencode/core/tool/plugin/subagent"
import { describe, expect } from "bun:test"
import path from "path"
import { AI, AIError } from "@opencode/ai/effect"
import type { LLMRequest } from "@opencode/ai/effect"
import { ChatCompletions } from "@opencode/ai/apis"
import { TestLLM } from "@opencode/ai/testing"
import { Agent } from "@opencode/core/agent"
import { Bus } from "@opencode/core/bus"
import { CodeModeAgents } from "@opencode/core/codemode/agents"
import { CodeModeRepl } from "@opencode/core/codemode/repl"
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
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionContext } from "@opencode/core/session/context"
import { SessionExecution } from "@opencode/core/session/execution"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionRestart } from "@opencode/core/session/execution/restart"
import { SessionRunnerModel } from "@opencode/core/session/runner/model"
import { SessionStore } from "@opencode/core/session/store"
import { SubagentJob } from "@opencode/core/session/subagent-job"
import { Skill } from "@opencode/core/skill"
import { Tool } from "@opencode/core/tool"
import { CodeModeAgentsPlugin } from "@opencode/core/tool/plugin/codemode-agents"
import { CrossSessionTools } from "@opencode/core/tool/plugin/cross-session"
import { CallID } from "@opencode/schema/tool"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { FSUtil } from "@opencode/util/fs-util"
import { Global } from "@opencode/util/global"
import { Cause, Context, Deferred, Effect, Exit, Fiber, Layer, Ref, Result, Schema, Stream } from "effect"
import { tempGlobalLayer } from "./fixture/global"
import { offlineModels } from "./fixture/models"
import { tmpdirScoped } from "./fixture/tmpdir"
import { testEffect } from "./lib/effect"
import { readInitial, readUpdate } from "./lib/instructions"
import { codeModeListings, noToolCalls, registerToolPlugin } from "./lib/tool"
import { languageModel } from "../../ai/test/lib/model"

const e2e = testEffect(Layer.empty)

const pluginSupervisor = (captured: Ref.Ref<CodeModeAgents.Implementation | undefined>) =>
  makeLocationNode({
    name: "test/codemode-agents-plugins",
    layer: Layer.effectDiscard(
      Effect.gen(function* () {
        const hooks = yield* PluginHooks.Service
        const registry = yield* CodeModeAgents.Service
        yield* registerToolPlugin(SubagentTool.Plugin, {}, (name, callback) => hooks.register("tool", name, callback))
        yield* registerToolPlugin(CrossSessionTools.Plugin, {}, (name, callback) =>
          hooks.register("tool", name, callback),
        )
        yield* registerToolPlugin(CodeModeAgentsPlugin.Plugin, {
          session: { hook: (name, callback, options) => hooks.register("session", name, callback, options) },
        })
        // Kept for tests that drive the registered implementation directly.
        yield* Ref.set(captured, yield* registry.current)
      }),
    ),
    deps: [
      Agent.node,
      CodeModeAgents.node,
      CodeModeRepl.node,
      Config.node,
      Environment.node,
      FileAccess.node,
      Flag.node,
      FSUtil.node,
      Job.node,
      Location.node,
      Model.node,
      Permission.node,
      PluginHooks.node,
      Session.node,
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
          languageModel({
            id: request.agent,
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

type Response = TestLLM.Response

const script = (responses: Record<string, ReadonlyArray<Response>>) => {
  const queues = new Map(Object.entries(responses).map(([agent, queue]) => [agent, [...queue]]))
  return (request: { readonly model: { readonly id: string } }) =>
    queues.get(request.model.id)?.shift() ?? TestLLM.text("unexpected request", "unexpected")
}

const harness = Effect.fnUntraced(function* (depth?: number) {
  const dir = yield* tmpdirScoped()
  yield* Effect.promise(() =>
    Bun.write(
      path.join(dir.path, "opencode.json"),
      JSON.stringify({ experimental: { codemode_agents: true, session_tools: true, subagent_depth: depth } }),
    ),
  )
  const location = Location.Ref.make({ directory: AbsolutePath.make(dir.path) })
  const captured = yield* Ref.make<CodeModeAgents.Implementation | undefined>(undefined)
  const scope = yield* Effect.scope
  const global = yield* Layer.buildWithScope(tempGlobalLayer, scope)
  const llmContext = yield* Layer.buildWithScope(
    TestLLM.layer({ fallback: TestLLM.text("fallback", "fallback") }),
    scope,
  )
  const context = yield* Layer.buildWithScope(
    AppNodeBuilder.build(nodes, [
      Database.node.replace(Database.configured({ path: ":memory:" })),
      Global.node.replace(Layer.succeedContext(global)),
      offlineModels,
      PluginSupervisor.node.replace(pluginSupervisor(captured)),
      LayerNodePlatform.aiClient.replace(Layer.succeedContext(llmContext as Context.Context<AI.Service>)),
      SessionRunnerModel.node.replace(modelLayer),
    ]),
    scope,
  )
  const locations = Context.get(context, LocationServiceMap.Service)
  yield* Plugin.Service.use((plugins) => plugins.awaitActivation).pipe(Effect.provide(locations.get(location)))
  const agents = yield* Agent.Service.use((agents) =>
    agents
      .transform((editor) => {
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
      })
      .pipe(Effect.as(agents)),
  ).pipe(Effect.provide(locations.get(location)))
  const sessions = Context.get(context, Session.Service)
  const sessionContext = Context.get(yield* locations.contextEffect(location), SessionContext.Service)
  const jobs = Context.get(context, Job.Service)
  const execution = Context.get(context, SessionExecution.Service)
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
  const implementation = yield* Ref.get(captured)
  return {
    sessions,
    sessionContext,
    agents,
    parent,
    llm,
    run,
    store,
    restart,
    implementation,
    jobs,
    execution,
    locations,
    location,
  }
})

const toolNames = (request: LLMRequest) => request.tools.map((tool) => tool.name)
const text = (request: LLMRequest) => JSON.stringify(request.messages)
const names = (selected: SessionContext.Selection) => selected.tools.definitions.map((tool) => tool.name)
const paths = (selected: SessionContext.Selection) =>
  codeModeListings(selected.tools.codeModeCatalog!).map((entry) => entry.path)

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
      // The registered plugin is what makes the parent get the guide.
      expect(JSON.stringify(requests.find((request) => request.model.id === "build"))).toContain("llm() in Code Mode")
      const [session] = (yield* h.sessions.list({ parentID: h.parent.id })).data
      expect(session?.title).toBe("bug hunt")
      expect(session && CodeModeAgents.isClosedWorker(session.id, session.metadata)).toBe(true)
    }),
  )

  e2e.live("fails the default general target and runs an explicitly allowed one when the policy denies general", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      yield* h.agents.transform((editor) => {
        editor.update(Agent.ID.make("general"), (agent) => {
          agent.mode = "subagent"
          agent.permissions.push({ action: "*", resource: "*", effect: "allow" })
        })
        editor.update(Agent.ID.make("build"), (agent) => {
          agent.permissions.push(
            { action: "subagent", resource: "*", effect: "deny" },
            { action: "subagent", resource: "reviewer", effect: "allow" },
          )
        })
      })
      const result = yield* h.run(
        `const denied = await agent("Say hi").then(() => "no error", (error) => error.message)
const allowed = await agent("Say hi", { agent: "reviewer" })
return { denied, allowed }`,
        { reviewer: [TestLLM.text("hi", "child-target")] },
      )
      expect(JSON.parse(result)).toEqual({ denied: "Permission denied: subagent", allowed: "hi" })
    }),
  )

  e2e.live("advertises only the subagent targets this policy can start, including ask", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      yield* h.agents.transform((editor) => {
        for (const id of ["general", "explore", "reviewer", "planner", "hidden"])
          editor.update(Agent.ID.make(id), (agent) => void (agent.mode = "subagent"))
        editor.update(Agent.ID.make("hidden"), (agent) => void (agent.hidden = true))
        editor.update(Agent.ID.make("only-primary"), (agent) => void (agent.mode = "primary"))
        editor.update(Agent.ID.make("root"), (agent) => {
          agent.mode = "primary"
          agent.permissions = [{ action: "*", resource: "*", effect: "allow" }]
        })
        editor.update(Agent.ID.make("build"), (agent) => {
          agent.permissions.push(
            { action: "*", resource: "*", effect: "allow" },
            { action: "subagent", resource: "*", effect: "deny" },
            { action: "subagent", resource: "general", effect: "allow" },
            { action: "subagent", resource: "explore", effect: "allow" },
            { action: "subagent", resource: "reviewer", effect: "allow" },
            { action: "subagent", resource: "planner", effect: "ask" },
          )
        })
      })

      // Created before the parent's session permissions narrow, so the children inherit an unrestricted policy.
      const child = yield* h.sessions.create({ parentID: h.parent.id, agent: Agent.ID.make("root") })
      const deep = yield* h.sessions.create({ parentID: child.id, agent: Agent.ID.make("root") })

      const selected = yield* h.sessionContext.select(h.parent.id)
      const first = yield* readInitial(selected.instructions)
      expect(first.text).toContain("this session can start")
      for (const id of ["general", "explore", "reviewer", "planner"]) expect(first.text).toContain(`"${id}"`)
      expect(first.text).not.toContain('"hidden"')
      expect(first.text).not.toContain('"only-primary"')
      expect(names(selected)).toContain("subagent")
      expect(paths(selected)).toContain("opencode.session.create")

      // A session-level deny narrows the advertised set without a new agent policy.
      yield* h.sessions.setPermissions({
        sessionID: h.parent.id,
        permissions: [{ action: "subagent", resource: "reviewer", effect: "deny" }],
      })
      const narrowed = yield* h.sessionContext.select(h.parent.id)
      const update = yield* readUpdate(narrowed.instructions, first)
      expect(update.changed).toBe(true)
      expect(update.text).not.toContain('"reviewer"')
      expect(update.text).toContain('"planner"')

      // With every target denied, the subagent tool has nothing to start.
      yield* h.sessions.setPermissions({
        sessionID: h.parent.id,
        permissions: [
          { action: "subagent", resource: "general", effect: "deny" },
          { action: "subagent", resource: "explore", effect: "deny" },
          { action: "subagent", resource: "reviewer", effect: "deny" },
          { action: "subagent", resource: "planner", effect: "deny" },
        ],
      })
      const none = yield* h.sessionContext.select(h.parent.id)
      expect(names(none)).not.toContain("subagent")
      expect((yield* readInitial(none.instructions)).text).toContain("## llm() in Code Mode")

      // A whole-action deny also removes root session creation, while explicit prompts stay available.
      yield* h.sessions.setPermissions({
        sessionID: h.parent.id,
        permissions: [{ action: "subagent", resource: "*", effect: "deny" }],
      })
      const denied = yield* h.sessionContext.select(h.parent.id)
      expect(paths(denied)).not.toContain("opencode.session.create")
      expect(paths(denied)).toContain("opencode.session.prompt")

      // One level down, general is still the default target; at the depth limit nothing can delegate.
      const near = yield* h.sessionContext.select(child.id)
      expect(names(near)).toContain("subagent")
      expect(paths(near)).toContain("opencode.session.create")
      expect((yield* readInitial(near.instructions)).text).toContain(
        'default `"general"`, use `"explore"` for read-only work',
      )
      const atLimit = yield* h.sessionContext.select(deep.id)
      expect(names(atLimit)).not.toContain("subagent")
      expect(paths(atLimit)).not.toContain("opencode.session.create")
      expect((yield* readInitial(atLimit.instructions)).text).toContain("## llm() in Code Mode")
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

  e2e.live("releases a durable agent() child on restart when no script resumes to wait on it", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      // A durable child and an older marker written before durable agent() both have nobody left to resume them.
      const durableID = Session.ID.create()
      const legacyID = Session.ID.create()
      yield* h.sessions.create({
        id: durableID,
        parentID: h.parent.id,
        title: "orphan",
        agent: Agent.ID.make("reviewer"),
        metadata: { [CodeModeAgents.METADATA_KEY]: { childID: durableID, structured: false, kind: "agent" } },
      })
      yield* h.sessions.create({
        id: legacyID,
        parentID: h.parent.id,
        title: "legacy orphan",
        agent: Agent.ID.make("reviewer"),
        metadata: { [CodeModeAgents.METADATA_KEY]: { childID: legacyID, structured: false } },
      })
      yield* h.store.claim(durableID)
      yield* h.store.claim(legacyID)
      expect(yield* h.store.listSuspended()).toEqual(expect.arrayContaining([durableID, legacyID]))

      yield* h.restart.resumeSuspendedSessions
      expect(yield* h.store.listSuspended()).not.toContain(durableID)
      expect(yield* h.store.listSuspended()).not.toContain(legacyID)
      for (const id of [durableID, legacyID]) {
        const session = yield* h.sessions.get(id)
        expect(CodeModeAgents.isClosedWorker(id, session.metadata)).toBe(true)
      }
      expect(yield* h.llm.requests()).toHaveLength(0)
    }),
  )

  e2e.live("without a schema returns the child's final text; calls started together all finish", () =>
    Effect.gen(function* () {
      const h = yield* harness(1)
      const result = yield* h.run(
        `return await Promise.all([1, 2].map((n) => agent("Say hi " + n, { agent: "reviewer" })))`,
        {
          reviewer: [TestLLM.text("hi", "child-1"), TestLLM.text("hi", "child-2")],
        },
      )
      expect(JSON.parse(result)).toEqual(["hi", "hi"])
      // Children at the depth limit only get the llm() guide.
      const requests = yield* h.llm.requests()
      const parent = requests.find((request) => request.model.id === "build")!
      const child = requests.find((request) => request.model.id === "reviewer")!
      expect(toolNames(parent)).toContain("subagent")
      expect(toolNames(child)).not.toContain("subagent")
      expect(JSON.stringify(parent.system)).toContain("await agent(")
      expect(JSON.stringify(child.system)).toContain("## llm() in Code Mode")
      expect(JSON.stringify(child.system)).not.toContain("await agent(")
    }),
  )

  e2e.live("retries the task after the schema reminder still misses when retries remain", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const result = yield* h.run(
        `return await agent("Find bugs", { agent: "reviewer", retries: 1, schema: { type: "object", properties: { bugs: { type: "array", items: { type: "string" } } }, required: ["bugs"], additionalProperties: false } })`,
        {
          reviewer: [
            TestLLM.text("I forgot", "miss-1"),
            TestLLM.text("Still forgot", "miss-2"),
            TestLLM.toolCall("call-good", "structured_output", { bugs: ["off by one"] }),
          ],
        },
      )
      expect(JSON.parse(result)).toEqual({ bugs: ["off by one"] })
    }),
  )

  e2e.live("fails with the reminder turn's error and the child session", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const message = yield* h.run(
        `return await agent("Find bugs", { agent: "reviewer", schema: { type: "object", properties: { bugs: { type: "array", items: { type: "string" } } }, required: ["bugs"], additionalProperties: false } }).then(() => "no error", (error) => error.message)`,
        {
          reviewer: [
            TestLLM.text("I forgot", "miss-1"),
            TestLLM.failAfter(new AIError({ reason: new AIError.InvalidRequest({ message: "provider exploded" }) })),
          ],
        },
      )
      const [child] = (yield* h.sessions.list({ parentID: h.parent.id })).data
      expect(message).toBe(`provider exploded (session ${child!.id})`)
    }),
  )

  e2e.live("does not repeat the schema reminder when wait re-enters after it already ran", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const implementation = h.implementation
      if (implementation === undefined) throw new Error("agent() is not registered")
      const execution: Parameters<CodeModeAgents.Implementation["llm"]>[1] = {
        sessionID: h.parent.id,
        agent: Agent.ID.make("build"),
        messageID: SessionMessage.ID.make("msg_reminder_resume"),
        id: CallID.make("call_reminder_resume"),
        progress: () => Effect.void,
        tool: noToolCalls,
        signal: new AbortController().signal,
      }
      const output = CodeModeAgents.output({
        type: "object",
        properties: { bugs: { type: "array", items: { type: "string" } } },
        required: ["bugs"],
        additionalProperties: false,
      })
      if (Result.isFailure(output)) throw new Error(output.failure)
      const input = { prompt: "Find bugs", agent: "reviewer", output: output.success }
      yield* h.llm.push(TestLLM.text("I forgot", "miss-1"), TestLLM.text("Still forgot", "miss-2"))
      const data = yield* implementation.agent.start(input, execution)
      const childID = Session.ID.make(data.childSessionID)
      const reminder = `You ended without calling ${CodeModeAgents.OUTPUT_TOOL}. Call it now with your result, and do nothing else.`

      // The task and its one reminder both answer in text, so this attempt ends with the schema miss.
      const first = yield* Effect.flip(implementation.agent.wait(data, input, execution))
      expect(first.message).toContain("finished without returning a result")

      // A resumed wait re-enters attempt() with the reminder already the latest user turn. It must not send it again.
      const second = yield* Effect.flip(implementation.agent.wait(data, input, execution))
      expect(second.message).toContain("finished without returning a result")
      const reminders = (yield* h.sessions.messages({ sessionID: childID, type: "user" })).filter(
        (message) => message.type === "user" && message.text === reminder,
      )
      expect(reminders).toHaveLength(1)
    }),
  )

  e2e.live("shares one retry budget between schema misses and errors", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const result = yield* h.run(
        `return await agent("Find bugs", { agent: "reviewer", retries: 1, schema: { type: "object", properties: { bugs: { type: "array", items: { type: "string" } } }, required: ["bugs"], additionalProperties: false } })`,
        {
          reviewer: [
            TestLLM.text("I forgot", "miss-1"),
            TestLLM.text("Still forgot", "miss-2"),
            TestLLM.failAfter(new AIError({ reason: new AIError.InvalidRequest({ message: "provider exploded" }) })),
            TestLLM.text("should not run", "extra"),
          ],
        },
      )
      // The schema miss spent the only retry, so the error on the second attempt is final.
      expect(result).toContain("provider exploded")
      const calls = (yield* h.llm.requests()).filter((request) => request.model.id === "reviewer")
      // First attempt, its schema reminder, and the one retry: no third attempt.
      expect(calls).toHaveLength(3)
    }),
  )

  e2e.live("retries a failed child in the same session when retries remain", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const result = yield* h.run(`return await agent("Say hi", { agent: "reviewer", retries: 1 })`, {
        reviewer: [
          TestLLM.failAfter(new AIError({ reason: new AIError.InvalidRequest({ message: "provider exploded" }) })),
          TestLLM.text("hi", "child-retry"),
        ],
      })
      expect(result).toBe("hi")
      const [child] = (yield* h.sessions.list({ parentID: h.parent.id })).data
      const messages = yield* h.sessions.messages({ sessionID: child!.id, type: "assistant" })
      // The failed attempt and the successful retry share one child session.
      expect(messages).toHaveLength(2)
      expect(messages.some((message) => message.type === "assistant" && message.error !== undefined)).toBe(true)
      expect(CodeModeAgents.isClosedWorker(child!.id, child!.metadata)).toBe(true)
    }),
  )

  e2e.live("leaves the child open when wait is interrupted (suspend), closes on finish and cancel", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const implementation = h.implementation
      if (implementation === undefined) throw new Error("agent() is not registered")
      const execution: Parameters<CodeModeAgents.Implementation["llm"]>[1] = {
        sessionID: h.parent.id,
        agent: Agent.ID.make("build"),
        messageID: SessionMessage.ID.make("msg_suspend_close"),
        id: CallID.make("call_suspend_close"),
        progress: () => Effect.void,
        tool: noToolCalls,
        signal: new AbortController().signal,
      }

      // 1. Interrupting wait (as suspend does) must not close or interrupt the child; resuming wait completes and closes it.
      const started = yield* Deferred.make<void>()
      const release = yield* Deferred.make<void>()
      yield* h.llm.push(
        Stream.fromEffect(Deferred.succeed(started, undefined).pipe(Effect.andThen(Deferred.await(release)))).pipe(
          Stream.flatMap(() => Stream.fromIterable(TestLLM.text("resumed answer", "resumed-1"))),
        ),
      )
      const input = { prompt: "Work across suspend", agent: "reviewer" }
      const data = yield* implementation.agent.start(input, execution)
      const childID = Session.ID.make(data.childSessionID)
      yield* Deferred.await(started)

      const waitFiber = yield* Effect.forkChild(implementation.agent.wait(data, input, execution))
      yield* Fiber.interrupt(waitFiber)
      const mid = yield* h.sessions.get(childID)
      expect(CodeModeAgents.isClosedWorker(childID, mid.metadata)).toBe(false)
      expect((yield* h.sessions.active).has(childID)).toBe(true)

      yield* Deferred.succeed(release, undefined)
      const answer = yield* implementation.agent.wait(data, input, execution)
      expect(answer).toBe("resumed answer")
      const done = yield* h.sessions.get(childID)
      expect(CodeModeAgents.isClosedWorker(childID, done.metadata)).toBe(true)

      // 2. Real abort calls cancel(), which stops the child, cancels its jobs, and marks it durably closed.
      const abortStarted = yield* Deferred.make<void>()
      yield* h.llm.push(Stream.fromEffect(Deferred.succeed(abortStarted, undefined).pipe(Effect.andThen(Effect.never))))
      const aborted = yield* implementation.agent.start({ prompt: "Hang forever", agent: "reviewer" }, execution)
      const abortedID = Session.ID.make(aborted.childSessionID)
      yield* Deferred.await(abortStarted)
      yield* h.jobs.start({
        id: "sh_agent_abort",
        type: "shell",
        recovery: { kind: "shell", sessionID: abortedID, shellID: "sh_agent_abort", command: "sleep 60" },
        background: true,
        run: Effect.never,
      })

      yield* implementation.agent.cancel(aborted, execution)
      expect((yield* h.sessions.active).has(abortedID)).toBe(false)
      expect(yield* h.jobs.backgroundJobs).toEqual([])
      const closed = yield* h.sessions.get(abortedID)
      expect(CodeModeAgents.isClosedWorker(abortedID, closed.metadata)).toBe(true)
    }),
  )

  e2e.live("fails only this call when something else interrupts its child", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const implementation = h.implementation
      if (implementation === undefined) throw new Error("agent() is not registered")
      const execution: Parameters<CodeModeAgents.Implementation["llm"]>[1] = {
        sessionID: h.parent.id,
        agent: Agent.ID.make("build"),
        messageID: SessionMessage.ID.make("msg_child_interrupted"),
        id: CallID.make("call_child_interrupted"),
        progress: () => Effect.void,
        tool: noToolCalls,
        signal: new AbortController().signal,
      }
      const started = yield* Deferred.make<void>()
      yield* h.llm.push(Stream.fromEffect(Deferred.succeed(started, undefined).pipe(Effect.andThen(Effect.never))))
      const input = { prompt: "Hang until interrupted", agent: "reviewer", retries: 1 }
      const data = yield* implementation.agent.start(input, execution)
      yield* Deferred.await(started)

      // Interrupting the child (as opencode.session.interrupt does) must reject this agent() call, not interrupt the
      // wait and with it the Code Mode run and every sibling lane.
      const waitFiber = yield* Effect.forkChild(implementation.agent.wait(data, input, execution))
      // Let the wait join the child's run first.
      yield* Effect.sleep("50 millis")
      yield* h.sessions.interrupt(Session.ID.make(data.childSessionID))
      const exit = yield* Fiber.await(waitFiber)
      expect(Exit.isFailure(exit) && !Cause.hasInterrupts(exit.cause)).toBe(true)
      if (Exit.isFailure(exit)) expect(Cause.squash(exit.cause)).toBeInstanceOf(CodeModeAgents.CallError)
      // The interrupt is not a failed attempt: retries must not prompt the child to start the task again.
      const prompts = yield* h.sessions.messages({ sessionID: Session.ID.make(data.childSessionID), type: "user" })
      expect(prompts).toHaveLength(1)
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
                reason: new AIError.InvalidRequest({ message: "Only tool_choice: auto is supported by this gateway" }),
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

describe("agent.start() worker handles", () => {
  e2e.live("runs FIFO ask() turns with isolated per-turn schema, wait permission, and zero parent reports", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const result = yield* h.run(
        [
          `const w = await agent.start({ agent: "reviewer", label: "multi-turn" })`,
          `const schema = { type: "object", properties: { n: { type: "integer" } }, required: ["n"], additionalProperties: false }`,
          `const [first, second, third] = await Promise.all([w.ask("Turn 1", { schema }), w.ask("Turn 2"), w.ask("Turn 3", { schema })])`,
          `await w.close()`,
          `return { id: w.id, first, second, third }`,
        ].join("\n"),
        {
          reviewer: [
            TestLLM.toolCall("call-t1", "structured_output", { n: 1 }),
            TestLLM.text("Turn 2 reply", "turn-2"),
            TestLLM.text("Forgot tool", "turn-3-text"),
            TestLLM.toolCall("call-t3", "structured_output", { n: 3 }),
          ],
        },
      )
      const parsed = JSON.parse(result)
      expect(parsed).toMatchObject({ first: { n: 1 }, second: "Turn 2 reply", third: { n: 3 } })

      const child = (yield* h.llm.requests()).filter((request) => request.model.id === "reviewer")
      expect(child).toHaveLength(4)
      expect(toolNames(child[0]!)).toContain("structured_output")
      expect(toolNames(child[1]!)).not.toContain("structured_output")
      expect(text(child[1]!)).toContain("Turn 1")
      expect(text(child[1]!)).toContain("Turn 2")
      expect(toolNames(child[2]!)).toContain("structured_output")
      expect(text(child[3]!)).toContain("You ended without calling structured_output")

      const workerSession = yield* h.sessions.get(Session.ID.make(parsed.id))
      expect(workerSession.permissions).toContainEqual({ action: "structured_output", resource: "*", effect: "allow" })
      expect((yield* h.sessions.messages({ sessionID: h.parent.id })).filter((m) => m.type === "synthetic")).toEqual([])
      const executePart = (yield* h.sessions.context(h.parent.id))
        .flatMap((message) => (message.type === "assistant" ? message.content : []))
        .find((item) => item.type === "tool" && item.id === "call-execute")
      expect(
        executePart?.type === "tool" && executePart.state.status === "completed" && executePart.state.metadata,
      ).toMatchObject({
        toolCalls: [{ tool: "agent.start", status: "completed", input: { label: "multi-turn", agent: "reviewer" } }],
      })
    }),
  )

  e2e.live("w.stop() cancels an active turn and queued asks while keeping the handle open", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const turnStarted = yield* Deferred.make<void>()
      yield* Tool.Service.use((registry) =>
        registry.transform((editor) => {
          editor.add({
            name: "wait_turn_started",
            description: "Test latch",
            input: Schema.Struct({}),
            execute: () => Deferred.await(turnStarted).pipe(Effect.as({ content: "started" })),
          })
        }),
      ).pipe(Effect.provide(h.locations.get(h.location)))

      const parsed = JSON.parse(
        yield* h.run(
          [
            `const w = await agent.start({ agent: "reviewer" })`,
            `const first = w.ask("Slow").then(() => "ok", (e) => e.message)`,
            `const second = w.ask("Queued").then(() => "ok", (e) => e.message)`,
            `await tools.wait_turn_started({})`,
            `await w.stop()`,
            `return { first: await first, second: await second, after: await w.ask("Fresh") }`,
          ].join("\n"),
          {
            reviewer: [
              Stream.fromEffect(Deferred.succeed(turnStarted, undefined).pipe(Effect.andThen(Effect.never))),
              TestLLM.text("Recovered reply", "after-stop"),
            ],
          },
        ),
      )
      expect(parsed.first).toContain("was stopped")
      expect(parsed.second).toContain("was stopped")
      expect(parsed.after).toBe("Recovered reply")
    }),
  )

  e2e.live("w.jobs() lists running jobs and script exit auto-closes handle, jobs, and descendants quietly", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const grandchildID = Session.ID.create()
      const grandchildStarted = yield* Deferred.make<void>()
      yield* Tool.Service.use((registry) =>
        registry.transform((editor) => {
          editor.add({
            name: "seed_worker_work",
            description: "Seeds worker background work",
            input: Schema.Struct({ workerID: Schema.String }),
            execute: (input) =>
              Effect.gen(function* () {
                const workerID = Session.ID.make(input.workerID)
                yield* h.jobs.start({
                  id: "sh_worker_bg",
                  type: "shell",
                  title: "sleep 60",
                  recovery: { kind: "shell", sessionID: workerID, shellID: "sh_worker_bg", command: "sleep 60" },
                  background: true,
                  run: Effect.never,
                })
                yield* h.jobs.start({
                  id: "cm_worker_bg",
                  type: "codemode",
                  title: "Code Mode script",
                  recovery: { kind: "codemode", sessionID: workerID, jobID: "cm_worker_bg" },
                  background: true,
                  run: Effect.never,
                })
                yield* h.sessions.create({
                  id: grandchildID,
                  parentID: workerID,
                  title: "grandchild",
                  agent: Agent.ID.make("reviewer"),
                })
                yield* h.sessions.prompt({ sessionID: grandchildID, text: "Work forever", resume: false })
                yield* h.jobs.start({
                  id: grandchildID,
                  type: "subagent",
                  recovery: {
                    kind: "subagent",
                    parentSessionID: workerID,
                    childSessionID: grandchildID,
                    agent: "reviewer",
                    description: "grandchild",
                  },
                  background: true,
                  run: h.execution.resume(grandchildID).pipe(Effect.as("")),
                })
                yield* Deferred.await(grandchildStarted)
                return { content: "seeded" }
              }).pipe(Effect.orDie),
          })
        }),
      ).pipe(Effect.provide(h.locations.get(h.location)))

      const parsed = JSON.parse(
        yield* h.run(
          `const w = await agent.start({ agent: "reviewer" })\nawait tools.seed_worker_work({ workerID: w.id })\nreturn { id: w.id, jobs: await w.jobs() }`,
          {
            reviewer: [
              Stream.fromEffect(Deferred.succeed(grandchildStarted, undefined).pipe(Effect.andThen(Effect.never))),
            ],
          },
        ),
      )
      const workerID = Session.ID.make(parsed.id)
      expect(parsed.jobs).toEqual([
        {
          id: "sh_worker_bg",
          kind: "shell",
          title: "sleep 60",
          command: "sleep 60",
          status: "running",
          startedAt: expect.any(Number),
        },
        {
          id: "cm_worker_bg",
          kind: "codemode",
          title: "Code Mode script",
          status: "running",
          startedAt: expect.any(Number),
        },
      ])
      expect(yield* h.jobs.backgroundJobs).toEqual([])
      expect(yield* h.jobs.pendingBackground).toEqual([])
      expect((yield* h.sessions.active).has(workerID)).toBe(false)
      expect((yield* h.sessions.active).has(grandchildID)).toBe(false)
      expect((yield* h.sessions.messages({ sessionID: h.parent.id })).filter((m) => m.type === "synthetic")).toEqual([])
      expect((yield* h.sessions.messages({ sessionID: workerID })).filter((m) => m.type === "synthetic")).toEqual([])
    }),
  )

  e2e.live("persists closed: true to reject turns while allowing unclosed markers from another process", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const workerID = Session.ID.make(
        yield* h.run(`const w = await agent.start({ agent: "reviewer" })\nawait w.ask("hi")\nreturn w.id`, {
          reviewer: [TestLLM.text("hello", "w-reply")],
        }),
      )
      const closed = yield* h.sessions.get(workerID)
      expect(CodeModeAgents.sessionMarker(workerID, closed.metadata)).toEqual({
        childID: workerID,
        kind: "worker",
        structured: false,
        closed: true,
      })

      const tag = (effect: Effect.Effect<unknown, { readonly _tag: string }>) =>
        effect.pipe(
          Effect.flip,
          Effect.map((error) => error._tag),
        )
      expect(
        yield* Effect.all([
          tag(h.sessions.prompt({ sessionID: workerID, text: "late" })),
          tag(h.sessions.resume(workerID)),
          tag(h.sessions.compact({ sessionID: workerID })),
          tag(h.sessions.shell({ sessionID: workerID, command: "echo hi" })),
          tag(h.sessions.skill({ sessionID: workerID, skill: Skill.ID.make("codemode-agents") })),
        ]),
      ).toEqual([
        "Session.ClosedError",
        "Session.ClosedError",
        "Session.ClosedError",
        "Session.ClosedError",
        "Session.ClosedError",
      ])
      expect((yield* h.sessions.messages({ sessionID: workerID })).length).toBeGreaterThan(0)
      yield* h.sessions.rename({ sessionID: workerID, title: "inspected" })
      yield* h.sessions.remove(workerID)

      // Unclosed marker not in this process's openWorkers (historical child or worker owned by another process).
      const foreignWorkerID = Session.ID.create()
      yield* h.sessions.create({
        id: foreignWorkerID,
        parentID: h.parent.id,
        title: "foreign-or-historical",
        agent: Agent.ID.make("reviewer"),
        metadata: { [CodeModeAgents.METADATA_KEY]: { childID: foreignWorkerID, structured: false } },
      })
      yield* h.sessions.prompt({ sessionID: foreignWorkerID, text: "still allowed", resume: false })
      expect((yield* h.sessions.inbox(foreignWorkerID)).length).toBe(1)
    }),
  )

  e2e.live("cleans up orphaned unclosed workers and descendants on restart and marks them durably closed", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const deadWorkerID = Session.ID.create()
      const grandchildID = Session.ID.create()
      yield* h.sessions.create({
        id: deadWorkerID,
        parentID: h.parent.id,
        title: "dead worker",
        agent: Agent.ID.make("reviewer"),
        metadata: { [CodeModeAgents.METADATA_KEY]: { childID: deadWorkerID, structured: false } },
      })
      yield* h.sessions.create({
        id: grandchildID,
        parentID: deadWorkerID,
        title: "orphan grandchild",
        agent: Agent.ID.make("reviewer"),
      })
      yield* h.store.claim(deadWorkerID)
      yield* h.store.claim(grandchildID)
      yield* h.jobs.start({
        id: "sh_orphan",
        type: "shell",
        recovery: { kind: "shell", sessionID: deadWorkerID, shellID: "sh_orphan", command: "sleep 60" },
        background: true,
        run: Effect.never,
      })
      yield* h.jobs.start({
        id: "cm_orphan",
        type: "codemode",
        recovery: { kind: "codemode", sessionID: deadWorkerID, jobID: "cm_orphan" },
        background: true,
        run: Effect.never,
      })
      yield* h.jobs.start({
        id: grandchildID,
        type: "subagent",
        recovery: {
          kind: "subagent",
          parentSessionID: deadWorkerID,
          childSessionID: grandchildID,
          agent: "reviewer",
          description: "orphan grandchild",
        },
        background: true,
        run: Effect.never,
      })

      yield* h.restart.resumeSuspendedSessions

      expect(yield* h.store.listSuspended()).toEqual([])
      expect(yield* h.jobs.pendingBackground).toEqual([])
      expect(yield* h.llm.requests()).toHaveLength(0)
      expect(yield* h.sessions.inbox(h.parent.id)).toEqual([])
      expect(yield* h.sessions.inbox(deadWorkerID)).toEqual([])
      const updated = yield* h.sessions.get(deadWorkerID)
      expect(CodeModeAgents.isClosedWorker(deadWorkerID, updated.metadata)).toBe(true)
      const promptError = yield* h.sessions.prompt({ sessionID: deadWorkerID, text: "after restart" }).pipe(Effect.flip)
      expect(promptError._tag).toBe("Session.ClosedError")
    }),
  )

  e2e.live("rejects structured_output inside execute or nested context.tool.call", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const tools = yield* Tool.Service.use((s) => Effect.succeed(s)).pipe(Effect.provide(h.locations.get(h.location)))
      yield* tools.transform((ed) =>
        ed.add({
          name: "proxy_out",
          description: "Proxy",
          input: Schema.Struct({}),
          execute: (_, ctx) => ctx.tool.call(CodeModeAgents.OUTPUT_TOOL, { ok: true }),
        }),
      )
      const snap = yield* tools.snapshot(undefined, { mode: { full: false, agents: true } })
      const code = `return [await tools.structured_output({ ok: true }).catch((e) => e.message), await tools.proxy_out({}).catch((e) => e.message)]`
      const res = yield* snap.execute({
        sessionID: h.parent.id,
        agent: Agent.ID.make("build"),
        messageID: SessionMessage.ID.make("msg_so"),
        call: { type: "tool-call", id: "call-so", name: "execute", input: { code } },
      })
      const msg = "structured_output must be called directly, not inside execute."
      expect(JSON.parse((res.output as { output: string }).output)).toEqual([msg, msg])
    }),
  )
})
