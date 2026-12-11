export * as Variant from "./variant.js"

import { ConfigProvider } from "@opencode/schema/config/provider"
import { AISDKNative } from "./aisdk-native.js"
import { Model } from "./model.js"
import { Provider } from "./provider.js"

export type Support =
  | { readonly type: "effort"; readonly values?: readonly string[] }
  | { readonly type: "toggle" }
  | { readonly type: "budget_tokens"; readonly min?: number; readonly max?: number }

/** Reasoning controls in models.dev v2's shape, where `default` is the provider default rather than a variant. */
export function supports(reasoning: ConfigProvider.Reasoning): readonly Support[] {
  if (!reasoning.supported) return []
  return [
    ...(reasoning.toggle ? [{ type: "toggle" as const }] : []),
    ...(reasoning.effort
      ? [{ type: "effort" as const, values: reasoning.effort.filter((value) => value !== "default") }]
      : []),
    ...(reasoning.budget ? [{ type: "budget_tokens" as const, ...reasoning.budget }] : []),
  ]
}

type Variants = Model.Info["variants"]
type Overlay = Omit<Variants[number], "id">

type Protocol = (model: Model.Info, support: Support, supports?: readonly Support[]) => Variants

export function resolve(model: Model.Info, supports: readonly Support[] = [{ type: "effort" }]): Variants {
  const protocol = model.package === undefined ? undefined : PROTOCOLS.get(model.package)
  if (!protocol) return []
  const toggle = supports.some((support) => support.type === "toggle")
    ? protocol(model, { type: "toggle" }, supports)
    : []
  const effort = supports.find((support) => support.type === "effort")
  const budget = supports.find((support) => support.type === "budget_tokens")
  const main = effort ? protocol(model, effort, supports) : budget ? protocol(model, budget, supports) : toggle
  const variants = [...toggle.filter((variant) => variant.id === "none"), ...main]
  return variants.filter((variant, index) => variants.findIndex((other) => other.id === variant.id) === index)
}

const EFFORTS = ["low", "medium", "high"]
const ENCRYPTED_REASONING = ["reasoning.encrypted_content"]
const ADAPTIVE_THINKING = { type: "adaptive", display: "summarized" }
const ANTHROPIC_OUTPUT_TOKEN_MAX = 32_000
// Alibaba thinking budget variants stay under 64k instead of reaching the model's whole output limit.
const ALIBABA_THINKING_BUDGET_MAX = 64_000

const variant = (id: string, overlay: Overlay): Variants[number] => ({ id: Model.VariantID.make(id), ...overlay })

const efforts = (values: readonly string[], spell: (effort: string) => Overlay): Variants =>
  values.map((effort) => variant(effort, spell(effort)))

const toggle = (off: Overlay, on: Overlay): Variants => [variant("none", off), variant("thinking", on)]

// Providers disagree on how they spell two intents: switching thinking on or off, and setting an effort level. These
// name the common spellings, so each protocol below reads as its own dialect instead of repeating a shape.
const thinking = (type: "disabled" | "enabled" | "adaptive", extra: Record<string, unknown> = {}): Overlay => ({
  settings: { thinking: { type, ...extra } },
})
const thinkingBudget = (tokens: number): Overlay => thinking("enabled", { budgetTokens: tokens })
const thinkingBody = (type: "disabled" | "enabled"): Overlay => ({ body: { thinking: { type } } })
const reasoningEffort = (effort: string): Overlay => ({ settings: { reasoningEffort: effort } })
const reasoningEnabled = (enabled: boolean): Overlay => ({ settings: { reasoning: { enabled } } })
const enableThinking = (enabled: boolean): Overlay => ({ settings: { enableThinking: enabled } })
const chatTemplate = (kwargs: Record<string, unknown>): Overlay => ({ body: { chat_template_kwargs: kwargs } })
const templateToggle = (key: string): Variants => toggle(chatTemplate({ [key]: false }), chatTemplate({ [key]: true }))

