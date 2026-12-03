import { describe, expect, test } from "bun:test"
import { Hive } from "@opencode/schema/hive"
import { HiveStack } from "@opencode/core/hive/stack"

const model = (providerID: string, id: string, name: string, cost?: number): HiveStack.ModelEntry => ({
  providerID,
  id,
  name,
  cost,
})

const harness = (providerID: string, models: ReadonlyArray<{ id: string; name: string }>): HiveStack.HarnessEntry => ({
  providerID,
  models,
})

const stackModel = (name: string, api: string[], acp: string[] = []): Hive.StackModel => ({ name, api, acp })

const stackOf = (tiers: Hive.Stack["tiers"]): Hive.Stack => ({ name: "test", source: "custom", tiers, problems: [] })

describe("HiveStack.familyTier", () => {
  test.each([
    ["gemini-2.5-flash-lite", "$"],
    ["gemini-2.5-flash", "$$"],
    ["gpt-5-mini", "$"],
    ["gpt-5-nano", "$"],
    ["claude-haiku-5", "$"],
    ["claude-sonnet-5-0", "$$"],
    ["claude-opus-5-5", "$$$"],
    ["gpt-5-pro", "$$$"],
    ["claude-fable-1", "$$$$"],
    ["claude-mythos-1", "$$$$"],
  ] as const)("%s is tier %s", (id, tier) => {
    expect(HiveStack.familyTier({ id, name: id })).toBe(tier)
  })

  test("flash-lite is not read as flash", () => {
    expect(HiveStack.familyTier({ id: "x", name: "x", family: "flash-lite" })).toBe("$")
  })

  test("a family term must be a whole token", () => {
    expect(HiveStack.familyTier({ id: "solar", name: "solar" })).toBeUndefined()
    expect(HiveStack.familyTier({ id: "prolog-1", name: "prolog" })).toBeUndefined()
  })

  test("unknown models have no family tier", () => {
    expect(HiveStack.familyTier({ id: "mystery-7b", name: "Mystery" })).toBeUndefined()
  })
})

describe("HiveStack.maker", () => {
  test.each([
    ["claude-opus-5-5", "anthropic"],
    ["gpt-5", "openai"],
    ["o3-mini", "openai"],
    ["gemini-2.5-flash", "google"],
    ["gemma-3", "google"],
    ["deepseek-v3", "deepseek"],
    ["grok-4", "xai"],
    ["qwen-max", "qwen"],
    ["kimi-k2", "moonshot"],
    ["glm-4.6", "zai"],
    ["devstral-medium", "mistral"],
  ])("%s is made by %s", (id, expected) => {
    expect(HiveStack.maker({ id, name: id })).toBe(expected)
  })

  test("unknown makers are undefined", () => {
    expect(HiveStack.maker({ id: "mystery-7b", name: "Mystery" })).toBeUndefined()
  })
})

describe("HiveStack.autoStacks", () => {
  test("one Anthropic stack with own-provider first, alphabetical others, and ACP matches", () => {
    const models = [
      model("openrouter", "anthropic/claude-opus-5-5", "Opus via OR", 75),
      model("bedrock", "anthropic.claude-opus-5-5-20251101-v1:0", "Opus bedrock", 75),
      model("anthropic", "claude-opus-5-5", "Claude Opus 5.5", 75),
      model("anthropic", "claude-sonnet-5-0", "Claude Sonnet 5", 15),
      model("anthropic", "claude-haiku-5", "Claude Haiku 5", 4),
    ]
    const harnesses = [
      harness("acp-claude", [
        { id: "opus", name: "Opus" },
        { id: "claude-opus-4-1", name: "Opus 4.1" },
        { id: "claude-opus-5-5", name: "Opus 5.5" },
        { id: "sonnet", name: "Sonnet" },
      ]),
    ]
    const stacks = HiveStack.autoStacks(models, harnesses)
    expect(stacks.map((stack) => stack.name)).toEqual(["Anthropic"])
    const [stack] = stacks
    expect(stack!.source).toBe("auto")
    expect(stack!.problems).toEqual([])
    expect(stack!.tiers.$$$).toEqual({
      name: "Claude Opus 5.5",
      api: [
        "anthropic/claude-opus-5-5",
        "bedrock/anthropic.claude-opus-5-5-20251101-v1:0",
        "openrouter/anthropic/claude-opus-5-5",
      ],
      acp: ["acp-claude/opus", "acp-claude/claude-opus-5-5"],
    })
    expect(stack!.tiers.$$?.acp).toEqual(["acp-claude/sonnet"])
    expect(stack!.tiers.$?.acp).toEqual([])
    expect(stack!.tiers.$$$$).toBeUndefined()
  })

  test("unknown-tier models are placed by cost quartile within their maker", () => {
    const models = [
      model("qwen", "qwen-long", "qwen-long", 4),
      model("qwen", "qwen-max", "qwen-max", 1),
      model("qwen", "qwen-turbo", "qwen-turbo", 3),
      model("qwen", "qwen-plus", "qwen-plus", 2),
      model("qwen", "qwen-free", "qwen-free"),
      model("other", "mystery-7b", "Mystery", 9),
    ]
    const [stack] = HiveStack.autoStacks(models, [])
    expect(stack!.name).toBe("Qwen")
    expect(stack!.tiers.$?.name).toBe("qwen-max")
    expect(stack!.tiers.$$?.name).toBe("qwen-plus")
    expect(stack!.tiers.$$$?.name).toBe("qwen-turbo")
    expect(stack!.tiers.$$$$?.name).toBe("qwen-long")
  })

  test("harness models without a known family are skipped", () => {
    const stacks = HiveStack.autoStacks(
      [model("anthropic", "claude-sonnet-5-0", "Claude Sonnet 5", 15)],
      [harness("acp-claude", [{ id: "default", name: "Default" }])],
    )
    expect(stacks[0]!.tiers.$$?.acp).toEqual([])
  })
})

