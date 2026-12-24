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
import { modelTools, usesFullCodeMode } from "@opencode/core/tool/model-policy"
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
  test("gives GPT-5+ patch and leaves file tools, shell, and websearch in Code Mode when fullCodeMode is on", () => {
    for (const model of [makeModel("openai", "gpt-5"), makeModel("azure", "dep", { modelID: Model.ID.make("gpt-6") })])
      expect(policy(model)).toEqual({
        direct: [],
        hidden: ["edit", "glob", "grep", "write"],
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
        hidden: ["glob", "grep", "patch"],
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
        hidden: ["glob", "grep", "patch"],
      })
  })

  test("keeps built-ins direct, hides cancel, and applies patch and websearch rules when fullCodeMode is off", () => {
    const direct = ["edit", "patch", "read", "shell", "websearch", "write"]
    expect(policy(makeModel("openai", "gpt-5"), true, false)).toEqual({ direct, hidden: ["cancel", "edit", "write"] })
    expect(policy(makeModel("claude-agent", "opus"), false, false)).toEqual({
      direct,
      hidden: ["cancel", "patch", "websearch"],
    })
  })

  test("handles absent models when fullCodeMode is on, hiding websearch when unavailable", () => {
    expect(policy(undefined, true, true)).toEqual({
      direct: [],
      hidden: ["glob", "grep"],
    })
    expect(policy(undefined, false, true)).toEqual({
      direct: [],
      hidden: ["glob", "grep", "websearch"],
    })
  })
})

