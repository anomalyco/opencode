import { describe, expect } from "bun:test"
import { ChatCompletions } from "@opencode/ai/apis"
import { Money } from "@opencode/schema/money"
import { Agent } from "@opencode/core/agent"
import { CodeModeApi } from "@opencode/core/codemode/api"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Environment } from "@opencode/core/environment/index"
import { FileMutation } from "@opencode/core/file-mutation"
import { FileWrite } from "@opencode/core/file-write"
import { Flag } from "@opencode/core/flag"
import { Formatter } from "@opencode/core/formatter"
import { InstructionBuiltIns } from "@opencode/core/instructions/builtins"
import { InstructionDiscovery } from "@opencode/core/instruction-discovery"
import { Instructions } from "@opencode/core/instructions/index"
import { Location } from "@opencode/core/location"
import { Mcp } from "@opencode/core/mcp/index"
import { Model } from "@opencode/core/model"
import { Project } from "@opencode/core/project"
import { Provider } from "@opencode/core/provider"
import { ReferenceInstructions } from "@opencode/core/reference/instructions"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionContext } from "@opencode/core/session/context"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionRunnerModel } from "@opencode/core/session/runner/model"
import { InstructionStateTable, SessionMessageTable } from "@opencode/core/session/sql"
import { languageModel } from "../../ai/test/lib/model"
import { SkillInstructions } from "@opencode/core/skill/instructions"
import { Workspace } from "@opencode/core/workspace"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Effect, Layer } from "effect"
import { testEffect } from "./lib/effect"
import { toolIdentity } from "./lib/tool"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { PluginTestLayer } from "./plugin/fixture"

const workspaceID = Workspace.ID.make("wrk_codemode_api")
const directory = AbsolutePath.make("/workspace")
const project = { id: Project.ID.global, directory, canonical: directory }
const emptyInstructions = () => Effect.succeed(Instructions.empty)

/** What a real server's CodeModeApi returns; the sandbox must never reach it. */
const api = Layer.succeed(CodeModeApi.Service, {
  fetch: () => Effect.succeed(new Response("api-ok")),
})

const testModel = languageModel({
  id: "context-model",
  provider: "test",
  api: ChatCompletions.with({ baseURL: "https://api.openai.com/v1", metadataKey: "openai" }),
})
const resolvedModel = SessionRunnerModel.resolved(testModel, {
  capabilities: { tools: true, input: ["text", "image"], output: ["text"] },
  cost: [
    {
      input: Money.USDPerMillionTokens.make(1),
      output: Money.USDPerMillionTokens.make(2),
      cache: { read: Money.USDPerMillionTokens.make(0.1), write: Money.USDPerMillionTokens.make(0.5) },
    },
  ],
  limit: { context: 200_000, output: 32_000 },
})
const runnerModel = Layer.mock(SessionRunnerModel.Service)({
  select: (session) => Effect.fail(new SessionRunnerModel.ModelNotSelectedError({ sessionID: session.id })),
  resolve: () => Effect.succeed(resolvedModel),
})

const makeLayer = (sandbox: boolean) =>
  Layer.mergeAll(
    PluginTestLayer,
    AppNodeBuilder.build(LayerNode.group([SessionContext.node, FileMutation.node, FileWrite.node, Formatter.node]), [
      Location.node.replace(
        sandbox
          ? Layer.succeed(Location.Service, Location.Service.of({ directory, workspaceID, project }))
          : Location.boundNode({ directory: AbsolutePath.make("/project") }),
      ),
      ...(sandbox
        ? [
            Environment.node.replace(
              Layer.succeed(Environment.Service, Environment.workspace(workspaceID, Environment.makeMemoryDriver())),
            ),
          ]
        : []),
      CodeModeApi.node.replace(api),
      SessionRunnerModel.node.replace(runnerModel),
      Flag.node.replace(Flag.testLayer([], { app: { channel: "local" } })),
      Mcp.node.replace(
        Layer.mock(Mcp.Service, {
          awaitStartup: () => Effect.void,
          instructions: () => Effect.succeed([]),
          tools: () => Effect.succeed([]),
        }),
      ),
      InstructionBuiltIns.node.replace(Layer.mock(InstructionBuiltIns.Service, { load: emptyInstructions })),
      InstructionDiscovery.node.replace(
        Layer.mock(InstructionDiscovery.Service, {
          project: true,
          global: true,
          claude: true,
          load: emptyInstructions,
        }),
      ),
      SkillInstructions.node.replace(Layer.mock(SkillInstructions.Service, { load: emptyInstructions })),
      ReferenceInstructions.node.replace(Layer.mock(ReferenceInstructions.Service, { load: emptyInstructions })),
    ]),
  )