describe("HiveStack.customStack", () => {
  test("reports one problem per route whose provider or harness is not available, ignoring #variant", () => {
    const file: Hive.StackFile = {
      name: "mine",
      tiers: {
        $: "acp-codex/gpt-5",
        $$: "acp-claude/opus#high",
        $$$: "missing/x",
      },
    }
    const stack = HiveStack.customStack(file, new Set(["acp-claude/opus", "openai/gpt-5-mini"]))
    expect(stack.name).toBe("mine")
    expect(stack.source).toBe("custom")
    expect(stack.problems).toEqual([
      "Harness route acp-codex/gpt-5 is not available: its harness was not found.",
      "Model missing/x is not available: its provider is not connected.",
    ])
  })

  test("routes api and acp entries by provider", () => {
    const file: Hive.StackFile = {
      name: "mine",
      tiers: { $: "openai/gpt-5-mini", $$: "acp-claude/opus#high" },
    }
    const stack = HiveStack.customStack(file, new Set(["openai/gpt-5-mini", "acp-claude/opus"]))
    expect(stack.tiers.$).toEqual({ name: "gpt-5-mini", api: ["openai/gpt-5-mini"], acp: [] })
    expect(stack.tiers.$$).toEqual({ name: "opus", api: [], acp: ["acp-claude/opus#high"] })
    expect(stack.problems).toEqual([])
  })
})

describe("HiveStack.tierModel", () => {
  const a = stackModel("a", ["p/a"])
  const c = stackModel("c", ["p/c"])
  const d = stackModel("d", ["p/d"])

  test("exact tier wins", () => {
    expect(HiveStack.tierModel(stackOf({ $: a, $$$: c }), "$")).toBe(a)
  })

  test("falls back to the nearest lower tier before a higher one", () => {
    expect(HiveStack.tierModel(stackOf({ $: a, $$$: c }), "$$")).toBe(a)
    expect(HiveStack.tierModel(stackOf({ $: a, $$$: c }), "$$$$")).toBe(c)
    expect(HiveStack.tierModel(stackOf({ $: a, $$$$: d }), "$$$")).toBe(a)
  })

  test("falls back to the nearest higher tier when no lower one exists", () => {
    expect(HiveStack.tierModel(stackOf({ $$$: c, $$$$: d }), "$$")).toBe(c)
    expect(HiveStack.tierModel(stackOf({}), "$$")).toBeUndefined()
  })
})

describe("HiveStack.pickRoute", () => {
  const both = stackModel("m", ["api/m"], ["acp-x/m"])

  test("prefers acp by default", () => {
    expect(HiveStack.pickRoute(both, undefined)).toBe("acp-x/m")
  })

  test("prefers api when asked", () => {
    expect(HiveStack.pickRoute(both, "api")).toBe("api/m")
  })

  test("falls back to the other kind when the preferred one is empty", () => {
    expect(HiveStack.pickRoute(stackModel("m", ["api/m"]), "acp")).toBe("api/m")
    expect(HiveStack.pickRoute(stackModel("m", [], ["acp-x/m"]), "api")).toBe("acp-x/m")
    expect(HiveStack.pickRoute(stackModel("m", []), "api")).toBeUndefined()
  })
})

describe("HiveStack.resolve", () => {
  const stack = stackOf({ $$: stackModel("m", ["api/m"], ["acp-x/m"]) })
  const agent = { name: "scout", tier: "$" as const }

  test("uses the tier model and the stack's route kind", () => {
    const state: Hive.State = { routeKind: { test: "api" }, pins: {} }
    expect(HiveStack.resolve({ stack, state, swarm: "s", agent })).toBe("api/m")
  })

  test("defaults to acp when the stack has no route kind", () => {
    const state: Hive.State = { routeKind: {}, pins: {} }
    expect(HiveStack.resolve({ stack, state, swarm: "s", agent })).toBe("acp-x/m")
  })

  test("a pin wins over the stack, even when the stack is missing", () => {
    const state: Hive.State = { routeKind: {}, pins: { s: { scout: "pinned/p" } } }
    expect(HiveStack.resolve({ stack, state, swarm: "s", agent })).toBe("pinned/p")
    expect(HiveStack.resolve({ stack: undefined, state, swarm: "s", agent })).toBe("pinned/p")
  })

  test("a pin in another swarm does not apply", () => {
    const state: Hive.State = { routeKind: {}, pins: { other: { scout: "pinned/p" } } }
    expect(HiveStack.resolve({ stack, state, swarm: "s", agent })).toBe("acp-x/m")
  })

  test("undefined when the stack is missing or empty", () => {
    const state: Hive.State = { routeKind: {}, pins: {} }
    expect(HiveStack.resolve({ stack: undefined, state, swarm: "s", agent })).toBeUndefined()
    expect(HiveStack.resolve({ stack: stackOf({}), state, swarm: "s", agent })).toBeUndefined()
  })
})
