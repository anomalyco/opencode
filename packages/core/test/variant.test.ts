import { expect, test } from "bun:test"
import { Model } from "@opencode/core/model"
import { Provider } from "@opencode/core/provider"
import { Variant } from "@opencode/core/variant"

const model = (packageName: string, modelID: string, output?: number, providerID = "test") => {
  const result = Model.Info.default(Provider.ID.make(providerID), Model.ID.make(modelID)) as Model.MutableInfo
  result.package = packageName
  result.modelID = Model.ID.make(modelID)
  if (output !== undefined) result.limit = { ...result.limit, output }
  return Model.Info.make(result)
}

const resolve = (input: Model.Info, supports: readonly Variant.Support[]) =>
  Variant.resolve(input, supports).map((item) => ({ ...item, id: String(item.id) }))

test("spells Messages variants for each provider", () => {
  expect(
    resolve(model("@opencode/ai/providers/anthropic", "claude-opus-4-5"), [
      { type: "effort", values: ["low", "high"] },
      { type: "budget_tokens", min: 1024 },
    ]),
  ).toEqual([
    {
      id: "low",
      settings: { effort: "low", thinking: { type: "enabled", budgetTokens: 16_000 } },
    },
    {
      id: "high",
      settings: { effort: "high", thinking: { type: "enabled", budgetTokens: 16_000 } },
    },
  ])

  expect(
    resolve(model("@opencode/ai/providers/anthropic", "claude-opus-4-8"), [{ type: "effort", values: ["low", "max"] }]),
  ).toEqual([
    { id: "low", settings: { effort: "low", thinking: { type: "adaptive", display: "summarized" } } },
    { id: "max", settings: { effort: "max", thinking: { type: "adaptive", display: "summarized" } } },
  ])

  expect(resolve(model("@opencode/ai/providers/minimax/messages", "MiniMax-M3"), [{ type: "toggle" }])).toEqual([
    { id: "none", settings: { thinking: { type: "disabled" } } },
    { id: "thinking", settings: { thinking: { type: "adaptive" } } },
  ])

  expect(
    resolve(model("@opencode/ai/providers/minimax/messages", "MiniMax-M4"), [
      { type: "effort", values: ["low", "medium", "high", "xhigh", "max"] },
    ]),
  ).toEqual([
    { id: "low", settings: { effort: "low", thinking: { type: "adaptive" } } },
    { id: "medium", settings: { effort: "medium", thinking: { type: "adaptive" } } },
    { id: "high", settings: { effort: "high", thinking: { type: "adaptive" } } },
    { id: "xhigh", settings: { effort: "xhigh", thinking: { type: "adaptive" } } },
    { id: "max", settings: { effort: "max", thinking: { type: "adaptive" } } },
  ])

  expect(
    resolve(model("@opencode/ai/providers/minimax/messages", "DeepSeek-Flash"), [
      { type: "toggle" },
      { type: "effort", values: ["low", "high", "max"] },
    ]),
  ).toEqual([
    { id: "none", settings: { thinking: { type: "disabled" } } },
    { id: "low", settings: { effort: "low", thinking: { type: "adaptive" } } },
    { id: "high", settings: { effort: "high", thinking: { type: "adaptive" } } },
    { id: "max", settings: { effort: "max", thinking: { type: "adaptive" } } },
  ])

  expect(
    resolve(model("@opencode/ai/providers/moonshot/messages", "k3"), [
      { type: "toggle" },
      { type: "effort", values: ["low", "high", "max"] },
    ]),
  ).toEqual([
    { id: "low", settings: { effort: "low" } },
    { id: "high", settings: { effort: "high" } },
    { id: "max", settings: { effort: "max" } },
  ])

  expect(
    resolve(model("@opencode/ai/providers/alibaba/messages", "qwen3.8-max"), [
      { type: "toggle" },
      { type: "effort", values: ["low", "medium", "xhigh"] },
      { type: "budget_tokens", min: 1024, max: 262_144 },
    ]),
  ).toEqual([
    { id: "none", settings: { thinking: { type: "disabled" } } },
    { id: "low", settings: { effort: "low", thinking: { type: "enabled" } } },
    { id: "medium", settings: { effort: "medium", thinking: { type: "enabled" } } },
    { id: "xhigh", settings: { effort: "xhigh", thinking: { type: "enabled" } } },
  ])

  expect(
    resolve(model("@opencode/ai/providers/zai-coding-plan/messages", "glm-5.3"), [
      { type: "toggle" },
      { type: "effort", values: ["low", "high", "max"] },
      { type: "budget_tokens", min: 1024 },
    ]),
  ).toEqual([
    { id: "low", settings: { effort: "low", thinking: { type: "enabled" } } },
    { id: "high", settings: { effort: "high", thinking: { type: "enabled" } } },
    { id: "max", settings: { effort: "max", thinking: { type: "enabled" } } },
  ])
})