function budgets(
  model: Model.Info,
  support: Extract<Support, { type: "budget_tokens" }>,
  spell: (tokens: number) => Overlay,
  ceiling = model.limit.output,
): Variants {
  const maximum = Math.min(support.max ?? ceiling - 1, model.limit.output - 1, ceiling - 1)
  if (maximum <= 0) return []
  const high = Math.min(Math.max(support.min ?? 0, Math.floor((maximum + 1) / 2)), maximum)
  return [variant("high", spell(high)), variant("max", spell(maximum))]
}

const modelID = (model: Model.Info) => model.modelID ?? model.id

function claudeInfo(model: Model.Info) {
  const id = modelID(model)
  const familyFirst = /(?:claude-)?(opus|sonnet|haiku|fable|mythos)-(\d+)(?:[.-](\d+))?/i.exec(id)
  const versionFirst = /claude-(\d+)(?:[.-](\d+))?-(opus|sonnet|haiku|fable|mythos)/i.exec(id)
  const family = (familyFirst?.[1] ?? versionFirst?.[3])?.toLowerCase()
  const major = Number(familyFirst?.[2] ?? versionFirst?.[1])
  const minor = Number(familyFirst?.[3] ?? versionFirst?.[2] ?? 0)
  return {
    family,
    major,
    minor,
    manual: (major === 3 && minor === 7) || (major === 4 && minor < 6),
    always: family === "fable" || family === "mythos" || id.toLowerCase().includes("mythos-preview"),
  }
}

function manualThinking(model: Model.Info): Overlay | undefined {
  const tokens = Math.min(16_000, model.limit.output - 1)
  if (tokens < 1024) return
  return thinkingBudget(tokens)
}

const openaiChat: Protocol = (_, support) => {
  if (support.type !== "effort") return []
  return efforts(support.values ?? EFFORTS, reasoningEffort)
}

// Vertex MaaS models switch thinking through the chat template. DeepSeek names the flag `thinking`; the
// others (GLM, Gemma) use `enable_thinking`.
const vertexChat: Protocol = (model, support) => {
  if (support.type !== "toggle") return openaiChat(model, support)
  return templateToggle(modelID(model).toLowerCase().includes("deepseek") ? "thinking" : "enable_thinking")
}

const responsesEffort = (effort: string): Overlay => ({
  settings: { reasoningEffort: effort, reasoningSummary: "auto", include: ENCRYPTED_REASONING },
})

const openaiResponses: Protocol = (_, support) => {
  if (support.type !== "effort") return []
  return efforts(support.values ?? ["none", "minimal", ...EFFORTS, "xhigh"], responsesEffort)
}

const openResponses: Protocol = (_, support) => {
  if (support.type !== "effort") return []
  return efforts(support.values ?? EFFORTS, responsesEffort)
}

const googleInteractions: Protocol = (_, support, supports) => {
  // Budget models such as Gemini 2.5 do not accept "minimal" as an off switch.
  if (support.type === "toggle" && supports?.every((support) => support.type === "toggle"))
    return toggle(
      { settings: { thinkingLevel: "minimal" } },
      { settings: { thinkingLevel: "high", thinkingSummaries: "auto" } },
    )
  if (support.type !== "effort") return []
  return efforts(support.values ?? EFFORTS, (effort) => ({
    settings: { thinkingLevel: effort, thinkingSummaries: "auto" },
  }))
}

const googleInteractionsImages: Protocol = (_, support, supports) => {
  if (support.type === "toggle" && supports?.every((support) => support.type === "toggle"))
    return toggle(
      { settings: { generation_config: { thinking_level: "minimal" } } },
      { settings: { generation_config: { thinking_level: "high" } } },
    )
  if (support.type !== "effort") return []
  return efforts(support.values ?? EFFORTS, (effort) => ({
    settings: { generation_config: { thinking_level: effort } },
  }))
}

const cloudflareAIGateway: Protocol = (model, support) => {
  const id = modelID(model)
  if (id.startsWith("openai/")) return openaiResponses(model, support)
  if (id.startsWith("anthropic/")) return anthropicMessages(model, support)
  return openaiChat(model, support)
}

