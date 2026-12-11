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

type PromptModel = { readonly id: string; readonly modelID?: string }

const rules: Array<{
  readonly optimize: (id: string) => string | undefined
  readonly mode: "override" | "append"
}> = []
export const OpenAIPlugin = make("opencode.prompt.openai", (id) => {
  // Derived from Codex's prompts, where GPT-6.2 Sol and Astra share the same core instructions.
  if (GPT_6_2.some((prefix) => id.includes(prefix))) return PROMPT_GPT_6_2
  if (!id.includes("gpt")) return undefined
  return id.includes("astra") ? PROMPT_ASTRA : PROMPT_GPT
})

export const AnthropicPlugin = make(
  "opencode.prompt.anthropic",
  (id) => (id.includes("claude") ? PROMPT_ANTHROPIC : undefined),
  "append",
)

export const ArceePlugin = make("opencode.prompt.arcee", (id) => (id.includes("trinity") ? PROMPT_TRINITY : undefined))
export const MetaPlugin = make(
  "opencode.prompt.meta",
  (id) => (id.includes("muse") ? PROMPT_META : undefined),
  "append",
)

export const Plugins = [OpenAIPlugin, AnthropicPlugin, ArceePlugin, MetaPlugin] as const

/** Pure single-source-of-truth prompt transform matching the registered `make()` plugins above. */
export function apply(base: string, model: PromptModel, toolNames: readonly string[]): string {
  const id = promptID(model)
  let text = base
  for (const rule of rules) {
    const template = rule.optimize(id)
    if (!template) continue
    const rendered = SessionSystemPrompt.render(template, [...toolNames])
    text = rule.mode === "append" ? `${text}\n\n${rendered}` : rendered
  }
  return text
}

function promptID(model: PromptModel): string {
  const id = model.id.toLowerCase()
  // Keep existing catalog matches and select one ID for all prompt plugins.
  if (model.modelID === undefined || model.modelID === model.id || rules.some((rule) => rule.optimize(id))) return id
  return model.modelID.toLowerCase()
}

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

function make(id: string, optimize: (id: string) => string | undefined, mode: "override" | "append" = "override") {
  rules.push({ optimize, mode })
  return define({
    id,
    effect: Effect.fn(`OptimizePlugin.${id}`)(function* (ctx) {
      const hook = (event: SessionHooks["context"]) =>
        Effect.gen(function* () {
          const model = yield* resolveModel(ctx, event)
          const template = optimize(promptID(model))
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