test("recognizes Claude version spellings and future models", () => {
  for (const id of ["claude-sonnet-3.7", "claude-sonnet-3-7", "claude-3.7-sonnet", "claude-3-7-sonnet"])
    expect(resolve(model("@opencode/ai/providers/anthropic", id), [{ type: "effort" }])).toEqual([
      { id: "high", settings: { thinking: { type: "enabled", budgetTokens: 16000 } } },
      { id: "max", settings: { thinking: { type: "enabled", budgetTokens: 31999 } } },
    ])

  expect(resolve(model("@opencode/ai/providers/anthropic", "claude-opus-6"), [{ type: "effort" }])).toEqual(
    ["low", "medium", "high", "xhigh", "max"].map((effort) => ({
      id: effort,
      settings: { effort, thinking: { type: "adaptive", display: "summarized" } },
    })),
  )

  expect(
    resolve(model("@opencode/ai/providers/anthropic", "claude-haiku-4-5", 64_000), [
      { type: "budget_tokens", min: 1_024, max: 64_000 },
    ]),
  ).toEqual([
    { id: "high", settings: { thinking: { type: "enabled", budgetTokens: 16_000 } } },
    { id: "max", settings: { thinking: { type: "enabled", budgetTokens: 31_999 } } },
  ])
})

test.each(["@jerome-benoit/sap-ai-provider-v2", "@jerome-benoit/sap-ai-provider"])(
  "spells SAP AI Core effort and budget variants for %s",
  (packageName) => {
    const pkg = Provider.aisdk(packageName)
    expect(resolve(model(pkg, "gpt-5"), [{ type: "effort", values: ["low", "high"] }])).toEqual([
      { id: "low", settings: { modelParams: { reasoning_effort: "low" } } },
      { id: "high", settings: { modelParams: { reasoning_effort: "high" } } },
    ])
    expect(resolve(model(pkg, "gemini-2.5-flash", 20_000), [{ type: "budget_tokens", min: 0, max: 16_000 }])).toEqual([
      { id: "high", settings: { modelParams: { thinkingConfig: { includeThoughts: true, thinkingBudget: 8000 } } } },
      { id: "max", settings: { modelParams: { thinkingConfig: { includeThoughts: true, thinkingBudget: 16000 } } } },
    ])
  },
)

test("spells Cloudflare AI Gateway variants for their upstream routes", () => {
  const pkg = "@opencode/ai/providers/cloudflare-ai-gateway"
  expect(resolve(model(pkg, "openai/gpt-5.4"), [{ type: "effort", values: ["low", "xhigh"] }])).toEqual([
    {
      id: "low",
      settings: { reasoningEffort: "low", reasoningSummary: "auto", include: ["reasoning.encrypted_content"] },
    },
    {
      id: "xhigh",
      settings: { reasoningEffort: "xhigh", reasoningSummary: "auto", include: ["reasoning.encrypted_content"] },
    },
  ])
  expect(resolve(model(pkg, "anthropic/claude-sonnet-4-6"), [{ type: "effort", values: ["low", "high"] }])).toEqual([
    { id: "low", settings: { effort: "low", thinking: { type: "adaptive", display: "summarized" } } },
    { id: "high", settings: { effort: "high", thinking: { type: "adaptive", display: "summarized" } } },
  ])
  expect(resolve(model(pkg, "xai/grok-4.6"), [{ type: "effort", values: ["low", "high"] }])).toEqual([
    { id: "low", settings: { reasoningEffort: "low" } },
    { id: "high", settings: { reasoningEffort: "high" } },
  ])
})