const local = testEffect(makeLayer(false))
const sandbox = testEffect(makeLayer(true))

/** Selects a session in the layer's Location and runs one Code Mode program through its tool snapshot. */
const run = (ref: Location.Ref, code: string) =>
  Effect.gen(function* () {
    const agents = yield* Agent.Service
    const sessions = yield* Session.Service
    const context = yield* SessionContext.Service
    yield* agents.transform((editor) => editor.update(Agent.defaultID, (agent) => void (agent.mode = "primary")))
    const session = yield* sessions.create({
      location: ref,
      model: Model.Ref.make({ providerID: Provider.ID.make("openai"), id: Model.ID.make("gpt-5") }),
    })
    const selected = yield* context.select(session.id)
    const result = yield* selected.tools.execute({
      sessionID: session.id,
      agent: toolIdentity.agent,
      messageID: toolIdentity.messageID,
      call: { type: "tool-call", id: "call-codemode-api", name: "execute", input: { code } },
    })
    return result.content?.map((part) => (part.type === "text" ? part.text : "")).join("")
  })

const localRef = Location.Ref.make({ directory: AbsolutePath.make("/project") })
const sandboxRef = Location.Ref.make({ directory, workspaceID })

describe("SessionContext Code Mode API", () => {
  local.effect("reaches the server's API through opencode:// fetch on the local environment", () =>
    Effect.gen(function* () {
      expect(yield* run(localRef, 'return await (await fetch("opencode:///api/info")).text()')).toBe("api-ok")
    }),
  )

  sandbox.effect("makes CodeModeApi unavailable in a wrk_ workspace environment", () =>
    Effect.gen(function* () {
      expect(
        yield* run(sandboxRef, 'try { await fetch("opencode:///api/info") } catch (error) { return error.message }'),
      ).toContain("opencode:// URLs are unavailable in this environment.")
    }),
  )
})

