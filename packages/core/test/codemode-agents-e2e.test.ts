import { describe, expect } from "bun:test"
import path from "path"
import { AIError, InvalidRequestError, LanguageModel } from "@opencode/ai/effect"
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
import { SessionExecution } from "@opencode/core/session/execution"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionRestart } from "@opencode/core/session/execution/restart"
import { SessionRunnerModel } from "@opencode/core/session/runner/model"
import { SessionStore } from "@opencode/core/session/store"
import { SubagentJob } from "@opencode/core/session/subagent-job"
import { Skill } from "@opencode/core/skill"
import { Tool } from "@opencode/core/tool"
import { CodeModeAgentsPlugin } from "@opencode/core/tool/plugin/codemode-agents"
import { CallID } from "@opencode/schema/tool"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { Context, Effect, Layer, Ref, Result } from "effect"
import { tempGlobalLayer } from "./fixture/global"
import { offlineModels } from "./fixture/models"
import { tmpdirScoped } from "./fixture/tmpdir"
import { testEffect } from "./lib/effect"
import { noToolCalls, registerToolPlugin } from "./lib/tool"

const e2e = testEffect(Layer.empty)

const pluginSupervisor = (captured: Ref.Ref<CodeModeAgents.Implementation | undefined>) =>
  makeLocationNode({
    name: "test/codemode-agents-plugins",
    layer: Layer.effectDiscard(
      Effect.gen(function* () {
        const hooks = yield* PluginHooks.Service
        const registry = yield* CodeModeAgents.Service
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

// Each agent gets a model named after it unless an explicit non-default model was selected.
const makeModelLayer = (capabilities: Record<string, Partial<Model.Capabilities>> = {}) =>
  Layer.succeed(
    SessionRunnerModel.Service,
    SessionRunnerModel.Service.of({
      select: (session) => Effect.fail(new SessionRunnerModel.ModelNotSelectedError({ sessionID: session.id })),
      resolve: (session, _available, request) => {
        const id = session.model && session.model.id !== "build" ? session.model.id : request.agent
        return Effect.succeed(
          SessionRunnerModel.resolved(LanguageModel.make({ id, provider: "test", route: OpenAIChat.route }), {
            capabilities: { tools: true, input: ["text"], output: ["text"], ...(capabilities[id] ?? {}) },
            cost: [],
            limit: { context: 200_000, output: 32_000 },
          }),
        )
      },
    }),
  )

type Response = TestLLM.Response

const script = (responses: Record<string, ReadonlyArray<Response>>) => {
  const queues = new Map(Object.entries(responses).map(([agent, queue]) => [agent, [...queue]]))
  return (request: { readonly model: { readonly id: string } }) =>
    queues.get(request.model.id)?.shift() ?? TestLLM.text("unexpected request", "unexpected")
}

const harness = Effect.fnUntraced(function* (capabilities: Record<string, Partial<Model.Capabilities>> = {}) {
  const dir = yield* tmpdirScoped()
  yield* Effect.promise(() =>
    Bun.write(path.join(dir.path, "opencode.json"), JSON.stringify({ experimental: { codemode_agents: true } })),
  )
  const location = Location.Ref.make({ directory: AbsolutePath.make(dir.path) })
  const captured = yield* Ref.make<CodeModeAgents.Implementation | undefined>(undefined)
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
      PluginSupervisor.node.replace(pluginSupervisor(captured)),
      LayerNodePlatform.llmClient.replace(Layer.succeedContext(llmContext as Context.Context<LLMClientService>)),
      SessionRunnerModel.node.replace(makeModelLayer(capabilities)),
    ]),
    scope,
  )
  const locations = Context.get(context, LocationServiceMap.Service)
  yield* Plugin.Service.use((plugins) => plugins.awaitActivation).pipe(Effect.provide(locations.get(location)))
  if (Object.keys(capabilities).length > 0) {
    const providerID = Provider.ID.make("test")
    yield* Provider.Service.use((providers) =>
      providers.transform((editor) => {
        editor.update(providerID, (provider) => {
          provider.name = "Test"
          provider.activation = "enabled"
        })
      }),
    ).pipe(Effect.provide(locations.get(location)))
    yield* Model.Service.use((models) =>
      models.transform((editor) => {
        for (const [id, caps] of Object.entries(capabilities)) {
          editor.update(providerID, Model.ID.make(id), (model) => {
            model.capabilities = Model.mergeCapabilities(caps, model.capabilities)
          })
        }
      }),
    ).pipe(Effect.provide(locations.get(location)))
  }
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
  const implementation = yield* Ref.get(captured)
  return { sessions, parent, llm, run, store, restart, implementation }
})

const toolNames = (request: LLMRequest) => request.tools.map((tool) => tool.name)
const text = (request: LLMRequest) => JSON.stringify(request.messages)
const messageTexts = (request: LLMRequest) =>
  request.messages
    .flatMap((message) =>
      message.role === "user" || message.role === "assistant"
        ? message.content.flatMap((part) => (part.type === "text" ? [part.text] : []))
        : [],
    )
    .join("\n")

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
            TestLLM.failAfter(new AIError({ reason: new InvalidRequestError({ message: "provider exploded" }) })),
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
          TestLLM.failAfter(new AIError({ reason: new InvalidRequestError({ message: "provider exploded" }) })),
          TestLLM.text("hi", "child-retry"),
        ],
      })
      expect(result).toBe("hi")
      const [child] = (yield* h.sessions.list({ parentID: h.parent.id })).data
      const messages = yield* h.sessions.messages({ sessionID: child!.id, type: "assistant" })
      // The failed attempt and the successful retry share one child session.
      expect(messages).toHaveLength(2)
      expect(messages.some((message) => message.type === "assistant" && message.error !== undefined)).toBe(true)
    }),
  )

  e2e.live("accepts valid JSON text from a tool-capable child without sending a reminder turn", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const result = yield* h.run(
        `return await agent("List tags", { agent: "reviewer", schema: { type: "array", items: { type: "string" } } })`,
        {
          reviewer: [TestLLM.text('Here are the tags:\n```json\n["alpha", "beta"]\n```', "child-json")],
        },
      )
      expect(JSON.parse(result)).toEqual(["alpha", "beta"])
      const child = (yield* h.llm.requests()).filter((request) => request.model.id === "reviewer")
      expect(child).toHaveLength(1)
    }),
  )

  e2e.live(
    "sends a reminder when a tool-capable child answers in non-JSON prose and accepts JSON text after reminder",
    () =>
      Effect.gen(function* () {
        const h = yield* harness()
        const result = yield* h.run(
          `return await agent("Check build", { agent: "reviewer", schema: { type: "object", properties: { ok: { type: "boolean" } }, required: ["ok"], additionalProperties: false } })`,
          {
            reviewer: [TestLLM.text("Everything looks good to me.", "prose-1"), TestLLM.text('{"ok": true}', "json-2")],
          },
        )
        expect(JSON.parse(result)).toEqual({ ok: true })
        const child = (yield* h.llm.requests()).filter((request) => request.model.id === "reviewer")
        expect(child).toHaveLength(2)
        expect(messageTexts(child[1]!)).toContain("You ended without calling structured_output")
      }),
  )

  e2e.live("reminds a tool-capable child instead of accepting a stray JSON snippet from prose", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const result = yield* h.run(
        `return await agent("Find real tags", { agent: "reviewer", schema: { type: "array" } })`,
        {
          reviewer: [
            TestLLM.text("I checked [1, 2, 3] in the fixture and found the real tags.", "prose-with-array"),
            TestLLM.toolCall("call-real", "structured_output", { value: ["real-tag"] }),
          ],
        },
      )
      expect(JSON.parse(result)).toEqual(["real-tag"])
      const child = (yield* h.llm.requests()).filter((request) => request.model.id === "reviewer")
      expect(child).toHaveLength(2)
      expect(messageTexts(child[1]!)).toContain("You ended without calling structured_output")
    }),
  )

  e2e.live("runs prompt-JSON and conversational repair without structured_output for tools: false models", () =>
    Effect.gen(function* () {
      const h = yield* harness({ "no-tools-agent": { tools: false } })
      const result = yield* h.run(
        `return await agent("Extract status", { agent: "reviewer", model: "test/no-tools-agent", schema: { type: "object", properties: { status: { enum: ["ok", "fail"] }, count: { type: "integer" } }, required: ["status", "count"], additionalProperties: false } })`,
        {
          "no-tools-agent": [
            TestLLM.text('{"status": "maybe", "count": "two"}', "bad-1"),
            TestLLM.text('```json\n{"status": "ok", "count": 2}\n```', "good-2"),
          ],
        },
      )
      expect(JSON.parse(result)).toEqual({ status: "ok", count: 2 })
      const child = (yield* h.llm.requests()).filter((request) => request.model.id === "no-tools-agent")
      expect(child).toHaveLength(2)
      // No tools (including structured_output) are exposed on the wire to a tools: false model.
      expect(child[0]?.tools).toEqual([])
      expect(child[1]?.tools).toEqual([])
      expect(messageTexts(child[0]!)).not.toContain("structured_output")
      expect(messageTexts(child[0]!)).toContain('"enum":["ok","fail"]')
      // Conversational repair on the same child session includes the prior bad answer and exact schema errors.
      expect(messageTexts(child[1]!)).toContain('{"status": "maybe", "count": "two"}')
      expect(messageTexts(child[1]!)).toContain("status")
      expect(messageTexts(child[1]!)).toContain("count")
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

  e2e.live("sends prior bad output as an assistant turn during conversational repair", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const result = yield* h.run(
        `return await llm("Pick level", { schema: { type: "object", properties: { level: { enum: ["low", "high"] } }, required: ["level"], additionalProperties: false } })`,
        {
          build: [
            TestLLM.toolCall("call-bad", "respond", { level: "medium" }),
            TestLLM.toolCall("call-good", "respond", { level: "high" }),
          ],
        },
      )
      expect(JSON.parse(result)).toEqual({ level: "high" })
      const calls = (yield* h.llm.requests()).filter((request) => toolNames(request).includes("respond"))
      expect(calls).toHaveLength(2)
      expect(calls[1]?.messages.map((message) => message.role)).toEqual(["user", "assistant", "user"])
      expect(messageTexts(calls[1]!)).toContain('{"level":"medium"}')
    }),
  )

  e2e.live("uses prompt-JSON with unwrapped schema and conversational repair for tools: false models", () =>
    Effect.gen(function* () {
      const h = yield* harness({ "no-tools-llm": { tools: false } })
      const result = yield* h.run(
        `return await llm("Return 2 tags", { model: "test/no-tools-llm", schema: { type: "array", items: { type: "string" } } })`,
        {
          "no-tools-llm": [
            TestLLM.text("not valid json at all", "bad-1"),
            TestLLM.text("[1, 2]", "bad-2"),
            TestLLM.text('["a", "b"]', "good-3"),
          ],
        },
      )
      expect(JSON.parse(result)).toEqual(["a", "b"])
      const calls = (yield* h.llm.requests()).filter((request) => request.model.id === "no-tools-llm")
      expect(calls).toHaveLength(3)
      for (const call of calls) {
        expect(call.tools).toEqual([])
        expect(call.toolChoice).toBeUndefined()
      }
      const systemText = calls[0]?.system.map((part) => part.text).join("\n") ?? ""
      expect(systemText).toContain('{"type":"array","items":{"type":"string"}}')
      expect(systemText).not.toContain('"value"')
      expect(calls[1]?.messages.map((message) => message.role)).toEqual(["user", "assistant", "user"])
      expect(text(calls[1]!)).toContain("not valid json at all")
      expect(calls[2]?.messages.map((message) => message.role)).toEqual([
        "user",
        "assistant",
        "user",
        "assistant",
        "user",
      ])
      expect(text(calls[2]!)).toContain("[1, 2]")
    }),
  )

  e2e.live("latches toolChoice auto per Location after a provider rejects named tool_choice", () =>
    Effect.gen(function* () {
      const h = yield* harness({ "auto-only-llm": { tools: true } })
      const result = yield* h.run(
        [
          'const schema = { type: "object", properties: { ok: { type: "boolean" } }, required: ["ok"] }',
          'const first = await llm("First check", { model: "test/auto-only-llm", schema })',
          'const second = await llm("Second check", { model: "test/auto-only-llm", schema })',
          "return [first, second]",
        ].join("\n"),
        {
          "auto-only-llm": [
            TestLLM.failAfter(
              new AIError({
                reason: new InvalidRequestError({ message: "Only tool_choice: auto is supported by this gateway" }),
              }),
            ),
            TestLLM.toolCall("call-auto-1", "respond", { ok: true }),
            TestLLM.toolCall("call-auto-2", "respond", { ok: false }),
          ],
        },
      )
      expect(JSON.parse(result)).toEqual([{ ok: true }, { ok: false }])
      const calls = (yield* h.llm.requests()).filter((request) => request.model.id === "auto-only-llm")
      // 1st call: named tool_choice (400) + auto retry; 2nd call: straight to auto (latched for this Location).
      expect(calls).toHaveLength(3)
      expect(calls[0]?.toolChoice).toEqual({ type: "tool", name: "respond" })
      expect(calls[1]?.toolChoice).toEqual({ type: "auto" })
      expect(calls[1]?.system.map((part) => part.text).join("\n")).toContain("respond")
      expect(calls[2]?.toolChoice).toEqual({ type: "auto" })
      expect(calls[2]?.system.map((part) => part.text).join("\n")).toContain("respond")
    }),
  )

  e2e.live("accepts valid JSON text when a tool-capable model ignores the respond tool", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const result = yield* h.run(
        `return await llm("Classify", { schema: { type: "object", properties: { kind: { enum: ["bug", "docs"] } }, required: ["kind"], additionalProperties: false } })`,
        {
          build: [TestLLM.text('Sure: {"kind": "docs"}', "text-only")],
        },
      )
      expect(JSON.parse(result)).toEqual({ kind: "docs" })
      const calls = (yield* h.llm.requests()).filter((request) => toolNames(request).includes("respond"))
      expect(calls).toHaveLength(1)
    }),
  )

  e2e.live("auto-downgrades and latches prompt-JSON per Location when a gateway rejects tools as unsupported", () =>
    Effect.gen(function* () {
      const h = yield* harness({ "lying-gateway-llm": { tools: true } })
      const result = yield* h.run(
        [
          'const schema = { type: "object", properties: { n: { type: "integer" } }, required: ["n"], additionalProperties: false }',
          'const first = await llm("First", { model: "test/lying-gateway-llm", schema })',
          'const second = await llm("Second", { model: "test/lying-gateway-llm", schema })',
          "return [first, second]",
        ].join("\n"),
        {
          "lying-gateway-llm": [
            TestLLM.failAfter(
              new AIError({
                reason: new InvalidRequestError({ message: "This model does not support tools" }),
              }),
            ),
            TestLLM.text('{"n": 1}', "downgraded-1"),
            TestLLM.text('{"n": 2}', "latched-2"),
          ],
        },
      )
      expect(JSON.parse(result)).toEqual([{ n: 1 }, { n: 2 }])
      const calls = (yield* h.llm.requests()).filter((request) => request.model.id === "lying-gateway-llm")
      // 1st call: initial tool request (400) + downgraded prompt-JSON retry; 2nd call: straight to prompt-JSON (latched).
      expect(calls).toHaveLength(3)
      expect(toolNames(calls[0]!)).toEqual(["respond"])
      expect(calls[1]?.tools).toEqual([])
      expect(calls[1]?.toolChoice).toBeUndefined()
      expect(calls[2]?.tools).toEqual([])
      expect(calls[2]?.toolChoice).toBeUndefined()
    }),
  )

  e2e.live("falls back to prompt-JSON once without latching when a provider rejects a tool schema", () =>
    Effect.gen(function* () {
      const h = yield* harness({ "schema-picky-llm": { tools: true } })
      const result = yield* h.run(
        [
          'const schema = { type: "object", properties: { n: { type: "integer" } }, required: ["n"], additionalProperties: false }',
          'const first = await llm("First", { model: "test/schema-picky-llm", schema })',
          'const second = await llm("Second", { model: "test/schema-picky-llm", schema })',
          'const third = await llm("Third", { model: "test/schema-picky-llm", schema })',
          "return [first, second, third]",
        ].join("\n"),
        {
          "schema-picky-llm": [
            TestLLM.failAfter(
              new AIError({
                reason: new InvalidRequestError({
                  message: "tools[0].function.parameters: unsupported keyword 'patternProperties'",
                }),
              }),
            ),
            TestLLM.text('{"n": 1}', "fallback-1"),
            TestLLM.failAfter(
              new AIError({
                reason: new InvalidRequestError({
                  message: "'strict' is not supported with this model for function tools",
                }),
              }),
            ),
            TestLLM.text('{"n": 2}', "fallback-2"),
            TestLLM.toolCall("call-3", "respond", { n: 3 }),
          ],
        },
      )
      expect(JSON.parse(result)).toEqual([{ n: 1 }, { n: 2 }, { n: 3 }])
      const calls = (yield* h.llm.requests()).filter((request) => request.model.id === "schema-picky-llm")
      expect(calls).toHaveLength(5)
      expect(toolNames(calls[0]!)).toEqual(["respond"])
      expect(calls[1]?.tools).toEqual([])
      // Not latched: subsequent calls still offer the output tool.
      expect(toolNames(calls[2]!)).toEqual(["respond"])
      expect(calls[3]?.tools).toEqual([])
      expect(toolNames(calls[4]!)).toEqual(["respond"])
    }),
  )
})
