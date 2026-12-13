import { afterAll, describe, expect, test } from "bun:test"
import { Agent } from "@opencode/core/agent"
import { CodeModeAgents } from "@opencode/core/codemode/agents"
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
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { Provider } from "@opencode/core/provider"
import { ReferenceInstructions } from "@opencode/core/reference/instructions"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionContext } from "@opencode/core/session/context"
import { SessionRunnerModel } from "@opencode/core/session/runner/model"
import { SubagentJob } from "@opencode/core/session/subagent-job"
import { SkillInstructions } from "@opencode/core/skill/instructions"
import { Tool } from "@opencode/core/tool"
import { CrossSessionTools } from "@opencode/core/tool/plugin/cross-session"
import { modelTools } from "@opencode/core/tool/model-policy"
import { SubagentTool } from "@opencode/core/tool/plugin/subagent"
import { EditTool } from "@opencode/core/tool/plugin/edit"
import { PatchTool } from "@opencode/core/tool/plugin/patch"
import { WriteTool } from "@opencode/core/tool/plugin/write"
import { WebSearch } from "@opencode/core/websearch"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Effect, Layer, Schema } from "effect"
import fs from "fs"
import os from "os"
import path from "path"
import { testEffect } from "./lib/effect"
import { readInitial, readUpdate } from "./lib/instructions"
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
  test("gives GPT-5+ patch and leaves file tools, shell, and websearch in Code Mode when fullCodeMode is on", () => {
    for (const model of [makeModel("openai", "gpt-5"), makeModel("azure", "dep", { modelID: Model.ID.make("gpt-6") })])
      expect(policy(model)).toEqual({
        direct: [],
        hidden: ["edit", "glob", "grep", "webfetch", "write"],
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
        hidden: ["glob", "grep", "patch", "webfetch"],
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
        hidden: ["glob", "grep", "patch", "webfetch"],
      })
  })

  test("applies patch and websearch rules when fullCodeMode is off", () => {
    expect(policy(makeModel("openai", "gpt-5"), true, false)).toEqual({ direct: [], hidden: ["edit", "write"] })
    expect(policy(makeModel("claude-agent", "opus"), false, false)).toEqual({
      direct: [],
      hidden: ["patch", "websearch"],
    })
  })

  test("handles absent models when fullCodeMode is on, hiding websearch when unavailable", () => {
    expect(policy(undefined, true, true)).toEqual({
      direct: [],
      hidden: ["glob", "grep", "webfetch"],
    })
    expect(policy(undefined, false, true)).toEqual({
      direct: [],
      hidden: ["glob", "grep", "webfetch", "websearch"],
    })
  })
})