const deepseekChat: Protocol = (_, support) => {
  switch (support.type) {
    case "effort":
      return efforts(support.values ?? ["low", "high", "max"], (effort) =>
        effort === "none" ? thinkingBody("disabled") : { ...reasoningEffort(effort), ...thinkingBody("enabled") },
      )
    case "toggle":
      return toggle(thinkingBody("disabled"), thinkingBody("enabled"))
    case "budget_tokens":
      return []
  }
}

const nvidiaChat: Protocol = (model, support) => {
  const id = modelID(model).toLowerCase()
  if (id.includes("deepseek-v4")) {
    if (support.type === "toggle") return templateToggle("thinking")
    if (support.type !== "effort") return []
    return efforts(support.values ?? ["none", "high", "max"], (effort) =>
      effort === "none"
        ? chatTemplate({ thinking: false })
        : chatTemplate({ thinking: true, reasoning_effort: effort }),
    )
  }
  if (id.includes("kimi-k2.6") || id.includes("kimi-k2-6")) return templateToggle("thinking")
  if (id.includes("kimi-k3")) {
    if (support.type === "toggle") return templateToggle("thinking")
    if (support.type !== "effort") return []
    return efforts(support.values ?? ["low", "high", "max"], reasoningEffort)
  }
  if (id.includes("minimax-m3"))
    return toggle(chatTemplate({ thinking_mode: "disabled" }), chatTemplate({ thinking_mode: "enabled" }))
  if (id.includes("glm"))
    return toggle(
      chatTemplate({ enable_thinking: false }),
      chatTemplate({ enable_thinking: true, clear_thinking: false }),
    )
  const toggleOnly = id.includes("qwen") || id.includes("gemma") || id.includes("nemotron")
  switch (support.type) {
    case "effort":
      return toggleOnly && support.values === undefined ? templateToggle("enable_thinking") : openaiChat(model, support)
    case "toggle":
      return templateToggle("enable_thinking")
    case "budget_tokens":
      return budgets(model, support, (tokens) => ({
        body: { chat_template_kwargs: { enable_thinking: true }, reasoning_budget: tokens },
      }))
  }
}

// Workers AI ignores or rejects `reasoning_effort: "none"` on most models. Kimi's chat template reads
// `thinking`; the others read `enable_thinking`, so both are sent.
const workersAITemplate = (enabled: boolean): Overlay => ({
  body: { chat_template_kwargs: { enable_thinking: enabled, thinking: enabled } },
})

const workersAIChat: Protocol = (_, support) => {
  switch (support.type) {
    case "effort":
      return efforts(support.values ?? EFFORTS, (effort) =>
        effort === "none" ? workersAITemplate(false) : reasoningEffort(effort),
      )
    case "toggle":
      return toggle(workersAITemplate(false), workersAITemplate(true))
    case "budget_tokens":
      return []
  }
}

const basetenTemplate = (enable_thinking: boolean): Overlay => ({
  body: { chat_template_args: { enable_thinking } },
})

const basetenChat: Protocol = (model, support) => {
  const id = modelID(model).toLowerCase()
  switch (support.type) {
    case "effort": {
      const glm = id.includes("glm-5.2") || id.includes("glm-5-2") || id.includes("glm-5p2")
      return efforts(support.values ?? EFFORTS, (effort) => ({
        ...reasoningEffort(effort),
        ...(glm ? basetenTemplate(effort !== "none") : {}),
        ...(id.includes("deepseek-v4-pro-0813") && effort !== "none" ? thinkingBody("enabled") : {}),
      }))
    }
    case "toggle":
      return toggle(basetenTemplate(false), basetenTemplate(true))
    case "budget_tokens":
      return []
  }
}

const deepinfraChat: Protocol = (model, support) => {
  if (/kimi[-.]?k2[.-]7-code/i.test(modelID(model))) return []
  switch (support.type) {
    case "effort":
      return efforts(support.values ?? EFFORTS, reasoningEffort)
    case "toggle":
      return toggle({ body: { reasoning: { enabled: false } } }, { body: { reasoning: { enabled: true } } })
    case "budget_tokens":
      return []
  }
}

