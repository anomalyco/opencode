import { describe, expect } from "bun:test"
import { Agent } from "@opencode/core/agent"
import { CodeModeApi } from "@opencode/core/codemode/api"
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
import { Permission } from "@opencode/core/permission"
import { Project } from "@opencode/core/project"
import { Tool } from "@opencode/core/tool"
import { Provider } from "@opencode/core/provider"
import { ReferenceInstructions } from "@opencode/core/reference/instructions"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionContext } from "@opencode/core/session/context"
import { SkillInstructions } from "@opencode/core/skill/instructions"
import { Workspace } from "@opencode/core/workspace"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Effect, Layer } from "effect"
import { testEffect } from "./lib/effect"
import { toolIdentity } from "./lib/tool"
import { PluginTestLayer } from "./plugin/fixture"

const workspaceID = Workspace.ID.make("wrk_codemode_api")
const directory = AbsolutePath.make("/workspace")
const project = { id: Project.ID.global, directory, canonical: directory }
const emptyInstructions = () => Effect.succeed(Instructions.empty)

/** What a real server's CodeModeApi returns; the sandbox must never reach it. */
const api = Layer.succeed(CodeModeApi.Service, {
  fetch: () => Effect.succeed(new Response("api-ok")),
})

const makeLayer = (sandbox: boolean, apiLayer = api) =>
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
      CodeModeApi.node.replace(apiLayer),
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
const localUnavailable = testEffect(makeLayer(false, Layer.succeed(CodeModeApi.Service, CodeModeApi.unavailable)))
const sandbox = testEffect(makeLayer(true))

const select = (ref: Location.Ref, permissions?: Permission.Ruleset) =>
  Effect.gen(function* () {
    const agents = yield* Agent.Service
    const sessions = yield* Session.Service
    const context = yield* SessionContext.Service
    yield* agents.transform((editor) => editor.update(Agent.defaultID, (agent) => void (agent.mode = "primary")))
    const session = yield* sessions.create({
      location: ref,
      model: Model.Ref.make({ providerID: Provider.ID.make("openai"), id: Model.ID.make("gpt-5") }),
      ...(permissions ? { permissions } : {}),
    })
    return { session, selected: yield* context.select(session.id) }
  })

/** Selects a session in the layer's Location and runs one Code Mode program through its tool snapshot. */
const run = (ref: Location.Ref, code: string, permissions?: Permission.Ruleset) =>
  Effect.gen(function* () {
    const { session, selected } = yield* select(ref, permissions)
    const result = yield* selected.tools.execute({
      sessionID: session.id,
      agent: toolIdentity.agent,
      messageID: toolIdentity.messageID,
      call: { type: "tool-call", id: "call-codemode-api", name: "execute", input: { code } },
    })
    return result.content?.map((part) => (part.type === "text" ? part.text : "")).join("")
  })

const registerOpencodeNamespace = Effect.gen(function* () {
  const tools = yield* Tool.Service
  yield* tools.transform((editor) => {
    editor.namespace({ name: "opencode", description: "Tools for managing OpenCode itself." })
    editor.add({
      name: "ping",
      description: "Ping.",
      input: {},
      options: { namespace: "opencode", codemode: true },
      execute: () => Effect.succeed({ output: undefined, content: "pong" }),
    })
  })
})

const namespaceText = (catalog: Tool.Snapshot["codeModeCatalog"]) =>
  catalog?.tools.find((entry) => entry.type === "namespace" && entry.name === "opencode")?.description

const localRef = Location.Ref.make({ directory: AbsolutePath.make("/project") })
const sandboxRef = Location.Ref.make({ directory, workspaceID })

describe("SessionContext Code Mode API", () => {
  local.effect("reaches the server's API through opencode:// fetch on the local environment", () =>
    Effect.gen(function* () {
      expect(yield* run(localRef, 'return await (await fetch("opencode:///api/info")).text()')).toBe("api-ok")
    }),
  )

  local.effect("shows the opencode:// namespace hint only when opencode_api and execute are not denied", () =>
    Effect.gen(function* () {
      yield* registerOpencodeNamespace
      const allowed = yield* select(localRef, [{ action: "*", resource: "*", effect: "allow" }])
      const denied = yield* select(localRef, [
        { action: "*", resource: "*", effect: "allow" },
        { action: "opencode_api", resource: "*", effect: "deny" },
      ])
      const noExecute = yield* select(localRef, [
        { action: "*", resource: "*", effect: "allow" },
        { action: "execute", resource: "*", effect: "deny" },
      ])
      expect(namespaceText(allowed.selected.tools.codeModeCatalog)).toContain('fetch("opencode:///api/...")')
      expect(namespaceText(denied.selected.tools.codeModeCatalog)).toBeDefined()
      expect(namespaceText(denied.selected.tools.codeModeCatalog)).not.toContain("opencode://")
      expect(noExecute.selected.tools.codeModeCatalog).toBeUndefined()
    }),
  )

  localUnavailable.effect("omits the opencode:// namespace hint when CodeModeApi is unavailable", () =>
    Effect.gen(function* () {
      yield* registerOpencodeNamespace
      const { selected } = yield* select(localRef, [{ action: "*", resource: "*", effect: "allow" }])
      expect(namespaceText(selected.tools.codeModeCatalog)).toBeDefined()
      expect(namespaceText(selected.tools.codeModeCatalog)).not.toContain("opencode://")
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