test("spells Vercel AI Gateway variants for their selected routes", () => {
  const pkg = "@opencode/ai/providers/vercel-ai-gateway"
  expect(resolve(model(pkg, "openai/gpt-5.4"), [{ type: "effort", values: ["low", "xhigh"] }])).toEqual([
    {
      id: "low",
      settings: { reasoningEffort: "low", reasoningSummary: "auto", include: ["reasoning.encrypted_content"] },
    },
    {
      id: "xhigh",
      settings: { reasoningEffort: "xhigh", reasoningSummary: "auto", include: ["reasoning.encrypted_content"] },
    },
  ])
  expect(resolve(model(pkg, "spacexai/grok-4.7"), [{ type: "effort" }]).map((item) => item.id)).toEqual([
    "low",
    "medium",
    "high",
  ])
  expect(
    resolve(model(pkg, "anthropic/claude-sonnet-4.6"), [{ type: "effort", values: ["none", "low", "high"] }]),
  ).toEqual([
    { id: "none", settings: { thinking: { type: "disabled" } } },
    { id: "low", settings: { effort: "low", thinking: { type: "adaptive", display: "summarized" } } },
    { id: "high", settings: { effort: "high", thinking: { type: "adaptive", display: "summarized" } } },
  ])
  expect(resolve(model(pkg, "meta/muse-spark-1.3"), [{ type: "effort", values: ["low", "high"] }])).toEqual([
    { id: "low", settings: { reasoningEffort: "low" } },
    { id: "high", settings: { reasoningEffort: "high" } },
  ])
  expect(
    resolve(model(pkg, "alibaba/qwen-3-32b", 38_912), [
      { type: "toggle" },
      { type: "budget_tokens", min: 1, max: 38_912 },
    ]),
  ).toEqual([
    { id: "none", settings: { thinking: { type: "disabled" } } },
    { id: "high", settings: { thinking: { type: "enabled", budgetTokens: 19_456 } } },
    { id: "max", settings: { thinking: { type: "enabled", budgetTokens: 38_911 } } },
  ])
  expect(resolve(model(`${pkg}/chat`, "anthropic/claude-sonnet-4.6"), [{ type: "effort", values: ["high"] }])).toEqual([
    { id: "high", settings: { reasoningEffort: "high" } },
  ])
  expect(
    resolve(model(`${pkg}/messages`, "anthropic/claude-sonnet-4.6"), [{ type: "effort", values: ["high"] }]),
  ).toEqual([{ id: "high", settings: { effort: "high", thinking: { type: "adaptive", display: "summarized" } } }])
  expect(resolve(model(`${pkg}/responses`, "spacexai/grok-4.7"), [{ type: "effort" }]).map((item) => item.id)).toEqual([
    "low",
    "medium",
    "high",
  ])
})

test("spells xAI Responses variants with catalog effort levels", () => {
  const supports: Variant.Support[] = [{ type: "effort", values: ["low", "medium", "high", "xhigh"] }]
  expect(resolve(model("@opencode/ai/providers/xai", "grok-4.6"), supports)).toEqual(
    ["low", "medium", "high", "xhigh"].map((effort) => ({
      id: effort,
      settings: { reasoningEffort: effort, reasoningSummary: "auto", include: ["reasoning.encrypted_content"] },
    })),
  )
  expect(
    resolve(model("@opencode/ai/providers/xai", "grok-4.3"), [{ type: "effort", values: ["none", "low"] }]),
  ).toEqual([
    {
      id: "none",
      settings: { reasoningEffort: "none", reasoningSummary: "auto", include: ["reasoning.encrypted_content"] },
    },
    {
      id: "low",
      settings: { reasoningEffort: "low", reasoningSummary: "auto", include: ["reasoning.encrypted_content"] },
    },
  ])
  expect(resolve(model("@opencode/ai/providers/xai", "grok-4.6"), [{ type: "effort" }]).map((item) => item.id)).toEqual(
    ["low", "medium", "high"],
  )
})