const openaiCompatible: Protocol = (model, support) => {
  if (model.providerID === "nvidia") return nvidiaChat(model, support)
  return openaiChat(model, support)
}

const veniceChat: Protocol = (_, support) => {
  if (support.type === "effort") return efforts(support.values ?? EFFORTS, reasoningEffort)
  if (support.type === "toggle") return toggle(reasoningEnabled(false), reasoningEnabled(true))
  return []
}

const moonshotChat: Protocol = (model, support) => {
  const id = modelID(model).toLowerCase()
  const toggleable = id.includes("k2.5") || id.includes("k2-5") || id.includes("k2.6") || id.includes("k2-6")
  const fixed = id.includes("k2-thinking") || id.includes("k2.7-code") || id.includes("k2-7-code")
  if (fixed) return []
  if (toggleable && (support.type === "toggle" || (support.type === "effort" && support.values === undefined)))
    return toggle(thinking("disabled"), thinking("enabled"))
  if (toggleable || support.type !== "effort") return []
  return efforts(support.values ?? ["low", "high", "max"], reasoningEffort)
}

const alibabaChat: Protocol = (model, support) => {
  const id = modelID(model).toLowerCase()
  const fixed =
    id.includes("-thinking") || id.includes("qwq") || id.includes("deepseek-r1") || id.includes("minimax-m2")
  switch (support.type) {
    case "effort": {
      if (fixed && support.values === undefined) return []
      const hosted = id.includes("glm") || id.includes("deepseek")
      const values = support.values ?? (hosted ? ["high", "max"] : ["low", "medium", "xhigh"])
      return efforts(values, (effort) =>
        effort === "none" ? enableThinking(false) : { settings: { enableThinking: true, reasoningEffort: effort } },
      )
    }
    case "toggle":
      return toggle(enableThinking(false), enableThinking(true))
    case "budget_tokens":
      return budgets(
        model,
        support,
        (tokens) => ({ settings: { enableThinking: true, thinkingBudget: tokens } }),
        ALIBABA_THINKING_BUDGET_MAX,
      )
  }
}

const zaiChat: Protocol = (model, support) => {
  const id = modelID(model).toLowerCase()
  const version = /glm-?(\d+)(?:(?:[.-]|p)(\d+))?/.exec(id)
  const major = Number(version?.[1])
  const minor = Number(version?.[2] ?? 0)
  const coding = model.package?.includes("zai-coding-plan") ?? false
  const latest = coding || !Number.isFinite(major) || major > 5 || (major === 5 && minor >= 3)
  const effort = major === 5 && minor === 2
  if (support.type === "toggle" || (!latest && !effort && support.type === "effort" && support.values === undefined)) {
    if (latest) return []
    return toggle(thinking("disabled"), thinking("enabled", { clear_thinking: false }))
  }
  if (support.type !== "effort") return []
  return efforts(support.values ?? (latest ? ["low", "high", "max"] : ["high", "max"]), (value) => {
    if (value === "none" || value === "minimal") return thinking("disabled")
    return { settings: { thinking: { type: "enabled", clear_thinking: false }, reasoningEffort: value } }
  })
}

const anthropicMessages: Protocol = (model, support) => {
  const info = claudeInfo(model)
  const opus45 = info.family === "opus" && info.major === 4 && info.minor === 5
  switch (support.type) {
    case "effort": {
      if (info.manual && !opus45) return anthropicMessages(model, { type: "budget_tokens", min: 1024 })
      const enabled = opus45 ? manualThinking(model) : { settings: { thinking: ADAPTIVE_THINKING } }
      if (!enabled) return []
      const defaults = info.major === 4 && info.minor === 6 ? [...EFFORTS, "max"] : [...EFFORTS, "xhigh", "max"]
      const values = (support.values ?? defaults).filter((effort) => !info.always || effort !== "none")
      return efforts(values, (effort) =>
        effort === "none" ? thinking("disabled") : { settings: { ...enabled.settings, effort } },
      )
    }
    case "toggle": {
      if (info.always) return []
      const enabled = info.manual ? manualThinking(model) : { settings: { thinking: ADAPTIVE_THINKING } }
      if (!enabled) return []
      return toggle(thinking("disabled"), enabled)
    }
    case "budget_tokens":
      return budgets(model, support, thinkingBudget, ANTHROPIC_OUTPUT_TOKEN_MAX)
  }
}

