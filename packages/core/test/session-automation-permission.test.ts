import { describe, expect } from "bun:test"
import path from "node:path"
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
import { FSUtil } from "@opencode/util/fs-util"
import { Image } from "@opencode/core/image"
import { InstructionDiscovery } from "@opencode/core/instruction-discovery"
import { Job } from "@opencode/core/job"
import { KV } from "@opencode/core/kv"
import { Location } from "@opencode/core/location"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { Model } from "@opencode/core/model"
import { Permission } from "@opencode/core/permission"
import { Plugin } from "@opencode/core/plugin"
import { PluginSupervisor } from "@opencode/core/plugin/supervisor"
import { Provider } from "@opencode/core/provider"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionExecution } from "@opencode/core/session/execution"
import { SessionInstructions } from "@opencode/core/session/instructions"
import { SessionRunnerModel } from "@opencode/core/session/runner/model"
import { SessionStore } from "@opencode/core/session/store"
import { Skill } from "@opencode/core/skill"
import { Tool } from "@opencode/core/tool"
import { ReadTool } from "@opencode/core/tool/plugin/read"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { Context, Effect, Layer } from "effect"
import { tempGlobalLayer } from "./fixture/global"
import { offlineModels } from "./fixture/models"
import { tmpdirScoped } from "./fixture/tmpdir"
import { testEffect } from "./lib/effect"
import { eventually } from "./lib/eventually"
import { registerToolPlugin } from "./lib/tool"
import { languageModel } from "../../ai/test/lib/model"

const e2e = testEffect(Layer.empty)

const pluginSupervisor = makeLocationNode({
  name: "test/session-automation-permission-plugins",
  layer: Layer.effectDiscard(
    Effect.gen(function* () {
      const agents = yield* Agent.Service
      yield* agents.transform((editor) => {
        editor.update(Agent.ID.make("build"), (agent) => {
          agent.permissions = [
            { action: "read", resource: "*", effect: "allow" },
            { action: "read", resource: "*.env", effect: "ask" },
            { action: "read", resource: "*deny.txt", effect: "deny" },
          ]
        })
      })
      yield* registerToolPlugin(ReadTool.Plugin)
    }),
  ),
  deps: [
    Agent.node,
    Config.node,
    Environment.node,
    FileAccess.node,
    Flag.node,
    FSUtil.node,
    Image.node,
    InstructionDiscovery.node,
    Location.node,
    Permission.node,
    SessionInstructions.node,
    Skill.node,
    Tool.node,
  ],
})

const nodes = LayerNode.group([
  Database.node,
  Bus.node,
  Job.node,
  Session.node,
  SessionExecution.node,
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
  yield* Effect.promise(() =>
    Promise.all([
      Bun.write(path.join(dir.path, "allow.txt"), "allowed-body"),
      Bun.write(path.join(dir.path, ".env"), "SECRET=1"),
      Bun.write(path.join(dir.path, "deny.txt"), "denied-body"),
    ]),
  )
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
  const session = yield* sessions.create({
    location,
    model: Model.Ref.make({ id: Model.ID.make("build"), providerID: Provider.ID.make("test") }),
  })
  return {
    sessions,
    session,
    services,
    llm: Context.get(llmContext, TestLLM.Test),
  }
})

type Harness = Effect.Success<ReturnType<typeof harness>>

const listPending = (h: Harness) =>
  Permission.Service.use((permission) => permission.forSession(h.session.id)).pipe(Effect.provide(h.services))

const waitPending = (h: Harness) => eventually(listPending(h), (requests) => requests.length > 0)

const approveOnce = (h: Harness, requestID: Permission.ID) =>
  Permission.Service.use((permission) => permission.reply({ requestID, reply: "once" })).pipe(
    Effect.provide(h.services),
  )

const automationPrompt = (h: Harness, text = "Scheduled check") =>
  h.sessions.synthetic({
    sessionID: h.session.id,
    text,
    delivery: "steer",
    metadata: { source: "automation", automation: { id: "auto_1", name: "check", run: 1 } },
  })