test("spells Chat Completions variants for direct providers", () => {
  expect(
    resolve(model("@opencode/ai/providers/deepseek", "deepseek-v4-flash"), [
      { type: "toggle" },
      { type: "effort", values: ["low", "high", "max"] },
    ]),
  ).toEqual([
    { id: "none", body: { thinking: { type: "disabled" } } },
    { id: "low", settings: { reasoningEffort: "low" }, body: { thinking: { type: "enabled" } } },
    { id: "high", settings: { reasoningEffort: "high" }, body: { thinking: { type: "enabled" } } },
    { id: "max", settings: { reasoningEffort: "max" }, body: { thinking: { type: "enabled" } } },
  ])

  expect(
    resolve(model("@opencode/ai/providers/moonshot/chat", "kimi-k3"), [
      { type: "toggle" },
      { type: "effort", values: ["low", "high", "max"] },
    ]),
  ).toEqual([
    { id: "low", settings: { reasoningEffort: "low" } },
    { id: "high", settings: { reasoningEffort: "high" } },
    { id: "max", settings: { reasoningEffort: "max" } },
  ])

  expect(resolve(model("@opencode/ai/providers/moonshot/chat", "kimi-k2.6"), [{ type: "toggle" }])).toEqual([
    { id: "none", settings: { thinking: { type: "disabled" } } },
    { id: "thinking", settings: { thinking: { type: "enabled" } } },
  ])

  expect(
    resolve(model("@opencode/ai/providers/alibaba/chat", "qwen3.8-max"), [
      { type: "toggle" },
      { type: "effort", values: ["low", "medium", "xhigh"] },
      { type: "budget_tokens", min: 0, max: 262_144 },
    ]),
  ).toEqual([
    { id: "none", settings: { enableThinking: false } },
    { id: "low", settings: { enableThinking: true, reasoningEffort: "low" } },
    { id: "medium", settings: { enableThinking: true, reasoningEffort: "medium" } },
    { id: "xhigh", settings: { enableThinking: true, reasoningEffort: "xhigh" } },
  ])

  expect(
    resolve(model("@opencode/ai/providers/alibaba/chat", "qwen3.7-plus", 300_000), [
      { type: "toggle" },
      { type: "budget_tokens", min: 0, max: 262_144 },
    ]),
  ).toEqual([
    { id: "none", settings: { enableThinking: false } },
    { id: "high", settings: { enableThinking: true, thinkingBudget: 32_000 } },
    { id: "max", settings: { enableThinking: true, thinkingBudget: 63_999 } },
  ])

  expect(
    resolve(model("@opencode/ai/providers/zai/chat", "glm-5.3"), [
      { type: "toggle" },
      { type: "effort", values: ["low", "high", "max"] },
    ]),
  ).toEqual([
    { id: "low", settings: { thinking: { type: "enabled", clear_thinking: false }, reasoningEffort: "low" } },
    { id: "high", settings: { thinking: { type: "enabled", clear_thinking: false }, reasoningEffort: "high" } },
    { id: "max", settings: { thinking: { type: "enabled", clear_thinking: false }, reasoningEffort: "max" } },
  ])

  expect(resolve(model("@opencode/ai/providers/zai/chat", "glm-4.7"), [{ type: "toggle" }])).toEqual([
    { id: "none", settings: { thinking: { type: "disabled" } } },
    { id: "thinking", settings: { thinking: { type: "enabled", clear_thinking: false } } },
  ])
})

test("spells Bedrock Converse Claude budgets as a thinking setting", () => {
  expect(
    resolve(model("@opencode/ai/providers/amazon-bedrock", "us.anthropic.claude-haiku-4-5-20251001-v1:0", 64_000), [
      { type: "budget_tokens", min: 1024 },
    ]),
  ).toEqual([
    { id: "high", settings: { thinking: { type: "enabled", budgetTokens: 16_000 } } },
    { id: "max", settings: { thinking: { type: "enabled", budgetTokens: 31_999 } } },
  ])
})