const minimaxMessages: Protocol = (model, support) => {
  if (/minimax[-.]?m2(?:[.-]|$)/i.test(modelID(model))) return []
  const configurable = support.type === "toggle" || (support.type === "effort" && support.values === undefined)
  if (!configurable) return []
  return toggle(thinking("disabled"), thinking("adaptive"))
}

const moonshotMessages: Protocol = (model, support) => {
  if (support.type !== "effort" || /kimi[-.]?k2/i.test(modelID(model))) return []
  return efforts(support.values ?? ["low", "high", "max"], (effort) => ({ settings: { effort } }))
}

const alibabaMessages: Protocol = (model, support) => {
  const id = modelID(model).toLowerCase()
  switch (support.type) {
    case "effort": {
      const hosted = id.includes("glm") || id.includes("deepseek")
      const values = support.values ?? (hosted ? ["high", "max"] : ["low", "medium", "xhigh"])
      return efforts(values, (effort) =>
        effort === "none" ? thinking("disabled") : { settings: { ...thinking("enabled").settings, effort } },
      )
    }
    case "toggle":
      return toggle(thinking("disabled"), thinking("enabled"))
    case "budget_tokens":
      return budgets(model, support, thinkingBudget, ALIBABA_THINKING_BUDGET_MAX)
  }
}

const zaiMessages: Protocol = (model, support) => {
  const id = modelID(model).toLowerCase()
  const forced = id.includes("glm-5.3") || id.includes("glm-5-3") || id.includes("glm-5p3")
  switch (support.type) {
    case "effort":
      return efforts(support.values ?? (forced ? ["low", "high", "max"] : ["high", "max"]), (effort) => ({
        settings: {
          ...thinking(effort === "none" || effort === "minimal" ? "disabled" : "enabled").settings,
          effort,
        },
      }))
    case "toggle":
      return forced ? [] : toggle(thinking("disabled"), thinking("enabled"))
    case "budget_tokens":
      return []
  }
}

const gemini: Protocol = (model, support) => {
  switch (support.type) {
    case "effort":
      return efforts(support.values ?? EFFORTS, (effort) => ({
        settings: { thinkingConfig: { includeThoughts: true, thinkingLevel: effort } },
      }))
    case "toggle":
      return toggle(
        { settings: { thinkingConfig: { includeThoughts: false, thinkingBudget: 0 } } },
        { settings: { thinkingConfig: { includeThoughts: true, thinkingBudget: -1 } } },
      )
    case "budget_tokens":
      return budgets(model, support, (tokens) => ({
        settings: { thinkingConfig: { includeThoughts: true, thinkingBudget: tokens } },
      }))
  }
}

const openrouter: Protocol = (model, support) => {
  switch (support.type) {
    case "effort":
      return efforts(support.values ?? EFFORTS, (effort) => ({ settings: { reasoning: { effort } } }))
    case "toggle":
      return toggle(reasoningEnabled(false), reasoningEnabled(true))
    case "budget_tokens":
      return budgets(model, support, (tokens) => ({ settings: { reasoning: { max_tokens: tokens } } }))
  }
}

