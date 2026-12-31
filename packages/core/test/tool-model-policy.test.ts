import { describe, expect, test } from "bun:test"
import { Agent } from "@opencode/core/agent"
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
import { Model } from "@opencode/core/model"
import { AgentPlugin } from "@opencode/core/plugin/agent"
import { Provider } from "@opencode/core/provider"
import { ReferenceInstructions } from "@opencode/core/reference/instructions"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionContext } from "@opencode/core/session/context"
import { SessionRunnerModel } from "@opencode/core/session/runner/model"
import { SkillInstructions } from "@opencode/core/skill/instructions"
import { Tool } from "@opencode/core/tool"
import { modelTools } from "@opencode/core/tool/model-policy"
import { EditTool } from "@opencode/core/tool/plugin/edit"
import { PatchTool } from "@opencode/core/tool/plugin/patch"
import { WriteTool } from "@opencode/core/tool/plugin/write"
import { WebSearch } from "@opencode/core/websearch"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Effect, Layer, Schema } from "effect"
import { testEffect } from "./lib/effect"
import { readInitial } from "./lib/instructions"
import { codeModeListings, registerToolPlugin, toolIdentity } from "./lib/tool"
import { PluginTestLayer } from "./plugin/fixture"
import { agentHost, host } from "./plugin/host"

const makeModel = (
  providerID: string,
  id: string,
  overrides: Partial<Pick<Model.Info, "modelID" | "family" | "canonical">> = {},
): Model.Info => ({
  ...Model.Info.default(Provider.ID.make(providerID), Model.ID.make(id)),
  ...overrides,
  package: Provider.aisdk("@ai-sdk/openai"),
})

const policy = (model: Model.Info | undefined, websearch = true, fullCodeMode = true) => {
  const result = modelTools({ model, websearch, fullCodeMode })
  return { direct: [...result.direct].sort(), hidden: [...result.hidden].sort() }
}

describe("modelTools", () => {
  test("offers handoff only in a /btw side thread", () => {
    expect(modelTools({ websearch: true, fullCodeMode: false }).hidden.has("handoff")).toBe(true)
    expect(modelTools({ websearch: true, fullCodeMode: false, side: true }).hidden.has("handoff")).toBe(false)
  })

  test("gives GPT-5+ patch and leaves file tools, shell, and websearch in Code Mode when fullCodeMode is on", () => {
    for (const model of [makeModel("openai", "gpt-5"), makeModel("azure", "dep", { modelID: Model.ID.make("gpt-6") })])
      expect(policy(model)).toEqual({
        direct: [],
        hidden: ["edit", "glob", "grep", "handoff", "write"],
      })
  })

  test("keeps edit and write instead of patch for gpt-4 and gpt-oss models", () => {
    for (const model of [
      makeModel("openai", "gpt-4.1"),
      makeModel("openrouter", "openai/gpt-oss-120b"),
      makeModel("azure", "gpt-dep", { modelID: Model.ID.make("gpt-4o") }),
    ])
      expect(policy(model)).toEqual({
        direct: [],
        hidden: ["glob", "grep", "handoff", "patch"],
      })
  })

  test("leaves built-ins in Code Mode for all models when fullCodeMode is on", () => {
    for (const model of [
      makeModel("anthropic", "custom-sonnet"),
      makeModel("claude-agent", "opus"),
      makeModel("deepseek", "deepseek-reasoner"),
      makeModel("zhipu", "glm-5.3"),
      makeModel("google", "gemini-4-neon"),
    ])
      expect(policy(model)).toEqual({
        direct: [],
        hidden: ["glob", "grep", "handoff", "patch"],
      })
  })

  test("keeps built-ins direct and cancel visible when fullCodeMode is off", () => {
    const direct = ["edit", "patch", "read", "shell", "websearch", "write"]
    expect(policy(makeModel("openai", "gpt-5"), true, false)).toEqual({
      direct,
      hidden: ["edit", "handoff", "write"],
    })
    expect(policy(makeModel("claude-agent", "opus"), false, false)).toEqual({
      direct,
      hidden: ["handoff", "patch", "websearch"],
    })
  })

  test("handles absent models when fullCodeMode is on, hiding websearch when unavailable", () => {
    expect(policy(undefined, true, true)).toEqual({
      direct: [],
      hidden: ["glob", "grep", "handoff"],
    })
    expect(policy(undefined, false, true)).toEqual({
      direct: [],
      hidden: ["glob", "grep", "handoff", "websearch"],
    })
  })
})