describe("automation prompt permissions", () => {
  e2e.live("auto-denies ask rules without prompting while preserving allow and deny", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      yield* h.llm.push(
        TestLLM.toolCall("c-allow", "read", { path: "allow.txt" }),
        TestLLM.toolCall("c-deny", "read", { path: "deny.txt" }),
        TestLLM.toolCall("c-ask", "read", { path: ".env" }),
        TestLLM.text("done", "answer"),
      )
      yield* automationPrompt(h)
      yield* h.sessions.wait(h.session.id)

      expect(yield* listPending(h)).toEqual([])
      const requests = yield* h.llm.requests()
      expect(requests).toHaveLength(4)
      expect(JSON.stringify(requests[1].messages.at(-1))).toContain("allowed-body")
      const denied = JSON.stringify(requests[2].messages.at(-1))
      expect(denied).not.toContain("denied-body")
      expect(denied).toContain("Permission")
      const asked = JSON.stringify(requests[3].messages.at(-1))
      expect(asked).not.toContain("SECRET=1")
      expect(asked).toContain("nobody is present")
    }),
  )

  e2e.live("auto-denies ask rules inside full_codemode execute jobs", () =>
    Effect.gen(function* () {
      const h = yield* harness(true)
      yield* h.llm.push(
        TestLLM.toolCall("c-exec", "execute", { code: 'return await tools.read({ path: ".env" })' }),
        TestLLM.text("done", "answer"),
      )
      yield* automationPrompt(h)
      yield* h.sessions.wait(h.session.id)

      expect(yield* listPending(h)).toEqual([])
      const requests = yield* h.llm.requests()
      expect(requests).toHaveLength(2)
      const result = JSON.stringify(requests[1].messages.at(-1))
      expect(result).not.toContain("SECRET=1")
      expect(result).toContain("nobody is present")
    }),
  )

  e2e.live("auto-denies after a completed user turn, then asks again on a subsequent user message", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      yield* h.llm.push(
        TestLLM.text("hi", "a0"),
        TestLLM.toolCall("c-auto", "read", { path: ".env" }),
        TestLLM.text("auto done", "a1"),
        TestLLM.toolCall("c-user", "read", { path: ".env" }),
        TestLLM.text("user done", "a2"),
      )
      yield* h.sessions.prompt({ sessionID: h.session.id, text: "Hello" })
      yield* h.sessions.wait(h.session.id)

      yield* automationPrompt(h)
      yield* h.sessions.wait(h.session.id)
      expect(yield* listPending(h)).toEqual([])

      yield* h.sessions.prompt({ sessionID: h.session.id, text: "Read it now" })
      const [request] = yield* waitPending(h)
      yield* approveOnce(h, request!.id)
      yield* h.sessions.wait(h.session.id)

      const requests = yield* h.llm.requests()
      expect(JSON.stringify(requests[2].messages.at(-1))).toContain("nobody is present")
      expect(JSON.stringify(requests[4].messages.at(-1))).toContain("SECRET=1")
    }),
  )

  e2e.live("asks interactively when a user steers mid-automation-turn", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      const gate = yield* h.llm.gate()
      yield* h.llm.push(
        TestLLM.toolCall("c-allow", "read", { path: "allow.txt" }),
        TestLLM.toolCall("c-ask", "read", { path: ".env" }),
        TestLLM.text("done", "answer"),
      )
      yield* automationPrompt(h)
      yield* gate.started
      yield* h.sessions.prompt({ sessionID: h.session.id, text: "Also read .env" })
      yield* gate.release

      const [request] = yield* waitPending(h)
      yield* approveOnce(h, request!.id)
      yield* h.sessions.wait(h.session.id)

      const requests = yield* h.llm.requests()
      expect(JSON.stringify(requests[2].messages.at(-1))).toContain("SECRET=1")
    }),
  )

  e2e.live("asks interactively when a user message and automation prompt share a batch", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      yield* h.llm.push(TestLLM.toolCall("c-ask", "read", { path: ".env" }), TestLLM.text("done", "answer"))
      yield* h.sessions.prompt({ sessionID: h.session.id, text: "Read .env", resume: false })
      yield* automationPrompt(h)

      const [request] = yield* waitPending(h)
      yield* approveOnce(h, request!.id)
      yield* h.sessions.wait(h.session.id)

      const requests = yield* h.llm.requests()
      expect(JSON.stringify(requests[1].messages.at(-1))).toContain("SECRET=1")
    }),
  )

  e2e.live("asks interactively for unrelated synthetic messages, including after an automation turn", () =>
    Effect.gen(function* () {
      const h = yield* harness()
      yield* h.llm.push(
        TestLLM.toolCall("c-bg-1", "read", { path: ".env" }),
        TestLLM.text("bg1 done", "a1"),
        TestLLM.text("auto done", "a2"),
        TestLLM.toolCall("c-bg-2", "read", { path: ".env" }),
        TestLLM.text("bg2 done", "a3"),
      )

      yield* h.sessions.synthetic({
        sessionID: h.session.id,
        text: '<background-result kind="codemode" id="cm_1" state="completed">ok</background-result>',
        metadata: { source: "codemode", jobID: "cm_1", state: "completed" },
      })
      const [first] = yield* waitPending(h)
      yield* approveOnce(h, first!.id)
      yield* h.sessions.wait(h.session.id)

      yield* automationPrompt(h)
      yield* h.sessions.wait(h.session.id)

      yield* h.sessions.synthetic({
        sessionID: h.session.id,
        text: '<background-result kind="codemode" id="cm_2" state="completed">ok</background-result>',
        metadata: { source: "codemode", jobID: "cm_2", state: "completed" },
      })
      const [second] = yield* waitPending(h)
      yield* approveOnce(h, second!.id)
      yield* h.sessions.wait(h.session.id)
    }),
  )
})