const bedrockConverse: Protocol = (model, support) => {
  const id = modelID(model)
  const claude = id.includes("anthropic")
  const fields = (fields: Record<string, unknown>): Overlay => ({ body: { additionalModelRequestFields: fields } })
  switch (support.type) {
    case "effort":
      return efforts(support.values ?? EFFORTS, (effort) => {
        if (claude)
          return fields({
            ...(claudeInfo(model).manual ? {} : { thinking: ADAPTIVE_THINKING }),
            output_config: { effort },
          })
        if (id.includes("openai.gpt-oss")) return fields({ reasoning_effort: effort })
        if (id.includes("openai.") || id.includes("xai.")) return fields({ reasoning: { effort } })
        return fields({ reasoningConfig: { type: "enabled", maxReasoningEffort: effort } })
      })
    case "toggle":
      return claude
        ? toggle(fields({ thinking: { type: "disabled" } }), fields({ thinking: ADAPTIVE_THINKING }))
        : toggle(fields({ reasoningConfig: { type: "disabled" } }), fields({ reasoningConfig: { type: "enabled" } }))
    case "budget_tokens":
      return budgets(
        model,
        support,
        // Claude's budget is a typed setting so the protocol can fit it under the output limit.
        claude ? thinkingBudget : (tokens) => fields({ reasoningConfig: { type: "enabled", budgetTokens: tokens } }),
        claude ? ANTHROPIC_OUTPUT_TOKEN_MAX : model.limit.output,
      )
  }
}

const cohere: Protocol = (model, support) => {
  switch (support.type) {
    case "effort":
      return []
    case "toggle":
      return toggle(thinking("disabled"), thinking("enabled"))
    case "budget_tokens":
      return budgets(model, support, (tokens) => thinking("enabled", { tokenBudget: tokens }))
  }
}

const vercelGateway: Protocol = (model, support) => {
  const id = modelID(model)
  if (id.startsWith("openai/gpt-")) return openaiResponses(model, support)
  if (id.startsWith("spacexai/grok-")) return openResponses(model, support)
  return vercelMessages(model, support)
}

const vercelResponses: Protocol = (model, support) =>
  modelID(model).startsWith("openai/gpt-") ? openaiResponses(model, support) : openResponses(model, support)

const vercelMessages: Protocol = (model, support) =>
  modelID(model).startsWith("anthropic/") ? anthropicMessages(model, support) : vercelChat(model, support)

const vercelChat: Protocol = (model, support) => {
  switch (support.type) {
    case "effort":
      return openaiChat(model, support)
    case "toggle":
      return toggle(thinking("disabled"), thinking("adaptive"))
    case "budget_tokens":
      return budgets(
        model,
        support,
        thinkingBudget,
        modelID(model).startsWith("alibaba/") ? ALIBABA_THINKING_BUDGET_MAX : model.limit.output,
      )
  }
}

const sapAICore: Protocol = (model, support) => {
  const id = modelID(model)
  const sap = (modelParams: Record<string, unknown>): Overlay => ({ settings: { modelParams } })
  switch (support.type) {
    case "effort":
      return efforts(support.values ?? EFFORTS, (effort) => {
        if (id.includes("anthropic"))
          return sap({
            additionalModelRequestFields: {
              ...(claudeInfo(model).manual ? {} : { thinking: ADAPTIVE_THINKING }),
              output_config: { effort },
            },
          })
        if (id.includes("gemini")) return sap({ thinkingConfig: { includeThoughts: true, thinkingLevel: effort } })
        if (id.includes("amazon--nova")) return sap({ additionalModelRequestFields: { output_config: { effort } } })
        return sap({ reasoning_effort: effort })
      })
    case "toggle":
      if (id.includes("gemini"))
        return toggle(
          sap({ thinkingConfig: { includeThoughts: false, thinkingBudget: 0 } }),
          sap({ thinkingConfig: { includeThoughts: true, thinkingBudget: -1 } }),
        )
      if (id.includes("cohere"))
        return toggle(sap({ thinking: { type: "disabled" } }), sap({ thinking: { type: "enabled" } }))
      if (id.includes("amazon--nova"))
        return toggle(
          sap({ additionalModelRequestFields: { thinking: { type: "disabled" } } }),
          sap({ additionalModelRequestFields: { thinking: { type: "enabled" } } }),
        )
      if (id.includes("anthropic"))
        return toggle(
          sap({ additionalModelRequestFields: { thinking: { type: "disabled" } } }),
          sap({ additionalModelRequestFields: { thinking: ADAPTIVE_THINKING } }),
        )
      return []
    case "budget_tokens":
      if (id.includes("anthropic"))
        return budgets(
          model,
          support,
          (tokens) => sap({ additionalModelRequestFields: { thinking: { type: "enabled", budget_tokens: tokens } } }),
          ANTHROPIC_OUTPUT_TOKEN_MAX,
        )
      if (id.includes("gemini"))
        return budgets(model, support, (tokens) =>
          sap({ thinkingConfig: { includeThoughts: true, thinkingBudget: tokens } }),
        )
      if (id.includes("cohere"))
        return budgets(model, support, (tokens) => sap({ thinking: { type: "enabled", token_budget: tokens } }))
      return []
  }
}