describe("usesFullCodeMode", () => {
  const withFamily = (providerID: string, id: string, family: string) =>
    makeModel(providerID, id, { family: Model.Family.make(family) })

  test("enables supported current and future families by default", () => {
    for (const model of [
      withFamily("anthropic", "claude-opus-5-6", "claude-opus"),
      withFamily("anthropic", "claude-opus-6", "claude-opus"),
      withFamily("gitlab", "duo-chat-opus-5-5", "claude-opus"),
      withFamily("gitlab", "duo-chat-fable-5-2", "claude-fable"),
      withFamily("openai", "gpt-6.3-astra", "gpt-astra"),
      withFamily("openai", "gpt-7", "gpt"),
      withFamily("google", "gemini-4-neon", "gemini-neon"),
      withFamily("google", "gemini-helium", "gemini-helium"),
      withFamily("opencode", "kimi-k3.1-pro", "kimi-pro"),
      withFamily("opencode-go", "kimi-k3.2-flash", "kimi-flash"),
      withFamily("fireworks-ai", "accounts/fireworks/models/kimi-k3p1-pro", "kimi-pro"),
      withFamily("opencode", "minimax-m3.1-flash", "minimax-m-flash"),
      withFamily("opencode", "minimax-m4", "minimax-m"),
      withFamily("opencode", "glm-5.3-flash", "glm-flash"),
      withFamily("amazon-bedrock", "global.zai.glm-5.4", "glm"),
      withFamily("opencode", "deepseek-v4.1-flash", "deepseek-flash"),
      withFamily("opencode", "deepseek-v4-pro", "deepseek-pro"),
      // Uncatalogued custom / gateway IDs (no family).
      makeModel("litellm", "bedrock/anthropic.claude_opus_5_6"),
      makeModel("gitlab", "duo-chat-opus-5-5"),
      makeModel("gitlab", "duo-chat-fable-5-2"),
      makeModel("litellm", "sonnet-5.6"),
      makeModel("litellm", "glm5.3-flash"),
      makeModel("litellm", "deepseekv4.1-flash-1214"),
      makeModel("litellm", "k3.2-flash"),
      makeModel("litellm", "duo-chat-deepseek-v4"),
      makeModel("azure", "my-deploy", { modelID: Model.ID.make("gpt-6.2-sol") }),
    ]) {
      expect(usesFullCodeMode(model)).toBe(true)
    }
  })

  test("excludes older generations, smaller families, and opaque custom IDs by default", () => {
    for (const model of [
      withFamily("openai", "gpt-4o", "gpt"),
      withFamily("openai", "gpt-4.1", "gpt"),
      withFamily("helicone", "chatgpt-4o-latest", "gpt"),
      withFamily("openrouter", "openai/gpt-oss-120b", "gpt-oss"),
      withFamily("openrouter", "openai/gpt-oss-safeguard-20b", "gpt-oss-safeguard"),
      withFamily("anthropic", "claude-3-7-sonnet", "claude-sonnet"),
      withFamily("google", "gemini-2.5-pro", "gemini-pro"),
      withFamily("moonshotai", "kimi-k2.5", "kimi"),
      withFamily("fireworks-ai", "accounts/fireworks/models/kimi-k2p5", "kimi"),
      withFamily("minimax", "minimax-m2.5", "minimax-m"),
      withFamily("zai", "glm-4.7-flash", "glm-flash"),
      withFamily("deepseek", "deepseek-v3.2", "deepseek"),
      withFamily("deepseek", "deepseek-r1", "deepseek"),
      withFamily("deepseek", "deepseek-chat", "deepseek"),
      withFamily("deepseek", "deepseek-reasoner", "deepseek"),
      withFamily("openrouter", "thinkingmachines/inkling-2-mini", "inkling"),
      withFamily("openrouter", "qwen/qwen4-35b-a3b", "qwen"),
      withFamily("openrouter", "nvidia/nemotron-3.5-super-vl", "nemotron-super"),
      withFamily("openrouter", "google/gemma-4-31b-it", "gemma"),
      withFamily("openrouter", "mistralai/mistral-5-nano", "mistral-nano"),
      withFamily("opencode", "muse-ember-1.1", "muse-ember"),
      withFamily("opencode", "grok-4.7", "grok"),
      makeModel("litellm", "sonnet-3-7"),
      makeModel("litellm", "gpt4o"),
      makeModel("litellm", "glm4.7"),
      makeModel("litellm", "deepseek-tng-r1t2-chimera"),
      makeModel("litellm", "qwen3.8-27b-fable"),
      makeModel("litellm", "kimiko-7b"),
      makeModel("litellm", "prod-coding-1"),
      makeModel("ollama", "qwen4:35b"),
    ]) {
      expect(usesFullCodeMode(model)).toBe(false)
    }
    expect(usesFullCodeMode(undefined)).toBe(false)
  })

  test("applies explicit booleans and most-specific glob overrides (false wins ties)", () => {
    const inkling = withFamily("openrouter", "thinkingmachines/inkling-2-mini", "inkling")
    const deepseek = withFamily("openrouter", "deepseek/deepseek-v4.1-flash", "deepseek-flash")
    const grok = withFamily("opencode", "grok-4.7", "grok")
    const gptOss = withFamily("openrouter", "openai/gpt-oss-120b", "gpt-oss")
    const custom = makeModel("litellm", "prod-coding-1")

    expect(usesFullCodeMode(inkling, true)).toBe(true)
    expect(usesFullCodeMode(undefined, true)).toBe(true)
    expect(usesFullCodeMode(deepseek, false)).toBe(false)
    expect(usesFullCodeMode(deepseek, {})).toBe(true)
    expect(usesFullCodeMode(inkling, {})).toBe(false)

    const rules = {
      "grok-*": true,
      "litellm/*": true,
      "deepseek-v4.1-flash": false,
      "openrouter/*": true,
      "openrouter/thinkingmachines/inkling-2-mini": false,
    }
    expect(usesFullCodeMode(grok, rules)).toBe(true)
    expect(usesFullCodeMode(custom, rules)).toBe(true)
    expect(usesFullCodeMode(deepseek, rules)).toBe(false)
    expect(usesFullCodeMode(inkling, rules)).toBe(false)

    expect(usesFullCodeMode(gptOss, { "*": false, "gpt-*": true, "gpt-oss*": false })).toBe(false)
    expect(usesFullCodeMode(grok, { "grok*": true, "grok?": false, "*-4.7": false })).toBe(false)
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
    for (const name of ["read", "glob", "grep", "websearch", "shell"]) {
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
      expect(names(yield* select("openai", "gpt-5")).join(",")).toBe("glob,grep,patch,read,shell,websearch,execute")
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

  defaultIt.effect("applies the default model allowlist when full_codemode is unset", () =>
    Effect.gen(function* () {
      const { select } = yield* setupContext
      const gpt = yield* select("openai", "gpt-5")
      expect(gpt.tools.fullCodeMode).toBe(true)
      expect(names(gpt)).toEqual(["execute"])

      const legacy = yield* select("deepseek", "deepseek-reasoner")
      expect(legacy.tools.fullCodeMode).toBe(false)
      expect(names(legacy).join(",")).toBe("edit,glob,grep,read,shell,websearch,write,execute")
      expect(paths(legacy).join(",")).toBe("alpha.search,opencode.session_move")
    }),
  )

  offIt.effect("keeps the explore agent's tools direct without execute when full_codemode is off", () =>
    Effect.gen(function* () {
      expect(names(yield* selectExplore).join(",")).toBe("glob,grep,read,shell,websearch")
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