const emptyInstructions = () => Effect.succeed(Instructions.empty)
const makeContextLayer = (overrides: string | undefined) =>
  Layer.mergeAll(
    PluginTestLayer,
    AppNodeBuilder.build(LayerNode.group([SessionContext.node, FileMutation.node, FileWrite.node, Formatter.node]), [
      Location.node.replace(Location.boundNode({ directory: AbsolutePath.make("/project") })),
      Mcp.node.replace(
        Layer.mock(Mcp.Service, {
          awaitStartup: () => Effect.void,
          instructions: () => Effect.succeed([{ server: Mcp.ServerName.make("alpha"), instructions: "Alpha docs" }]),
          tools: () =>
            Effect.succeed([{ server: Mcp.ServerName.make("alpha"), name: "search", inputSchema: { type: "object" } }]),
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
  ).pipe(Layer.provide(Layer.succeed(Flag.Overrides, overrides)))

const setupContext = Effect.gen(function* () {
  const agents = yield* Agent.Service
  const providers = yield* Provider.Service
  const models = yield* Model.Service
  const registry = yield* Tool.Service
  const websearch = yield* WebSearch.Service
  const sessions = yield* Session.Service
  const context = yield* SessionContext.Service

  yield* Effect.all([
    registerToolPlugin(EditTool.Plugin),
    registerToolPlugin(WriteTool.Plugin),
    registerToolPlugin(PatchTool.Plugin),
  ])
  yield* agents.transform((editor) =>
    editor.update(Agent.defaultID, (agent) => {
      agent.mode = "primary"
    }),
  )
  yield* providers.transform((editor) => {
    for (const id of ["openai", "anthropic", "deepseek"])
      editor.update(Provider.ID.make(id), (provider) => {
        provider.activation = "enabled"
      })
  })
  yield* models.transform((editor) => {
    for (const [provider, id] of [
      ["openai", "gpt-5"],
      ["anthropic", "claude-sonnet-4-5"],
      ["deepseek", "deepseek-reasoner"],
    ] as const)
      editor.update(Provider.ID.make(provider), Model.ID.make(id), (model) => {
        model.package = Provider.aisdk("@ai-sdk/openai")
      })
  })
  yield* websearch.transform((editor) =>
    editor.add({ id: WebSearch.ID.make("exa"), name: "Exa", execute: () => Effect.succeed([]) }),
  )
  yield* registry.transform((editor) => {
    for (const name of ["read", "glob", "grep", "websearch", "shell"]) {
      const variant = name === "read" || name === "shell"
      editor.add({
        name,
        description: `Direct ${name}`,
        input: Schema.Struct({}),
        output: Schema.String,
        options: variant
          ? { codemode: { pinned: true, description: `Code Mode ${name}` } }
          : name === "websearch"
            ? { codemode: { pinned: true, idempotent: true } }
            : { codemode: false },
        execute: () => Effect.succeed({ output: name }),
      })
    }
    editor.add({
      name: "session_move",
      description: "Move session",
      input: Schema.Struct({}),
      output: Schema.String,
      options: { namespace: "opencode", codemode: { pinned: true } },
      execute: () => Effect.succeed({ output: "moved" }),
    })
  })

  const select = (providerID: string, id: string, permissions?: Session.Info["permissions"]) =>
    sessions
      .create({
        location: Location.Ref.make({ directory: AbsolutePath.make("/project") }),
        model: Model.Ref.make({ providerID: Provider.ID.make(providerID), id: Model.ID.make(id) }),
        ...(permissions ? { permissions } : {}),
      })
      .pipe(Effect.flatMap((session) => context.select(session.id)))

  return { registry, websearch, context, select }
})

const names = (selected: SessionContext.Selection) => selected.tools.definitions.map((tool) => tool.name)
const paths = (selected: SessionContext.Selection) =>
  codeModeListings(selected.tools.codeModeCatalog!).map((entry) => entry.path)
const selectExplore = Effect.gen(function* () {
  const { context } = yield* setupContext
  const agents = yield* Agent.Service
  const sessions = yield* Session.Service
  yield* AgentPlugin.Plugin.effect(host({ agent: agentHost(agents) }))
  const session = yield* sessions.create({
    location: Location.Ref.make({ directory: AbsolutePath.make("/project") }),
    agent: Agent.ID.make("explore"),
    model: Model.Ref.make({ providerID: Provider.ID.make("anthropic"), id: Model.ID.make("claude-sonnet-4-5") }),
  })
  return yield* context.select(session.id)
})
const offIt = testEffect(makeContextLayer("-full_codemode"))
const defaultIt = testEffect(makeContextLayer(undefined))
const codeModeIt = testEffect(makeContextLayer("full_codemode"))

describe("SessionContext.select model tool policy", () => {
  offIt.effect("keeps built-in tools direct when full_codemode is off", () =>
    Effect.gen(function* () {
      const { select } = yield* setupContext
      const gpt = yield* select("openai", "gpt-5")
      expect(names(gpt).join(",")).toBe("glob,grep,patch,read,shell,websearch,execute")
      expect(gpt.tools.definitions.find((tool) => tool.name === "read")?.description).toBe("Direct read")
      expect(paths(gpt)).toEqual(["alpha.search", "opencode.session_move"])
    }),
  )

  codeModeIt.effect(
    "places tools per model, propagates Code Mode to MCP instructions, and uses configured ref fallback",
    () =>
      Effect.gen(function* () {
        const { registry, websearch, context, select } = yield* setupContext

        const catalog = (yield* registry.snapshot()).codeModeCatalog!
        for (const name of ["edit", "write", "patch"]) {
          const entry = catalog.tools.find((item) => item.type === "tool" && item.name === name)
          expect(entry).toMatchObject({ type: "tool", pinned: true })
          if (entry?.type !== "tool") continue
          expect(entry.description).not.toContain("\n")
          expect(entry.description.length).toBeLessThan(500)
        }

        const gpt = yield* select("openai", "gpt-5")
        expect(names(gpt)).toEqual(["execute"])
        const gptListings = codeModeListings(gpt.tools.codeModeCatalog!)
        expect(gptListings.map((entry) => entry.path)).toEqual([
          "alpha.search",
          "opencode.session_move",
          "patch",
          "read",
          "shell",
          "websearch",
        ])
        expect(gptListings.find((entry) => entry.path === "patch")?.line).toContain("*** Begin Patch")
        expect(gptListings.find((entry) => entry.path === "read")?.line).toContain("Code Mode read")
        expect((yield* readInitial(gpt.instructions)).text).toContain(
          'Use tools from this server through `execute` under `tools["alpha"]`.',
        )

        const gptDirect = yield* select("openai", "gpt-5", [{ action: "execute", resource: "*", effect: "deny" }])
        const directInstructions = (yield* readInitial(gptDirect.instructions)).text
        expect(directInstructions).toContain("Alpha docs")
        expect(directInstructions).not.toContain("through `execute`")
        // Without `execute`, the search tools stay direct.
        for (const name of ["glob", "grep"]) expect(names(gptDirect)).toContain(name)
        const deepseekDirect = yield* select("deepseek", "deepseek-reasoner", [
          { action: "execute", resource: "*", effect: "deny" },
        ])
        for (const name of ["glob", "grep"]) expect(names(deepseekDirect)).toContain(name)

        const claude = yield* select("anthropic", "claude-sonnet-4-5")
        expect(names(claude)).toEqual(["execute"])
        expect(paths(claude).join(",")).toBe("alpha.search,edit,opencode.session_move,read,shell,websearch,write")

        const deepseek = yield* select("deepseek", "deepseek-reasoner")
        expect(names(deepseek)).toEqual(["execute"])
        expect(paths(deepseek).join(",")).toBe("alpha.search,edit,opencode.session_move,read,shell,websearch,write")

        yield* websearch.select(false)
        expect(paths(yield* select("openai", "gpt-5"))).not.toContain("websearch")

        const unavailable = yield* select("openai", "gpt-5-missing")
        expect(paths(unavailable)).toContain("patch")
        expect(yield* context.load(unavailable).pipe(Effect.flip)).toBeInstanceOf(
          SessionRunnerModel.ModelUnavailableError,
        )
      }),
  )

  codeModeIt.effect("guides the tools each model offers, unless the agent has its own system prompt", () =>
    Effect.gen(function* () {
      const { select } = yield* setupContext
      const agents = yield* Agent.Service
      const guidance = (providerID: string, id: string) =>
        select(providerID, id).pipe(
          Effect.flatMap((selected) => readInitial(selected.instructions)),
          Effect.map((initial) => String(initial.values["core/tool-guidance"] ?? "")),
        )

      const deepseek = yield* guidance("deepseek", "deepseek-reasoner")
      for (const text of ["Prefer dedicated tools", "Use the write tool", "Use the edit tool"])
        expect(deepseek).toContain(text)
      const gpt = yield* guidance("openai", "gpt-5")
      expect(gpt).toContain("Prefer dedicated tools")
      expect(gpt).not.toMatch(/write tool|edit tool|patch/)

      yield* agents.transform((editor) =>
        editor.update(Agent.defaultID, (agent) => {
          agent.system = "Custom agent prompt"
        }),
      )
      expect(yield* guidance("deepseek", "deepseek-reasoner")).toBe("")
    }),
  )

  defaultIt.effect("uses full Code Mode only for allowlisted models by default outside local and dev builds", () =>
    Effect.gen(function* () {
      const { select } = yield* setupContext
      const gpt = yield* select("openai", "gpt-5")
      expect(names(gpt)).toEqual(["execute"])

      const deepseek = yield* select("deepseek", "deepseek-reasoner")
      expect(names(deepseek).join(",")).toBe("edit,glob,grep,read,shell,websearch,write,execute")
      expect(deepseek.tools.definitions.find((tool) => tool.name === "read")?.description).toBe("Direct read")
      expect((yield* readInitial(deepseek.instructions)).text).toContain("Use the edit tool")
    }),
  )
  offIt.effect("keeps the explore agent's tools direct with execute when full_codemode is off", () =>
    Effect.gen(function* () {
      const selected = yield* selectExplore
      expect(names(selected).join(",")).toBe("glob,grep,read,shell,websearch,execute")
      expect(paths(selected)).toEqual([])
    }),
  )

  codeModeIt.effect("gives the explore agent Code Mode without write access", () =>
    Effect.gen(function* () {
      const selected = yield* selectExplore
      expect(names(selected)).toEqual(["execute"])
      expect(paths(selected)).toEqual(["read", "shell", "websearch"])

      const result = yield* selected.tools.execute({
        sessionID: selected.session.id,
        agent: Agent.ID.make("explore"),
        messageID: toolIdentity.messageID,
        call: {
          type: "tool-call",
          id: "call-explore-write",
          name: "execute",
          input: { code: 'try { await Bun.write("notes.txt", "x") } catch (error) { return error.message }' },
        },
      })
      expect(result.content?.map((part) => (part.type === "text" ? part.text : "")).join("")).toBe("Permission denied: edit")
    }),
  )
})