// gitlab-ai-provider reads `providerOptions.gitlab.thinking` (Anthropic) and
// `providerOptions.gitlab.reasoningEffort` (OpenAI Chat and Responses). Its adaptive
// thinking config carries the effort inline and always requests summarized display.
const gitlabAnthropic: Protocol = (model, support) => {
  const info = claudeInfo(model)
  const adaptive = (effort: string): Overlay => thinking("adaptive", { effort })
  switch (support.type) {
    case "effort": {
      if (info.manual) return gitlabAnthropic(model, { type: "budget_tokens", min: 1024 })
      const defaults = info.major === 4 && info.minor === 6 ? [...EFFORTS, "max"] : [...EFFORTS, "xhigh", "max"]
      return efforts(support.values ?? defaults, (effort) =>
        effort === "none" ? thinking("disabled") : adaptive(effort),
      )
    }
    case "toggle": {
      if (info.always) return []
      const enabled = info.manual ? manualThinking(model) : adaptive("high")
      if (!enabled) return []
      return toggle(thinking("disabled"), enabled)
    }
    case "budget_tokens":
      return budgets(model, support, thinkingBudget, ANTHROPIC_OUTPUT_TOKEN_MAX)
  }
}

const gitlab: Protocol = (model, support) => {
  const id = modelID(model).toLowerCase()
  if (id.startsWith("duo-workflow")) return []
  if (claudeInfo(model).family) return gitlabAnthropic(model, support)
  if (id.includes("gpt") || id.includes("codex")) return openaiChat(model, support)
  return []
}

