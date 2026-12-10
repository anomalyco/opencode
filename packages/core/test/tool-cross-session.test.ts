import { describe, expect } from "bun:test"
import { Agent } from "@opencode/core/agent"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { FileMutation } from "@opencode/core/file-mutation"
import { FileWrite } from "@opencode/core/file-write"
import { Flag } from "@opencode/core/flag"
import { Formatter } from "@opencode/core/formatter"
import { InstructionBuiltIns } from "@opencode/core/instructions/builtins"
import { InstructionDiscovery } from "@opencode/core/instruction-discovery"
import { Instructions } from "@opencode/core/instructions/index"
import { Location } from "@opencode/core/location"
import { Mcp } from "@opencode/core/mcp/index"
import { Plugin } from "@opencode/core/plugin"
import { PluginHost } from "@opencode/core/plugin/host"
import { ReferenceInstructions } from "@opencode/core/reference/instructions"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionContext } from "@opencode/core/session/context"
import { SessionExecution } from "@opencode/core/session/execution"
import { SessionInbox } from "@opencode/core/session/inbox"
import { SkillInstructions } from "@opencode/core/skill/instructions"
import { CrossSessionTools } from "@opencode/core/tool/plugin/cross-session"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Effect, Layer } from "effect"
import fs from "fs"
import os from "os"
import path from "path"
import { testEffect } from "./lib/effect"
import { codeModeListings, toolIdentity } from "./lib/tool"
import { makePluginTestLayer } from "./plugin/fixture"

const emptyInstructions = () => Effect.succeed(Instructions.empty)
// Prompts need the session's directory to exist.
const ref = Location.Ref.make({
  directory: AbsolutePath.make(fs.mkdtempSync(path.join(os.tmpdir(), "cross-session-"))),
})

const it = testEffect(
  Layer.mergeAll(
    makePluginTestLayer(undefined, undefined, [SessionExecution.node.replace(SessionExecution.noopLayer)]),
    AppNodeBuilder.build(LayerNode.group([SessionContext.node, FileMutation.node, FileWrite.node, Formatter.node]), [
      Location.node.replace(Location.boundNode({ directory: ref.directory })),
      SessionExecution.node.replace(SessionExecution.noopLayer),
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
  ).pipe(Layer.provide(Layer.succeed(Flag.Overrides, "session_tools"))),
)

const setup = Effect.gen(function* () {
  const agents = yield* Agent.Service
  const sessions = yield* Session.Service
  const context = yield* SessionContext.Service
  yield* CrossSessionTools.Plugin.effect(yield* PluginHost.make(yield* Plugin.Service, "test"))
  yield* agents.transform((editor) => editor.update(Agent.defaultID, (agent) => void (agent.mode = "primary")))
  const root = () => sessions.create({ location: ref })
  const child = (parentID: Session.ID) => sessions.create({ parentID })
  const paths = (sessionID: Session.ID) =>
    context
      .select(sessionID)
      .pipe(Effect.map((selected) => codeModeListings(selected.tools.codeModeCatalog!).map((entry) => entry.path)))
  // Runs a Code Mode call from `sessionID` and returns its result, or the error message it threw.
  const run = (sessionID: Session.ID, code: string) =>
    Effect.gen(function* () {
      const selected = yield* context.select(sessionID)
      const result = yield* selected.tools.execute({
        sessionID,
        ...toolIdentity,
        call: {
          type: "tool-call",
          id: "call-cross-session",
          name: "execute",
          input: { code: `try { return await ${code} } catch (error) { return error.message }` },
        },
      })
      return result.content?.map((part) => (part.type === "text" ? part.text : "")).join("") ?? ""
    })
  return { sessions, root, child, paths, run }
})

describe("cross-session tools", () => {
  it.effect("only offer session.create to sessions that may start subagents, for agents that run top-level", () =>
    Effect.gen(function* () {
      const { root, child, paths, run } = yield* setup
      const parent = yield* root()
      const subagent = yield* child(parent.id)
      expect(yield* paths(parent.id)).toContain("opencode.session.create")
      expect(yield* paths(subagent.id)).not.toContain("opencode.session.create")
      expect(yield* run(parent.id, `tools.opencode.session.create({ agent: "compaction" })`)).toContain(
        "Agent compaction can't run a top-level session.",
      )
    }),
  )

  it.effect("refuse to prompt the caller, a subagent, or the session that started the caller", () =>
    Effect.gen(function* () {
      const { root, child, run } = yield* setup
      const parent = yield* root()
      const subagent = yield* child(parent.id)
      const prompt = (from: Session.ID, to: Session.ID) =>
        run(from, `tools.opencode.session.prompt({ sessionID: "${to}", text: "hi" })`)
      expect(yield* prompt(parent.id, parent.id)).toContain("A session can't prompt itself.")
      expect(yield* prompt(parent.id, subagent.id)).toContain(`Session ${subagent.id} is a subagent.`)
      expect(yield* prompt(subagent.id, parent.id)).toContain(`Session ${parent.id} started this session.`)
    }),
  )

  it.effect("records the calling session as the prompt's origin and returns a receipt", () =>
    Effect.gen(function* () {
      const { root, run } = yield* setup
      const db = (yield* Database.Service).db
      const sender = yield* root()
      const target = yield* root()
      const receipt = JSON.parse(
        yield* run(sender.id, `tools.opencode.session.prompt({ sessionID: "${target.id}", text: "hi", queue: true })`),
      )
      expect(receipt).toMatchObject({ sessionID: target.id, delivery: "queue" })
      expect(yield* SessionInbox.list(db, target.id)).toMatchObject([
        { id: receipt.messageID, payload: { metadata: { [CrossSessionTools.originKey]: { sessionID: sender.id } } } },
      ])
    }),
  )
})