test("spells Bedrock Converse effort and toggle per model family", () => {
  const pkg = "@opencode/ai/providers/amazon-bedrock"
  const supports: Variant.Support[] = [{ type: "effort", values: ["low", "xhigh"] }]
  for (const id of ["us.xai.grok-4.6", "us.amazon.ergo-1.0", "us.openai.gpt-5.6-sol"]) {
    expect(resolve(model(pkg, id), supports)).toEqual([
      { id: "low", body: { additionalModelRequestFields: { reasoning: { effort: "low" } } } },
      { id: "xhigh", body: { additionalModelRequestFields: { reasoning: { effort: "xhigh" } } } },
    ])
  }
  expect(resolve(model(pkg, "us.amazon.nova-2-lite-v1:0"), supports)).toEqual([
    {
      id: "low",
      body: { additionalModelRequestFields: { reasoningConfig: { type: "enabled", maxReasoningEffort: "low" } } },
    },
    {
      id: "xhigh",
      body: { additionalModelRequestFields: { reasoningConfig: { type: "enabled", maxReasoningEffort: "xhigh" } } },
    },
  ])
  for (const id of ["openai.gpt-oss-120b-1:0", "us.moonshotai.kimi-k3.1", "us.zai.glm-5.3"]) {
    expect(resolve(model(pkg, id), supports)).toEqual([
      { id: "low", body: { additionalModelRequestFields: { reasoning_effort: "low" } } },
      { id: "xhigh", body: { additionalModelRequestFields: { reasoning_effort: "xhigh" } } },
    ])
  }
  expect(resolve(model(pkg, "us.amazon.nova-2-lite-v1:0"), [{ type: "toggle" }])).toEqual([
    { id: "none", body: { additionalModelRequestFields: { reasoningConfig: { type: "disabled" } } } },
    { id: "thinking", body: { additionalModelRequestFields: { reasoningConfig: { type: "enabled" } } } },
  ])
  for (const id of ["qwen.qwen3-32b-v1:0", "deepseek.v3.2"]) {
    expect(resolve(model(pkg, id), [{ type: "toggle" }])).toEqual([
      { id: "none", body: { additionalModelRequestFields: { reasoning_effort: "none" } } },
      { id: "thinking", body: { additionalModelRequestFields: { reasoning_effort: "high" } } },
    ])
  }
})

test("caps Alibaba thinking budget variants at 64k", () => {
  const supports: Variant.Support[] = [{ type: "toggle" }, { type: "budget_tokens" }]
  expect(resolve(model("@opencode/ai/providers/alibaba/chat", "kimi-k2.6", 262_144), supports)).toEqual([
    { id: "none", settings: { enableThinking: false } },
    { id: "high", settings: { enableThinking: true, thinkingBudget: 32_000 } },
    { id: "max", settings: { enableThinking: true, thinkingBudget: 63_999 } },
  ])
  expect(resolve(model("@opencode/ai/providers/alibaba/messages", "kimi-k2.6", 262_144), supports)).toEqual([
    { id: "none", settings: { thinking: { type: "disabled" } } },
    { id: "high", settings: { thinking: { type: "enabled", budgetTokens: 32_000 } } },
    { id: "max", settings: { thinking: { type: "enabled", budgetTokens: 63_999 } } },
  ])
  expect(resolve(model("@opencode/ai/providers/alibaba/chat", "kimi-k2.5", 32_768), supports)).toEqual([
    { id: "none", settings: { enableThinking: false } },
    { id: "high", settings: { enableThinking: true, thinkingBudget: 16_384 } },
    { id: "max", settings: { enableThinking: true, thinkingBudget: 32_767 } },
  ])
})

test("spells Workers AI thinking controls through the chat template", () => {
  const pkg = "@opencode/ai/providers/cloudflare-workers-ai"
  const off = { body: { chat_template_kwargs: { enable_thinking: false, thinking: false } } }
  const on = { body: { chat_template_kwargs: { enable_thinking: true, thinking: true } } }
  expect(
    resolve(model(pkg, "@cf/deepseek-ai/deepseek-v4-flash-0731"), [
      { type: "effort", values: ["none", "low", "high", "max"] },
    ]),
  ).toEqual([
    { id: "none", ...off },
    { id: "low", settings: { reasoningEffort: "low" } },
    { id: "high", settings: { reasoningEffort: "high" } },
    { id: "max", settings: { reasoningEffort: "max" } },
  ])
  expect(resolve(model(pkg, "@cf/zai-org/glm-4.7-flash"), [{ type: "toggle" }])).toEqual([
    { id: "none", ...off },
    { id: "thinking", ...on },
  ])
  expect(
    resolve(model(pkg, "@cf/qwen/qwen3.8-27b"), [
      { type: "toggle" },
      { type: "effort", values: ["low", "medium", "xhigh"] },
    ]),
  ).toEqual([
    { id: "none", ...off },
    { id: "low", settings: { reasoningEffort: "low" } },
    { id: "medium", settings: { reasoningEffort: "medium" } },
    { id: "xhigh", settings: { reasoningEffort: "xhigh" } },
  ])
})