const emptyInstructions = () => Effect.succeed(Instructions.empty)
const codeModeAgents = {
  agent: {
    start: () => Effect.die("agent() is not used by these tests"),
    wait: () => Effect.die("agent() is not used by these tests"),
    cancel: () => Effect.void,
  },
  start: () => Effect.die("agent.start() is not used by these tests"),
  llm: () => Effect.die("llm() is not used by these tests"),
} satisfies CodeModeAgents.Implementation
const makeContextLayer = (overrides: string | undefined, directory = "/project") =>
  Layer.mergeAll(
    PluginTestLayer,
    AppNodeBuilder.build(
      LayerNode.group([SessionContext.node, FileMutation.node, FileWrite.node, Formatter.node, SubagentJob.node]),
      [
        Location.node.replace(Location.boundNode({ directory: AbsolutePath.make(directory) })),
        Mcp.node.replace(
          Layer.mock(Mcp.Service, {
            awaitStartup: () => Effect.void,
            instructions: () => Effect.succeed([{ server: Mcp.ServerName.make("alpha"), instructions: "Alpha docs" }]),
            tools: () =>
              Effect.succeed([
                { server: Mcp.ServerName.make("alpha"), name: "search", inputSchema: { type: "object" } },
              ]),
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
        CodeModeAgents.node.replace(
          Layer.succeed(
            CodeModeAgents.Service,
            CodeModeAgents.Service.of({ register: () => Effect.void, current: Effect.succeed(codeModeAgents) }),
          ),
        ),
      ],
    ),
  ).pipe(Layer.provide(Layer.succeed(Flag.Overrides, overrides)))

const setupContext = Effect.gen(function* () {
  const agents = yield* Agent.Service
  const providers = yield* Provider.Service
  const models = yield* Model.Service
  const registry = yield* Tool.Service
  const websearch = yield* WebSearch.Service
  const sessions = yield* Session.Service
  const context = yield* SessionContext.Service
  const flags = yield* Flag.Service
  const fullCodeMode = yield* flags.enabled("full_codemode")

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
    for (const name of ["read", "glob", "grep", "webfetch", "websearch", "shell"]) {
      const variant = name === "read" || name === "shell"
      editor.add({
        name,
        description: `Direct ${name}`,
        input: Schema.Struct({}),
        output: Schema.String,
        options: variant
          ? fullCodeMode
            ? { codemode: { pinned: true, description: `Code Mode ${name}` } }
            : { codemode: false }
          : name === "websearch"
            ? { codemode: fullCodeMode }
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

  const select = (
    providerID: string,
    id: string,
    permissions?: Session.Info["permissions"],
    agent?: Agent.ID,
    directory = "/project",
  ) =>
    sessions
      .create({
        location: Location.Ref.make({ directory: AbsolutePath.make(directory) }),
        model: Model.Ref.make({ providerID: Provider.ID.make(providerID), id: Model.ID.make(id) }),
        ...(permissions ? { permissions } : {}),
        ...(agent ? { agent } : {}),
      })
      .pipe(Effect.flatMap((session) => context.select(session.id)))

  return { registry, websearch, context, select, sessions }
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
const defaultIt = testEffect(makeContextLayer(undefined))
const codeModeIt = testEffect(makeContextLayer("full_codemode"))
const codeModeAgentsIt = testEffect(makeContextLayer("full_codemode,codemode_agents,session_tools"))
const depthDirectory = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), "model-policy-depth-")))
afterAll(() => fs.rmSync(depthDirectory, { recursive: true, force: true }))
const depthIt = testEffect(makeContextLayer("full_codemode,codemode_agents,session_tools", depthDirectory))

describe("SessionContext.select model tool policy", () => {
  defaultIt.effect("keeps built-in tools direct when full_codemode is off", () =>
    Effect.gen(function* () {
      const { select } = yield* setupContext
      expect(names(yield* select("openai", "gpt-5")).join(",")).toBe(
        "glob,grep,patch,read,shell,webfetch,websearch,execute",
      )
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
        // Without `execute`, the search and fetch tools stay direct.
        for (const name of ["glob", "grep", "webfetch"]) expect(names(gptDirect)).toContain(name)
        const deepseekDirect = yield* select("deepseek", "deepseek-reasoner", [
          { action: "execute", resource: "*", effect: "deny" },
        ])
        for (const name of ["glob", "grep", "webfetch"]) expect(names(deepseekDirect)).toContain(name)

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

  defaultIt.effect("keeps the explore agent's tools direct without execute when full_codemode is off", () =>
    Effect.gen(function* () {
      expect(names(yield* selectExplore).join(",")).toBe("glob,grep,read,shell,webfetch,websearch")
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
      expect(result.content?.map((part) => (part.type === "text" ? part.text : "")).join("")).toBe(
        "Permission denied: edit",
      )
    }),
  )
})

const builtinAgents = Effect.gen(function* () {
  const agents = yield* Agent.Service
  yield* AgentPlugin.Plugin.effect(host({ agent: agentHost(agents) }))
})

const subagentTools = Effect.gen(function* () {
  const hooks = yield* PluginHooks.Service
  yield* registerToolPlugin(SubagentTool.Plugin, {}, (name, callback) => hooks.register("tool", name, callback))
})

describe("SessionContext Code Mode agent targets", () => {
  codeModeAgentsIt.effect("keeps the general guide when all subagent targets are allowed", () =>
    Effect.gen(function* () {
      const { select } = yield* setupContext
      yield* builtinAgents
      const selected = yield* select("openai", "gpt-5")
      const text = (yield* readInitial(selected.instructions)).text
      expect(text).toContain('default `"general"`, use `"explore"` for read-only work')
    }),
  )

  codeModeAgentsIt.effect("lists custom eligible targets and updates when the set narrows", () =>
    Effect.gen(function* () {
      const { context, select, sessions } = yield* setupContext
      yield* builtinAgents
      const agents = yield* Agent.Service
      yield* agents.transform((editor) => {
        editor.update(Agent.ID.make("lead"), (agent) => {
          agent.mode = "primary"
          agent.permissions = [
            { action: "*", resource: "*", effect: "allow" },
            { action: "subagent", resource: "*", effect: "deny" },
            { action: "subagent", resource: "general", effect: "allow" },
            { action: "subagent", resource: "explore", effect: "allow" },
            { action: "subagent", resource: "reviewer", effect: "allow" },
          ]
        })
        editor.update(Agent.ID.make("reviewer"), (agent) => void (agent.mode = "subagent"))
      })
      const selected = yield* select("openai", "gpt-5", undefined, Agent.ID.make("lead"))
      const first = yield* readInitial(selected.instructions)
      expect(first.text).toContain("this session can start")
      expect(first.text).toContain('"reviewer"')

      yield* sessions.setPermissions({
        sessionID: selected.session.id,
        permissions: [
          { action: "*", resource: "*", effect: "allow" },
          { action: "subagent", resource: "*", effect: "deny" },
          { action: "subagent", resource: "general", effect: "allow" },
          { action: "subagent", resource: "explore", effect: "allow" },
          { action: "subagent", resource: "reviewer", effect: "deny" },
        ],
      })
      const next = yield* context.select(selected.session.id)
      const update = yield* readUpdate(next.instructions, first)
      expect(update.changed).toBe(true)
      expect(update.text).not.toContain('"reviewer"')
    }),
  )

  codeModeAgentsIt.effect("lists only eligible targets and requires an explicit agent when general is denied", () =>
    Effect.gen(function* () {
      const { select } = yield* setupContext
      yield* builtinAgents
      const agents = yield* Agent.Service
      yield* agents.transform((editor) => {
        editor.update(Agent.ID.make("lead"), (agent) => {
          agent.mode = "primary"
          agent.permissions = [
            { action: "*", resource: "*", effect: "allow" },
            { action: "subagent", resource: "*", effect: "deny" },
            { action: "subagent", resource: "reviewer", effect: "allow" },
            { action: "subagent", resource: "planner", effect: "ask" },
          ]
        })
        editor.update(Agent.ID.make("reviewer"), (agent) => void (agent.mode = "subagent"))
        editor.update(Agent.ID.make("planner"), (agent) => void (agent.mode = "subagent"))
        editor.update(Agent.ID.make("hidden"), (agent) => {
          agent.mode = "subagent"
          agent.hidden = true
        })
        editor.update(Agent.ID.make("only-primary"), (agent) => void (agent.mode = "primary"))
      })
      const selected = yield* select("openai", "gpt-5", undefined, Agent.ID.make("lead"))
      const text = (yield* readInitial(selected.instructions)).text
      expect(text).toContain("`agent` option is required")
      expect(text).toContain('"reviewer"')
      expect(text).toContain('"planner"')
      expect(text).not.toContain('"hidden"')
      expect(text).not.toContain('"only-primary"')
      expect(text).not.toContain('default `"general"`, use')
    }),
  )

  codeModeAgentsIt.effect("hides the direct subagent tool when specific denies leave no targets", () =>
    Effect.gen(function* () {
      const { select } = yield* setupContext
      yield* subagentTools
      yield* builtinAgents
      const agents = yield* Agent.Service
      yield* agents.transform((editor) =>
        editor.update(Agent.ID.make("lead"), (agent) => {
          agent.mode = "primary"
          agent.permissions = [
            { action: "*", resource: "*", effect: "allow" },
            { action: "subagent", resource: "general", effect: "deny" },
            { action: "subagent", resource: "explore", effect: "deny" },
          ]
        }),
      )
      const selected = yield* select("openai", "gpt-5", undefined, Agent.ID.make("lead"))
      expect(names(selected)).not.toContain("subagent")
      expect((yield* readInitial(selected.instructions)).text).toContain("## llm() in Code Mode")
    }),
  )

  codeModeAgentsIt.effect("offers llm() alone when no subagent target is eligible", () =>
    Effect.gen(function* () {
      const { select } = yield* setupContext
      yield* builtinAgents
      const agents = yield* Agent.Service
      yield* agents.transform((editor) =>
        editor.update(Agent.ID.make("lead"), (agent) => {
          agent.mode = "primary"
          agent.permissions = [
            { action: "*", resource: "*", effect: "allow" },
            { action: "subagent", resource: "*", effect: "deny" },
          ]
        }),
      )
      const selected = yield* select("openai", "gpt-5", undefined, Agent.ID.make("lead"))
      const text = (yield* readInitial(selected.instructions)).text
      expect(text).toContain("## llm() in Code Mode")
      expect(text).not.toContain("await agent(")
    }),
  )

  depthIt.effect("hides cross-session creation when subagents are denied or depth is exhausted", () =>
    Effect.gen(function* () {
      const { context, select, sessions } = yield* setupContext
      yield* registerToolPlugin(CrossSessionTools.Plugin)
      yield* subagentTools
      yield* builtinAgents
      const agents = yield* Agent.Service
      yield* agents.transform((editor) => {
        editor.update(Agent.ID.make("lead-reviewer"), (agent) => {
          agent.mode = "primary"
          agent.permissions = [
            { action: "*", resource: "*", effect: "allow" },
            { action: "subagent", resource: "*", effect: "deny" },
            { action: "subagent", resource: "reviewer", effect: "allow" },
          ]
        })
        editor.update(Agent.ID.make("lead-denied"), (agent) => {
          agent.mode = "primary"
          agent.permissions = [
            { action: "*", resource: "*", effect: "allow" },
            { action: "subagent", resource: "*", effect: "deny" },
          ]
        })
        editor.update(Agent.ID.make("reviewer"), (agent) => void (agent.mode = "subagent"))
      })

      // A normal session and one with a narrow, still-usable target keep creation available.
      expect(paths(yield* select("openai", "gpt-5", undefined, undefined, depthDirectory))).toContain(
        "opencode.session.create",
      )
      expect(
        paths(yield* select("openai", "gpt-5", undefined, Agent.ID.make("lead-reviewer"), depthDirectory)),
      ).toContain("opencode.session.create")

      // A blanket deny removes creation without taking away cross-session prompts.
      const denied = yield* select("openai", "gpt-5", undefined, Agent.ID.make("lead-denied"), depthDirectory)
      expect(paths(denied)).not.toContain("opencode.session.create")
      expect(paths(denied)).toContain("opencode.session.prompt")

      const root = yield* sessions.create({
        location: Location.Ref.make({ directory: AbsolutePath.make(depthDirectory) }),
      })
      const child = yield* sessions.create({ parentID: root.id })
      // At depth 1 under the default limit of 2, delegation still works.
      const near = yield* context.select(child.id)
      expect(names(near)).toContain("subagent")
      expect((yield* readInitial(near.instructions)).text).toContain("await agent(")

      // At the depth limit, reaching other sessions is blocked at runtime, so discovery hides both tools.
      const nested = yield* sessions.create({ parentID: child.id })
      const deep = yield* context.select(nested.id)
      expect(paths(deep)).not.toContain("opencode.session.create")
      expect(paths(deep)).not.toContain("opencode.session.prompt")
      expect((yield* readInitial(deep.instructions)).text).toContain("## llm() in Code Mode")
    }),
  )
})
