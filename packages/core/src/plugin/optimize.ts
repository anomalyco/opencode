export * as OptimizePlugin from "./optimize.js"

import { define, type Context } from "@opencode/plugin/effect/plugin"
import type { SessionHooks } from "@opencode/plugin/effect/session"
import { Model } from "@opencode/schema/model"
import { Effect } from "effect"
import { SessionSystemPrompt } from "../session/system-prompt.js"

import PROMPT_GPT from "./system-prompt/gpt.txt"
import PROMPT_GPT_6_2 from "./system-prompt/gpt-6.2.txt"
import PROMPT_ASTRA from "./system-prompt/gpt-astra.txt"
import PROMPT_META from "./system-prompt/meta.txt"
import PROMPT_TRINITY from "./system-prompt/trinity.txt"
import PROMPT_ANTHROPIC from "./system-prompt/anthropic.txt"

const GPT_6_2 = ["gpt-6.2", "gpt-6-2", "gpt-62", "gpt-latest", "gpt-sol-latest", "gpt-astra-latest", "gpt-terra-latest"]

interface Rule {
  readonly id: string
  readonly mode: "override" | "append"
  readonly select: (modelID: string) => string | undefined
}

const OPENAI_RULE: Rule = {
  id: "opencode.prompt.openai",
  mode: "override",
  select: (raw) => {
    const id = raw.toLowerCase()
    // Derived from Codex's prompts, where GPT-6.2 Sol and Astra share the same core instructions.
    if (GPT_6_2.some((prefix) => id.includes(prefix))) return PROMPT_GPT_6_2
    if (!id.includes("gpt")) return undefined
    return id.includes("astra") ? PROMPT_ASTRA : PROMPT_GPT
  },
}

const ANTHROPIC_RULE: Rule = {
  id: "opencode.prompt.anthropic",
  mode: "append",
  select: (raw) => (raw.toLowerCase().includes("claude") ? PROMPT_ANTHROPIC : undefined),
}

const ARCEE_RULE: Rule = {
  id: "opencode.prompt.arcee",
  mode: "override",
  select: (raw) => (raw.toLowerCase().includes("trinity") ? PROMPT_TRINITY : undefined),
}

const META_RULE: Rule = {
  id: "opencode.prompt.meta",
  mode: "append",
  select: (raw) => (raw.toLowerCase().includes("muse") ? PROMPT_META : undefined),
}

const RULES: ReadonlyArray<Rule> = [OPENAI_RULE, ANTHROPIC_RULE, ARCEE_RULE, META_RULE]

/** Pure equivalent of the built-in OptimizePlugin hooks for read-only prompt reconstruction. */
export function apply(baseText: string, modelID: string, tools: readonly string[]): string {
  let text = baseText
  for (const rule of RULES) {
    const template = rule.select(modelID)
    if (!template) continue
    const rendered = SessionSystemPrompt.render(template, [...tools])
    text = rule.mode === "append" ? `${text}\n\n${rendered}` : rendered
  }
  return text
}

const fromRule = (rule: Rule) => make(rule.id, (model) => rule.select(model.id), rule.mode)

export const OpenAIPlugin = fromRule(OPENAI_RULE)
export const AnthropicPlugin = fromRule(ANTHROPIC_RULE)
export const ArceePlugin = fromRule(ARCEE_RULE)
export const MetaPlugin = fromRule(META_RULE)

export const Plugins = [OpenAIPlugin, AnthropicPlugin, ArceePlugin, MetaPlugin] as const

const models = new WeakMap<SessionHooks["context"], Model.Info>()

export const resolveModel = (ctx: Context, event: SessionHooks["context"]) =>
  Effect.gen(function* () {
    const cached = models.get(event)
    if (cached?.providerID === event.model.providerID && cached.id === event.model.id) return cached
    const model: Model.Info =
      (yield* ctx.model.list()).data.find(
        (model) => model.providerID === event.model.providerID && model.id === event.model.id,
      ) ?? Model.Info.default(event.model.providerID, event.model.id)
    models.set(event, model)
    return model
  })

function make(
  id: string,
  optimize: (model: Model.Info) => string | undefined,
  mode: "override" | "append" = "override",
) {
  return define({
    id,
    effect: Effect.fn(`OptimizePlugin.${id}`)(function* (ctx) {
      const hook = (event: SessionHooks["context"]) =>
        Effect.gen(function* () {
          const model = yield* resolveModel(ctx, event)
          const template = optimize(model)
          if (!template) return
          if ((yield* ctx.agent.get({ agentID: event.agent })).data.system) return
          const system = event.system[0]
          if (!system) return
          const rendered = SessionSystemPrompt.render(template, Object.keys(event.tools))
          const text = mode === "append" ? `${system.text}\n\n${rendered}` : rendered
          event.system[0] = { ...system, text }
        }).pipe(Effect.catch(() => Effect.void))
      yield* ctx.session.hook("context", hook)
      yield* ctx.session.hook("compaction", hook)
      yield* ctx.session.hook("generate", hook)
    }),
  })
}