test("spells Cohere native thinking and compatibility effort variants", () => {
  expect(
    resolve(model("@opencode/ai/providers/cohere", "command-a-reasoning-08-2025", 32_000), [
      { type: "toggle" },
      { type: "budget_tokens", min: 1 },
    ]),
  ).toEqual([
    { id: "none", settings: { thinking: { type: "disabled" } } },
    { id: "high", settings: { thinking: { type: "enabled", tokenBudget: 16_000 } } },
    { id: "max", settings: { thinking: { type: "enabled", tokenBudget: 31_999 } } },
  ])
  expect(
    resolve(model("@opencode/ai/providers/cohere/chat", "north-mini-code-1-0"), [
      { type: "effort", values: ["none", "high"] },
    ]),
  ).toEqual([
    { id: "none", settings: { reasoningEffort: "none" } },
    { id: "high", settings: { reasoningEffort: "high" } },
  ])
})

test("spells Chat Completions variants for hosting providers", () => {
  expect(
    resolve(model("@opencode/ai/providers/digitalocean", "openai-gpt-5-nano", undefined, "digitalocean"), [
      { type: "effort", values: ["minimal", "low", "medium", "high"] },
    ]),
  ).toEqual([
    { id: "minimal", settings: { reasoningEffort: "minimal" } },
    { id: "low", settings: { reasoningEffort: "low" } },
    { id: "medium", settings: { reasoningEffort: "medium" } },
    { id: "high", settings: { reasoningEffort: "high" } },
  ])

  expect(
    resolve(model("@opencode/ai/providers/openai-compatible", "deepseek-ai/deepseek-v4-pro", undefined, "nvidia"), [
      { type: "effort", values: ["none", "high", "max"] },
    ]),
  ).toEqual([
    { id: "none", body: { chat_template_kwargs: { thinking: false } } },
    { id: "high", body: { chat_template_kwargs: { thinking: true, reasoning_effort: "high" } } },
    { id: "max", body: { chat_template_kwargs: { thinking: true, reasoning_effort: "max" } } },
  ])

  expect(
    resolve(model("@opencode/ai/providers/openai-compatible", "moonshotai/kimi-k2.6", undefined, "nvidia"), [
      { type: "effort", values: ["none", "low", "high", "max"] },
    ]),
  ).toEqual([
    { id: "none", body: { chat_template_kwargs: { thinking: false } } },
    { id: "thinking", body: { chat_template_kwargs: { thinking: true } } },
  ])

  expect(
    resolve(model("@opencode/ai/providers/openai-compatible", "moonshotai/kimi-k3", undefined, "nvidia"), [
      { type: "toggle" },
      { type: "effort", values: ["low", "high", "max"] },
    ]),
  ).toEqual([
    { id: "none", body: { chat_template_kwargs: { thinking: false } } },
    { id: "low", settings: { reasoningEffort: "low" } },
    { id: "high", settings: { reasoningEffort: "high" } },
    { id: "max", settings: { reasoningEffort: "max" } },
  ])

  expect(
    resolve(model("@opencode/ai/providers/openai-compatible", "minimaxai/minimax-m3", undefined, "nvidia"), [
      { type: "toggle" },
    ]),
  ).toEqual([
    { id: "none", body: { chat_template_kwargs: { thinking_mode: "disabled" } } },
    { id: "thinking", body: { chat_template_kwargs: { thinking_mode: "enabled" } } },
  ])

  expect(
    resolve(model("@opencode/ai/providers/baseten", "zai-org/GLM-5.2"), [
      { type: "effort", values: ["none", "high", "max"] },
    ]),
  ).toEqual([
    {
      id: "none",
      settings: { reasoningEffort: "none" },
      body: { chat_template_args: { enable_thinking: false } },
    },
    {
      id: "high",
      settings: { reasoningEffort: "high" },
      body: { chat_template_args: { enable_thinking: true } },
    },
    {
      id: "max",
      settings: { reasoningEffort: "max" },
      body: { chat_template_args: { enable_thinking: true } },
    },
  ])

  expect(resolve(model("@opencode/ai/providers/baseten", "moonshotai/Kimi-K2.6"), [{ type: "toggle" }])).toEqual([
    { id: "none", body: { chat_template_args: { enable_thinking: false } } },
    { id: "thinking", body: { chat_template_args: { enable_thinking: true } } },
  ])

  expect(
    resolve(model("@opencode/ai/providers/deepinfra", "zai-org/GLM-5.2"), [
      { type: "toggle" },
      { type: "effort", values: ["low", "high", "xhigh"] },
    ]),
  ).toEqual([
    { id: "none", body: { reasoning: { enabled: false } } },
    { id: "low", settings: { reasoningEffort: "low" } },
    { id: "high", settings: { reasoningEffort: "high" } },
    { id: "xhigh", settings: { reasoningEffort: "xhigh" } },
  ])
})