describe("SessionContext context pruning", () => {
  const keep = [
    "user",
    "synthetic",
    "system",
    "skill",
    "shell",
    "compaction",
    "idle",
    "assistant.text",
    "assistant.tool:question",
    "assistant.tool:skill",
  ]

  local.effect("applies the plugin-supplied range and keep list, preserving skill tool output", () =>
    Effect.gen(function* () {
      const agents = yield* Agent.Service
      const sessions = yield* Session.Service
      const context = yield* SessionContext.Service
      const hooks = yield* PluginHooks.Service
      const { db } = yield* Database.Service
      yield* agents.transform((editor) => editor.update(Agent.defaultID, (agent) => void (agent.mode = "primary")))
      const modelRef = Model.Ref.make({ providerID: Provider.ID.make("test"), id: Model.ID.make("context-model") })
      const session = yield* sessions.create({
        location: localRef,
        model: modelRef,
      })
      yield* hooks.register("session", "context.prune", (event) =>
        Effect.sync(() => {
          const lastUser = [...event.messages].reverse().find((message) => message.type === "user")
          if (!lastUser) return
          event.spec = { startID: null, endID: lastUser.id, keep, prune: null }
        }),
      )
      yield* db
        .insert(InstructionStateTable)
        .values({
          session_id: session.id,
          epoch_start: 1,
          through_seq: 0,
          initial_values: {},
          current_values: {},
        })
        .run()
        .pipe(Effect.orDie)
      const t0 = 1_700_000_000_000
      const insert = (
        seq: number,
        id: string,
        type: (typeof SessionMessageTable.$inferInsert)["type"],
        data: unknown,
      ) =>
        db
          .insert(SessionMessageTable)
          .values({
            id: SessionMessage.ID.make(id),
            session_id: session.id,
            seq,
            type,
            data: data as (typeof SessionMessageTable.$inferInsert)["data"],
          })
          .run()
          .pipe(Effect.orDie)
      yield* insert(1, "msg_u1", "user", {
        text: "do it",
        files: [],
        agents: [],
        skills: [],
        time: { created: t0 },
      })
      yield* insert(2, "msg_a1", "assistant", {
        agent: Agent.defaultID,
        model: modelRef,
        finish: "tool-calls",
        tokens: { input: 100, output: 10, reasoning: 1, cache: { read: 0, write: 0 } },
        content: [
          { type: "reasoning", text: "SECRET_THINKING" },
          { type: "text", text: "intermediate narration" },
          {
            type: "tool",
            id: "call_1",
            name: "read",
            state: {
              status: "completed",
              input: { path: "a.ts" },
              content: [{ type: "text", text: "SECRET_TOOL_OUTPUT" }],
            },
            time: { created: t0 + 1, ran: t0 + 1, completed: t0 + 2 },
          },
          {
            type: "tool",
            id: "call_skill",
            name: "skill",
            state: {
              status: "completed",
              input: { id: "skill-a" },
              content: [{ type: "text", text: "SKILL_BODY" }],
            },
            time: { created: t0 + 1, ran: t0 + 1, completed: t0 + 2 },
          },
        ],
        time: { created: t0 + 1, completed: t0 + 2 },
      })
      yield* insert(3, "msg_a2", "assistant", {
        agent: Agent.defaultID,
        model: modelRef,
        finish: "stop",
        content: [{ type: "text", text: "Final answer." }],
        time: { created: t0 + 3, completed: t0 + 4 },
      })
      yield* insert(4, "msg_i1", "idle", { outcome: "succeeded", time: { created: t0 + 5 } })
      yield* insert(5, "msg_u2", "user", {
        text: "next",
        files: [],
        agents: [],
        skills: [],
        time: { created: t0 + 6 },
      })

      const selected = yield* context.select(session.id)
      const loaded = yield* context.load(selected)
      const assistant = loaded.messages.filter((message) => message.type === "assistant")
      expect(assistant).toHaveLength(2)
      expect(assistant[0]!.content.map((part) => part.type)).toEqual(["text", "tool"])
      expect(assistant[0]!.content.map((part) => (part.type === "tool" ? part.name : "text"))).toEqual([
        "text",
        "skill",
      ])
      expect(assistant[0]!.tokens).toBeUndefined()
      expect(assistant[1]!.content.filter((part) => part.type === "text").map((part) => part.text)).toEqual([
        "Final answer.",
      ])
      expect(loaded.messages.map((message) => message.type)).toEqual(["user", "assistant", "assistant", "idle", "user"])
    }),
  )

  local.effect("leaves context untouched without a pruning hook", () =>
    Effect.gen(function* () {
      const agents = yield* Agent.Service
      const sessions = yield* Session.Service
      const context = yield* SessionContext.Service
      yield* agents.transform((editor) => editor.update(Agent.defaultID, (agent) => void (agent.mode = "primary")))
      const modelRef = Model.Ref.make({ providerID: Provider.ID.make("test"), id: Model.ID.make("context-model") })
      const session = yield* sessions.create({ location: localRef, model: modelRef })
      const { db } = yield* Database.Service
      yield* db
        .insert(InstructionStateTable)
        .values({
          session_id: session.id,
          epoch_start: 1,
          through_seq: 0,
          initial_values: {},
          current_values: {},
        })
        .run()
        .pipe(Effect.orDie)
      const selected = yield* context.select(session.id)
      const loaded = yield* context.load(selected)
      expect(loaded.messages).toEqual([])
    }),
  )
})