// Every package that reaches a protocol, grouped by the protocol that spells its variants. The same protocol serves
// a provider's native package, its API-specific routes, and the AI SDK packages that keep models.dev's shape.
const PROTOCOLS = new Map(
  (
    [
      [
        openaiResponses,
        [
          "@opencode/ai/providers/openai",
          "@opencode/ai/providers/openai/responses",
          "@opencode/ai/providers/azure",
          "@opencode/ai/providers/azure/responses",
          "@opencode/ai/providers/amazon-bedrock/mantle",
          "@opencode/ai/providers/amazon-bedrock/mantle/responses",
          "@opencode/ai/providers/alibaba/responses",
          "@opencode/ai/providers/meta",
          "@opencode/ai/providers/meta/responses",
          "@opencode/ai/providers/minimax/responses",
          "@opencode/ai/providers/moonshot/responses",
          "@opencode/ai/providers/zai-coding-plan/responses",
        ],
      ],
      [
        openResponses,
        [
          "@opencode/ai/providers/openai-compatible/responses",
          "@opencode/ai/providers/openai-compatible-responses",
          "@opencode/ai/providers/google-vertex/responses",
          "@opencode/ai/providers/xai",
          "@opencode/ai/providers/digitalocean/responses",
          "@opencode/ai/providers/openrouter/responses",
          "@opencode/ai/providers/venice/responses",
        ],
      ],
      [
        openaiChat,
        [
          "@opencode/ai/providers/openai/chat",
          "@opencode/ai/providers/azure/chat",
          "@opencode/ai/providers/amazon-bedrock/mantle/chat",
          "@opencode/ai/providers/cerebras",
          "@opencode/ai/providers/cohere/chat",
          "@opencode/ai/providers/digitalocean",
          "@opencode/ai/providers/fireworks",
          "@opencode/ai/providers/groq",
          "@opencode/ai/providers/meta/chat",
          "@opencode/ai/providers/minimax/chat",
          "@opencode/ai/providers/mistral",
          "@opencode/ai/providers/google-vertex/mistral",
          "@opencode/ai/providers/togetherai",
        ],
      ],
      [
        anthropicMessages,
        [
          "@opencode/ai/providers/anthropic",
          "@opencode/ai/providers/anthropic-compatible",
          "@opencode/ai/providers/amazon-bedrock/mantle/messages",
          "@opencode/ai/providers/azure/messages",
          "@opencode/ai/providers/google-vertex/messages",
          "@opencode/ai/providers/google-vertex-messages",
          "@opencode/ai/providers/meta/messages",
        ],
      ],
      [
        gemini,
        [
          "@opencode/ai/providers/google",
          "@opencode/ai/providers/google-vertex",
          "@opencode/ai/providers/google-vertex/gemini",
          "@opencode/ai/providers/google/images",
          "@opencode/ai/providers/google-vertex/images",
        ],
      ],
      [
        zaiChat,
        [
          "@opencode/ai/providers/zai",
          "@opencode/ai/providers/zai/chat",
          "@opencode/ai/providers/zai-coding-plan",
          "@opencode/ai/providers/zai-coding-plan/chat",
        ],
      ],
      [
        googleInteractions,
        ["@opencode/ai/providers/google/interactions", "@opencode/ai/providers/google-vertex/interactions"],
      ],
      [
        googleInteractionsImages,
        [
          "@opencode/ai/providers/google/interactions-images",
          "@opencode/ai/providers/google-vertex/interactions-images",
        ],
      ],
      [veniceChat, ["@opencode/ai/providers/venice", Provider.aisdk("venice-ai-sdk-provider")]],
      [vercelGateway, ["@opencode/ai/providers/vercel-ai-gateway", Provider.aisdk("@ai-sdk/gateway")]],
      [alibabaChat, ["@opencode/ai/providers/alibaba", "@opencode/ai/providers/alibaba/chat"]],
      [moonshotChat, ["@opencode/ai/providers/moonshot", "@opencode/ai/providers/moonshot/chat"]],
      [minimaxMessages, ["@opencode/ai/providers/minimax", "@opencode/ai/providers/minimax/messages"]],
      [openaiCompatible, ["@opencode/ai/providers/openai-compatible"]],
      [vertexChat, ["@opencode/ai/providers/google-vertex/chat"]],
      [basetenChat, ["@opencode/ai/providers/baseten"]],
      [workersAIChat, ["@opencode/ai/providers/cloudflare-workers-ai"]],
      [deepinfraChat, ["@opencode/ai/providers/deepinfra"]],
      [deepseekChat, ["@opencode/ai/providers/deepseek"]],
      [alibabaMessages, ["@opencode/ai/providers/alibaba/messages"]],
      [moonshotMessages, ["@opencode/ai/providers/moonshot/messages"]],
      [zaiMessages, ["@opencode/ai/providers/zai-coding-plan/messages"]],
      [bedrockConverse, ["@opencode/ai/providers/amazon-bedrock"]],
      [cohere, ["@opencode/ai/providers/cohere"]],
      [openrouter, ["@opencode/ai/providers/openrouter"]],
      [cloudflareAIGateway, ["@opencode/ai/providers/cloudflare-ai-gateway"]],
      [vercelChat, ["@opencode/ai/providers/vercel-ai-gateway/chat"]],
      [vercelMessages, ["@opencode/ai/providers/vercel-ai-gateway/messages"]],
      [vercelResponses, ["@opencode/ai/providers/vercel-ai-gateway/responses"]],
      [sapAICore, AISDKNative.SAP_AI_CORE_PACKAGES.map(Provider.aisdk)],
      [gitlab, [Provider.aisdk("gitlab-ai-provider")]],
    ] satisfies ReadonlyArray<readonly [Protocol, readonly string[]]>
  ).flatMap(([protocol, names]) => names.map((name): [string, Protocol] => [name, protocol])),
)