test("spells GitLab Duo variants for gitlab-ai-provider routes", () => {
  const pkg = Provider.aisdk("gitlab-ai-provider")
  const gitlab = (id: string, output?: number) => model(pkg, id, output, "gitlab")

  expect(
    resolve(gitlab("duo-chat-opus-5-5"), [{ type: "effort", values: ["low", "medium", "high", "xhigh", "max"] }]),
  ).toEqual(
    ["low", "medium", "high", "xhigh", "max"].map((effort) => ({
      id: effort,
      settings: { thinking: { type: "adaptive", effort } },
    })),
  )

  expect(
    resolve(gitlab("duo-chat-sonnet-5"), [{ type: "toggle" }, { type: "effort", values: ["low", "max"] }]),
  ).toEqual([
    { id: "none", settings: { thinking: { type: "disabled" } } },
    { id: "low", settings: { thinking: { type: "adaptive", effort: "low" } } },
    { id: "max", settings: { thinking: { type: "adaptive", effort: "max" } } },
  ])

  expect(resolve(gitlab("duo-chat-fable-5-1"), [{ type: "toggle" }, { type: "effort", values: ["high"] }])).toEqual([
    { id: "high", settings: { thinking: { type: "adaptive", effort: "high" } } },
  ])

  expect(resolve(gitlab("duo-chat-opus-4-5", 64_000), [{ type: "effort" }])).toEqual([
    { id: "high", settings: { thinking: { type: "enabled", budgetTokens: 16_000 } } },
    { id: "max", settings: { thinking: { type: "enabled", budgetTokens: 31_999 } } },
  ])

  expect(resolve(gitlab("duo-chat-gpt-6-sol"), [{ type: "effort", values: ["none", "low", "max"] }])).toEqual([
    { id: "none", settings: { reasoningEffort: "none" } },
    { id: "low", settings: { reasoningEffort: "low" } },
    { id: "max", settings: { reasoningEffort: "max" } },
  ])

  expect(resolve(gitlab("duo-chat-gpt-5-3-codex"), [{ type: "effort", values: ["low"] }])).toEqual([
    { id: "low", settings: { reasoningEffort: "low" } },
  ])

  expect(resolve(gitlab("duo-chat-gpt-5-4"), [])).toEqual([])
  expect(resolve(gitlab("duo-workflow-opus-5-5"), [{ type: "effort" }])).toEqual([])
})

test("spells reasoning variants for every bundled native package", () => {
  const supports: Variant.Support[] = [{ type: "toggle" }, { type: "effort" }, { type: "budget_tokens" }]
  // Image and decision APIs have no reasoning setting, except Gemini's, which has a spelling.
  // `@opencode/ai/providers/opencode` routes across six language APIs via its bundled catalog; Core's OpenCode models
  // name each protocol's package directly instead of using a single variant spelling here.
  const missing = Array.from(Provider.builtinPackages).filter(
    (packageName) =>
      packageName !== "@opencode/ai/providers/opencode" &&
      !/\/(images|videos|decisions|embeddings|speech|transcriptions)$/.test(packageName) &&
      Variant.resolve(model(packageName, "test-model", 32_000), supports).length === 0,
  )
  expect(missing).toEqual([])
})

test("spells Mantle variants for the API each model is routed through", () => {
  expect(
    resolve(model("@opencode/ai/providers/amazon-bedrock/mantle/messages", "anthropic.claude-opus-4-8"), [
      { type: "effort", values: ["low", "max"] },
    ]),
  ).toEqual([
    { id: "low", settings: { effort: "low", thinking: { type: "adaptive", display: "summarized" } } },
    { id: "max", settings: { effort: "max", thinking: { type: "adaptive", display: "summarized" } } },
  ])
  expect(
    resolve(model("@opencode/ai/providers/amazon-bedrock/mantle/chat", "openai.gpt-oss-120b"), [{ type: "effort" }]),
  ).toEqual([
    { id: "low", settings: { reasoningEffort: "low" } },
    { id: "medium", settings: { reasoningEffort: "medium" } },
    { id: "high", settings: { reasoningEffort: "high" } },
  ])
})

