import { describe, expect } from "bun:test"
import { SystemPart } from "@opencode/ai/effect"
import { Agent } from "@opencode/core/agent"
import { Plugin } from "@opencode/core/plugin"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { PluginHost } from "@opencode/core/plugin/host"
import { IdentityPlugin } from "@opencode/core/plugin/identity"
import { OptimizePlugin } from "@opencode/core/plugin/optimize"
import { Session } from "@opencode/core/session"
import { SessionSystemPrompt } from "@opencode/core/session/system-prompt"
import type { SessionHooks } from "@opencode/plugin/effect/session"
import { Model } from "@opencode/schema/model"
import { Provider } from "@opencode/core/provider"
import { Effect } from "effect"
import { testEffect } from "../lib/effect"
import { PluginTestLayer } from "./fixture"
import PROMPT_META from "../../src/plugin/system-prompt/meta.txt"
import PROMPT_META_EMBER from "../../src/plugin/system-prompt/meta-ember.txt"
import PROMPT_KIMI from "../../src/plugin/system-prompt/kimi.txt"
import PROMPT_GPT from "../../src/plugin/system-prompt/gpt.txt"
import PROMPT_GPT_6_2 from "../../src/plugin/system-prompt/gpt-6.2.txt"
import PROMPT_ASTRA from "../../src/plugin/system-prompt/gpt-astra.txt"
import PROMPT_ASTRA_6_3 from "../../src/plugin/system-prompt/gpt-astra-6.3.txt"
import PROMPT_TRINITY from "../../src/plugin/system-prompt/trinity.txt"
import PROMPT_ANTHROPIC from "../../src/plugin/system-prompt/anthropic.txt"

const it = testEffect(PluginTestLayer)
const fallback = SessionSystemPrompt.make([])
const appended = `${fallback}\n\n${SessionSystemPrompt.render(PROMPT_ANTHROPIC, [])}`
const makeHost = Effect.gen(function* () {
  const agents = yield* Agent.Service
  const plugins = yield* Plugin.Service
  yield* agents.transform((editor) => editor.update(Agent.ID.make("build"), () => {}))
  return yield* PluginHost.make(plugins, "test")
})

const context = (id: string, system = fallback): SessionHooks["context"] => ({
  sessionID: Session.ID.make("ses_model_optimization"),
  agent: Agent.ID.make("build"),
  model: Model.Ref.make({ providerID: Provider.ID.make("test"), id: Model.ID.make(id) }),
  system: [SystemPart.make(system)],
  messages: [],
  tools: Object.fromEntries(
    ["shell", "read", "grep", "glob", "edit", "write", "patch"].map((name) => [
      name,
      { description: name, input: { type: "object" } },
    ]),
  ),
  options: {},
})

describe("OptimizePlugin", () => {
  it.effect("selects model-lab prompts through session context hooks", () =>
    Effect.gen(function* () {
      const catalog = yield* Provider.Service
      const hooks = yield* PluginHooks.Service
      const pluginHost = yield* makeHost
      yield* catalog.transform((editor) => {
        for (const id of [
          "gpt-5",
          "gpt-4.1",
          "gpt-5-codex",
          "gpt-6",
          "gpt-6-astra",
          "gpt-5-astra",
          "gpt-35-turbo",
          "chatgpt-4o-latest",
          "gpt-6.1-sol",
          "gpt-6-1-sol",
          "openai-gpt-61-sol",
          "gpt-oss-120b",
          "gpt-6.2-sol",
          "gpt-6-2-sol",
          "openai-gpt-62-sol",
          "gpt-6.2-astra",
          "gpt-6.1-astra",
          "gpt-astra-latest",
          "~openai/gpt-astra-latest",
          "gpt-6.3-astra",
          "gpt-6.4-astra",
          "gpt-7-astra",
          "openai/gpt-6-3-astra-fast",
          "gateway-gpt-63-astra",
          "gpt-sol-latest",
          "gpt-latest",
          "gpt-6.3-sol",
          "gpt-7",
        ])
          editor.models.update(Provider.ID.make("test"), Model.ID.make(id), () => {})
        editor.models.update(Provider.ID.make("test"), Model.ID.make("meta/muse-spark-1.1"), (model) => {
          model.name = "Muse Spark"
        })
        for (const [id, family] of [
          ["k3.1-pro", "kimi-pro"],
          ["qwen/qwen3.8-27b-kimiko", "qwen"],
        ] as const)
          editor.models.update(Provider.ID.make("test"), Model.ID.make(id), (model) => {
            model.family = Model.Family.make(family)
          })
      })
      yield* Effect.forEach(OptimizePlugin.Plugins, (plugin) => plugin.effect(pluginHost), {
        discard: true,
      })
      const cases = [
        ["gpt-5", PROMPT_GPT],
        ["gpt-4.1", PROMPT_GPT],
        ["o3", fallback],
        ["gpt-5-codex", PROMPT_GPT],
        ["gpt-6", PROMPT_GPT],
        ["gpt-6-astra", PROMPT_ASTRA],
        ["gpt-5-astra", PROMPT_ASTRA],
        ["gpt-35-turbo", PROMPT_GPT],
        ["chatgpt-4o-latest", PROMPT_GPT],
        ["gpt-6.1-sol", PROMPT_GPT],
        ["gpt-6-1-sol", PROMPT_GPT],
        ["openai-gpt-61-sol", PROMPT_GPT],
        ["gpt-oss-120b", PROMPT_GPT],
        ["gpt-6.2-sol", PROMPT_GPT_6_2],
        ["gpt-6-2-sol", PROMPT_GPT_6_2],
        ["openai-gpt-62-sol", PROMPT_GPT_6_2],
        ["gpt-6.2-astra", PROMPT_GPT_6_2],
        ["gpt-6.1-astra", PROMPT_ASTRA],
        ["gpt-astra-latest", PROMPT_ASTRA_6_3],
        ["~openai/gpt-astra-latest", PROMPT_ASTRA_6_3],
        ["gpt-6.3-astra", PROMPT_ASTRA_6_3],
        ["gpt-6.4-astra", PROMPT_ASTRA_6_3],
        ["gpt-7-astra", PROMPT_ASTRA_6_3],
        ["openai/gpt-6-3-astra-fast", PROMPT_ASTRA_6_3],
        ["gateway-gpt-63-astra", PROMPT_ASTRA_6_3],
        ["gpt-sol-latest", PROMPT_GPT_6_2],
        ["gpt-latest", PROMPT_GPT_6_2],
        ["gpt-6.3-sol", PROMPT_GPT],
        ["gpt-7", PROMPT_GPT],
        ["gemini-2.5-pro", fallback],
        ["claude-sonnet-4", appended],
        ["kimi-k2", `${fallback}\n\n${SessionSystemPrompt.render(PROMPT_KIMI, [])}`],
        ["k3.1-pro", `${fallback}\n\n${SessionSystemPrompt.render(PROMPT_KIMI, [])}`],
        ["qwen/qwen3.8-27b-kimiko", fallback],
        ["orca/orcacyber-k3.1-pro", fallback],
        ["trinity", PROMPT_TRINITY],
        ["meta/muse-spark-1.1", `${fallback}\n\n${SessionSystemPrompt.render(PROMPT_META, [])}`],
        ["llama-3.3", fallback],
      ] as const

      yield* Effect.forEach(
        cases,
        ([id, expected]) => {
          const event = context(id)
          return hooks
            .trigger("session", "context", event)
            .pipe(
              Effect.tap(() =>
                Effect.sync(() =>
                  expect(event.system.map((part) => part.text)).toEqual([
                    SessionSystemPrompt.render(expected, Object.keys(event.tools)),
                  ]),
                ),
              ),
            )
        },
        { discard: true },
      )
    }),
  )

  it.effect("renders the OpenAI prompt without changing tools or project instructions", () =>
    Effect.gen(function* () {
      const catalog = yield* Provider.Service
      const hooks = yield* PluginHooks.Service
      const pluginHost = yield* makeHost
      yield* catalog.transform((editor) =>
        editor.models.update(Provider.ID.make("test"), Model.ID.make("gpt-5"), () => {}),
      )
      yield* OptimizePlugin.OpenAIPlugin.effect(pluginHost)
      const event = context("gpt-5")
      event.system.push(SystemPart.make("Project instructions"))
      event.tools.shell = { description: "Run a command", input: { type: "object" } }

      yield* hooks.trigger("session", "context", event)

      expect(event.system.map((part) => part.text)).toEqual([
        SessionSystemPrompt.render(PROMPT_GPT, Object.keys(event.tools)),
        "Project instructions",
      ])
      expect(event.system[0]?.text).not.toContain("${OPENCODE_TOOL_GUIDANCE}")
      expect(Object.keys(event.tools).sort()).toEqual(["edit", "glob", "grep", "patch", "read", "shell", "write"])
    }),
  )

  it.effect("appends the Anthropic prompt to the baseline without changing tools or project instructions", () =>
    Effect.gen(function* () {
      const catalog = yield* Provider.Service
      const hooks = yield* PluginHooks.Service
      const pluginHost = yield* makeHost
      yield* catalog.transform((editor) =>
        editor.models.update(Provider.ID.make("test"), Model.ID.make("claude-sonnet-4"), () => {}),
      )
      yield* OptimizePlugin.AnthropicPlugin.effect(pluginHost)
      const event = context("claude-sonnet-4")
      event.system.push(SystemPart.make("Project instructions"))

      yield* hooks.trigger("session", "context", event)

      const baseline = SessionSystemPrompt.render(fallback, Object.keys(event.tools))
      expect(event.system.map((part) => part.text)).toEqual([
        `${baseline}\n\n${SessionSystemPrompt.render(PROMPT_ANTHROPIC, Object.keys(event.tools))}`,
        "Project instructions",
      ])
      expect(event.system[0]?.text.startsWith(baseline)).toBe(true)
      expect(Object.keys(event.tools).sort()).toEqual(["edit", "glob", "grep", "patch", "read", "shell", "write"])
    }),
  )

  it.effect("appends the Meta prompt for Muse model IDs", () =>
    Effect.gen(function* () {
      const catalog = yield* Provider.Service
      const hooks = yield* PluginHooks.Service
      const pluginHost = yield* makeHost
      const ids = ["meta/muse-spark-preview", "muse-spark-1.2", "muse-spark-1.3", "meta/muse-glimmer-30b"]
      yield* catalog.transform((editor) => {
        for (const id of ids) editor.models.update(Provider.ID.make("test"), Model.ID.make(id), () => {})
      })
      yield* OptimizePlugin.MetaPlugin.effect(pluginHost)

      yield* Effect.forEach(
        ids,
        (id) => {
          const event = context(id)
          return hooks.trigger("session", "context", event).pipe(
            Effect.tap(() =>
              Effect.sync(() => {
                const text = event.system[0]?.text ?? ""
                expect(text).toBe(`${fallback}\n\n${SessionSystemPrompt.render(PROMPT_META, Object.keys(event.tools))}`)
                expect(text).not.toContain(PROMPT_META_EMBER.trimEnd())
              }),
            ),
          )
        },
        { discard: true },
      )
    }),
  )

  it.effect("inserts the Muse Ember prompt after the opening line alongside the Meta prompt", () =>
    Effect.gen(function* () {
      const catalog = yield* Provider.Service
      const hooks = yield* PluginHooks.Service
      const pluginHost = yield* makeHost
      const emberIDs = [
        "muse-ember-1.1",
        "meta/muse-ember-1.1",
        "muse-ember-1.0",
        "muse-ember-1-1",
        "muse-ember-1.1-free",
      ]
      const otherIDs = ["muse-spark-1.3", "fireworks/ember-1", "ember-1", "gemini-2.5-pro"]
      yield* catalog.transform((editor) => {
        for (const id of [...emberIDs, ...otherIDs])
          editor.models.update(Provider.ID.make("test"), Model.ID.make(id), () => {})
      })
      yield* Effect.forEach(OptimizePlugin.Plugins, (plugin) => plugin.effect(pluginHost), { discard: true })

      const firstNewline = fallback.indexOf("\n")
      const openingLine = fallback.slice(0, firstNewline)
      const rest = fallback.slice(firstNewline + 1).replace(/^\n+/, "")

      yield* Effect.forEach(
        emberIDs,
        (id) => {
          const event = context(id)
          const tools = Object.keys(event.tools)
          const expected = `${openingLine}\n\n${PROMPT_META_EMBER.trimEnd()}\n\n${rest}\n\n${SessionSystemPrompt.render(PROMPT_META, tools)}`
          return hooks.trigger("session", "context", event).pipe(
            Effect.tap(() =>
              Effect.sync(() => {
                expect(event.system[0]?.text).toBe(expected)
                expect(OptimizePlugin.apply(fallback, { id }, tools)).toBe(expected)
              }),
            ),
          )
        },
        { discard: true },
      )

      // Single-line base prompt without a newline still separates with a blank line.
      const singleLine = "You are an AI agent."
      const singleEvent = context("muse-ember-1.1", singleLine)
      yield* hooks.trigger("session", "context", singleEvent)
      const singleTools = Object.keys(singleEvent.tools)
      const expectedSingle = `${singleLine}\n\n${PROMPT_META_EMBER}\n\n${SessionSystemPrompt.render(PROMPT_META, singleTools)}`
      expect(singleEvent.system[0]?.text).toBe(expectedSingle)
      expect(OptimizePlugin.apply(singleLine, { id: "muse-ember-1.1" }, singleTools)).toBe(expectedSingle)

      // Non-Ember Muse models get only meta.txt; non-Muse models (including non-Muse ember IDs) are untouched.
      yield* Effect.forEach(
        otherIDs,
        (id) => {
          const event = context(id)
          const tools = Object.keys(event.tools)
          const expected = id.includes("muse")
            ? `${fallback}\n\n${SessionSystemPrompt.render(PROMPT_META, tools)}`
            : fallback
          return hooks.trigger("session", "context", event).pipe(
            Effect.tap(() =>
              Effect.sync(() => {
                expect(event.system[0]?.text).toBe(expected)
                expect(OptimizePlugin.apply(fallback, { id }, tools)).toBe(expected)
              }),
            ),
          )
        },
        { discard: true },
      )
    }),
  )

  it.effect("matches Kimi by models.dev family and falls back to the id only without one", () =>
    Effect.gen(function* () {
      const catalog = yield* Provider.Service
      const hooks = yield* PluginHooks.Service
      const pluginHost = yield* makeHost
      // id, family, display name, and whether the model is Kimi
      const cases = [
        ["k3.1-pro", "kimi-pro", undefined, true],
        ["nw-large", "kimi-pro", undefined, true],
        ["kimi-latest", undefined, undefined, true],
        ["kimi-k2", undefined, undefined, true],
        ["custom-deployment", undefined, "Kimi Latest", true],
        ["qwen/qwen3.8-27b-kimiko", "qwen", undefined, false],
        ["orca/orcacyber-k3.1-pro", undefined, undefined, false],
        ["krea/k3-edit", undefined, undefined, false],
        ["gpt-5", "gpt", undefined, false],
      ] as const
      yield* catalog.transform((editor) => {
        for (const [id, family, name] of cases)
          editor.models.update(Provider.ID.make("test"), Model.ID.make(id), (model) => {
            if (family) model.family = Model.Family.make(family)
            if (name) model.name = name
          })
      })
      yield* OptimizePlugin.KimiPlugin.effect(pluginHost)

      yield* Effect.forEach(
        cases,
        ([id, , , kimi]) => {
          const event = context(id)
          const baseline = SessionSystemPrompt.render(fallback, Object.keys(event.tools))
          return hooks.trigger("session", "context", event).pipe(
            Effect.tap(() =>
              Effect.sync(() => {
                const text = event.system[0]?.text ?? ""
                expect(text.startsWith(baseline)).toBe(true)
                expect(text.length > baseline.length).toBe(kimi)
              }),
            ),
          )
        },
        { discard: true },
      )
    }),
  )

  it.effect("preserves tools and an explicit agent system prompt by default", () =>
    Effect.gen(function* () {
      const agents = yield* Agent.Service
      const hooks = yield* PluginHooks.Service
      yield* agents.transform((editor) =>
        editor.update(Agent.ID.make("build"), (agent) => {
          agent.system = "Custom agent prompt"
        }),
      )
      const pluginHost = yield* makeHost
      yield* Effect.forEach(OptimizePlugin.Plugins, (plugin) => plugin.effect(pluginHost), {
        discard: true,
      })
      const event = context("gpt-5", "Custom agent prompt")

      yield* hooks.trigger("session", "context", event)

      expect(event.system.map((part) => part.text)).toEqual(["Custom agent prompt"])
      expect(Object.keys(event.tools).sort()).toEqual(["edit", "glob", "grep", "patch", "read", "shell", "write"])
    }),
  )

  it.effect("allows one model-lab optimization plugin to be enabled independently", () =>
    Effect.gen(function* () {
      const hooks = yield* PluginHooks.Service
      const pluginHost = yield* makeHost
      yield* OptimizePlugin.ArceePlugin.effect(pluginHost)
      const gemini = context("gemini-2.5-pro")
      const trinity = context("trinity")

      yield* hooks.trigger("session", "context", gemini)
      yield* hooks.trigger("session", "context", trinity)

      expect(gemini.system[0]?.text).toBe(fallback)
      expect(trinity.system[0]?.text).toBe(SessionSystemPrompt.render(PROMPT_TRINITY, Object.keys(trinity.tools)))
    }),
  )

  it.effect("matches API model IDs when catalog IDs have no prompt match", () =>
    Effect.gen(function* () {
      const catalog = yield* Provider.Service
      const hooks = yield* PluginHooks.Service
      const pluginHost = yield* makeHost
      const cases = [
        ["sol", "gpt-6.1", undefined, PROMPT_GPT],
        ["latest", "gpt-6.2-sol", undefined, PROMPT_GPT_6_2],
        ["gpt-5-alias", "custom-model", undefined, PROMPT_GPT],
        ["gpt-6-alias", "custom-model", undefined, PROMPT_GPT],
        ["gpt-5-astra-alias", "custom-model", undefined, PROMPT_ASTRA],
        ["openai-alias", "GPT-5", undefined, PROMPT_GPT],
        ["codex-family-alias", "custom-deployment", "GPT-CODEX", fallback],
        ["astra-api-alias", "gpt-6-astra", undefined, PROMPT_ASTRA],
        ["astra-family-alias", "custom-deployment", "gpt-6", fallback],
        ["claude-catalog-alias", "gpt-6.2-sol", undefined, appended],
        ["anthropic-api-alias", "Claude-Opus-4-8", undefined, appended],
        ["anthropic-family-alias", "custom-deployment", "CLAUDE-SONNET", fallback],
      ] as const
      yield* catalog.transform((editor) => {
        for (const [id, modelID, family] of cases)
          editor.models.update(Provider.ID.make("test"), Model.ID.make(id), (model) => {
            model.modelID = Model.ID.make(modelID)
            if (family) model.family = Model.Family.make(family)
          })
      })
      yield* Effect.forEach(OptimizePlugin.Plugins, (plugin) => plugin.effect(pluginHost), { discard: true })
      yield* Effect.forEach(
        cases,
        ([id, modelID, , prompt]) =>
          Effect.gen(function* () {
            const event = context(id)
            yield* hooks.trigger("session", "context", event)
            const toolNames = Object.keys(event.tools)
            const expected = SessionSystemPrompt.render(prompt, toolNames)
            expect(event.system[0]?.text).toBe(expected)
            expect(OptimizePlugin.apply(fallback, { id, modelID }, toolNames)).toBe(expected)
            expect(toolNames.sort()).toEqual(["edit", "glob", "grep", "patch", "read", "shell", "write"])
          }),
        { discard: true },
      )
    }),
  )

  it.effect("lists models once per step across prompt and identity plugins", () =>
    Effect.gen(function* () {
      const catalog = yield* Provider.Service
      const hooks = yield* PluginHooks.Service
      const baseHost = yield* makeHost
      let listCalls = 0
      const pluginHost = {
        ...baseHost,
        model: {
          ...baseHost.model,
          list: (input?: Parameters<typeof baseHost.model.list>[0]) =>
            Effect.sync(() => {
              listCalls += 1
            }).pipe(Effect.andThen(baseHost.model.list(input))),
        },
      }
      yield* catalog.transform((editor) => {
        editor.models.update(Provider.ID.make("test"), Model.ID.make("meta/muse-spark-1.1"), (model) => {
          model.name = "Muse Spark"
        })
      })
      yield* Effect.forEach(OptimizePlugin.Plugins, (plugin) => plugin.effect(pluginHost), { discard: true })
      yield* IdentityPlugin.Plugin.effect(pluginHost)

      const named = context("meta/muse-spark-1.1")
      yield* hooks.trigger("session", "context", named)
      expect(listCalls).toBe(1)
      expect(named.system.map((part) => part.text)).toEqual([
        `${fallback}\n\n${SessionSystemPrompt.render(PROMPT_META, Object.keys(named.tools))}`,
        IdentityPlugin.identity({ name: "Muse Spark", ref: named.model }),
      ])

      const unknown = context("unknown-gpt-5")
      yield* hooks.trigger("session", "compaction", unknown)
      expect(listCalls).toBe(2)
      expect(unknown.system.map((part) => part.text)).toEqual([
        SessionSystemPrompt.render(PROMPT_GPT, Object.keys(unknown.tools)),
        IdentityPlugin.identity({ name: "unknown-gpt-5", ref: unknown.model }),
      ])
    }),
  )

  it.effect("gates question guidance on question tool availability across override and append prompts", () =>
    Effect.gen(function* () {
      const catalog = yield* Provider.Service
      const hooks = yield* PluginHooks.Service
      const pluginHost = yield* makeHost
      const ids = [
        "gpt-5",
        "gpt-6.2-sol",
        "gpt-6-astra",
        "gpt-6.3-astra",
        "trinity",
        "claude-sonnet-4",
        "kimi-k2",
        "meta/muse-spark-1.1",
        "muse-ember-1.1",
      ]
      yield* catalog.transform((editor) => {
        for (const id of ids) editor.models.update(Provider.ID.make("test"), Model.ID.make(id), () => {})
      })
      yield* Effect.forEach(OptimizePlugin.Plugins, (plugin) => plugin.effect(pluginHost), { discard: true })

      const withTools = (id: string, toolNames: string[]): SessionHooks["context"] => ({
        ...context(id, SessionSystemPrompt.make(toolNames)),
        tools: Object.fromEntries(toolNames.map((name) => [name, { description: name, input: { type: "object" } }])),
      })

      yield* Effect.forEach(
        ids,
        (id) =>
          Effect.gen(function* () {
            const withQuestion = withTools(id, ["execute", "question"])
            yield* hooks.trigger("session", "context", withQuestion)
            expect(withQuestion.system[0]?.text).toContain("use the `question` tool instead of asking in plain text")
            expect(withQuestion.system[0]?.text).not.toContain("${OPENCODE_TOOL_GUIDANCE}")

            const withoutQuestion = withTools(id, ["execute"])
            yield* hooks.trigger("session", "context", withoutQuestion)
            expect(withoutQuestion.system[0]?.text).not.toMatch(/`?question`? tool/i)
            expect(withoutQuestion.system[0]?.text).not.toContain("${OPENCODE_TOOL_GUIDANCE}")
          }),
        { discard: true },
      )
    }),
  )
})