test("spells Google Interactions variants as thinking levels", () => {
  for (const packageName of [
    "@opencode/ai/providers/google/interactions",
    "@opencode/ai/providers/google-vertex/interactions",
  ])
    expect(resolve(model(packageName, "gemini-3.5-pro"), [{ type: "effort", values: ["low", "high"] }])).toEqual([
      { id: "low", settings: { thinkingLevel: "low", thinkingSummaries: "auto" } },
      { id: "high", settings: { thinkingLevel: "high", thinkingSummaries: "auto" } },
    ])
})

test("only adds Google Interactions thinking toggles for toggle-only models", () => {
  const packageName = "@opencode/ai/providers/google/interactions"
  expect(resolve(model(packageName, "gemma-4-31b-it"), Variant.supports({ supported: true, toggle: true }))).toEqual([
    { id: "none", settings: { thinkingLevel: "minimal" } },
    { id: "thinking", settings: { thinkingLevel: "high", thinkingSummaries: "auto" } },
  ])
  expect(
    resolve(
      model(packageName, "gemini-2.5-flash"),
      Variant.supports({ supported: true, toggle: true, budget: { min: 0, max: 24_576 } }),
    ),
  ).toEqual([])
  expect(resolve(model(packageName, "gemini-4-neon"), Variant.supports({ supported: true, toggle: true }))).toEqual([])
  expect(
    resolve(
      model("@opencode/ai/providers/google-vertex/interactions", "gemini-4-neon"),
      Variant.supports({ supported: true, toggle: true }),
    ),
  ).toEqual([])
})

test("skips Gemini thinkingBudget toggle and budget variants on Gemini 4+ models", () => {
  for (const packageName of ["@opencode/ai/providers/google", "@opencode/ai/providers/google-vertex/gemini"]) {
    expect(resolve(model(packageName, "gemini-4-neon"), Variant.supports({ supported: true, toggle: true }))).toEqual(
      [],
    )
    expect(
      resolve(
        model(packageName, "google/gemini-4-argon", 65_536),
        Variant.supports({ supported: true, budget: { min: 1_024, max: 8_192 } }),
      ),
    ).toEqual([])
    expect(
      resolve(
        model(packageName, "gemini-4-neon"),
        Variant.supports({ supported: true, toggle: true, effort: ["low", "high"] }),
      ),
    ).toEqual([
      { id: "low", settings: { thinkingConfig: { includeThoughts: true, thinkingLevel: "low" } } },
      { id: "high", settings: { thinkingConfig: { includeThoughts: true, thinkingLevel: "high" } } },
    ])
    expect(
      resolve(
        model(packageName, "google/gemini-4-helium"),
        Variant.supports({ supported: true, effort: ["minimal", "low"] }),
      ),
    ).toEqual([
      { id: "minimal", settings: { thinkingConfig: { includeThoughts: true, thinkingLevel: "minimal" } } },
      { id: "low", settings: { thinkingConfig: { includeThoughts: true, thinkingLevel: "low" } } },
    ])
    expect(
      resolve(model(packageName, "gemini-2.5-flash"), Variant.supports({ supported: true, toggle: true })),
    ).toEqual([
      { id: "none", settings: { thinkingConfig: { includeThoughts: false, thinkingBudget: 0 } } },
      { id: "thinking", settings: { thinkingConfig: { includeThoughts: true, thinkingBudget: -1 } } },
    ])
    expect(resolve(model(packageName, "gemma-4-31b-it"), Variant.supports({ supported: true, toggle: true }))).toEqual([
      { id: "none", settings: { thinkingConfig: { includeThoughts: false, thinkingBudget: 0 } } },
      { id: "thinking", settings: { thinkingConfig: { includeThoughts: true, thinkingBudget: -1 } } },
    ])
  }
})

test("reads models.dev v2 reasoning as variant support", () => {
  expect(Variant.supports({ supported: false })).toEqual([])
  expect(Variant.supports({ supported: true })).toEqual([])
  expect(
    Variant.supports({ supported: true, toggle: true, effort: ["default", "low"], budget: { min: 1024, max: 8000 } }),
  ).toEqual([{ type: "toggle" }, { type: "effort", values: ["low"] }, { type: "budget_tokens", min: 1024, max: 8000 }])
})
