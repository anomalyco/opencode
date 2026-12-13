import { describe, expect, test } from "bun:test"
import { firstAllowedGoModel, type GoModelRef } from "./go-models.js"

const ref = (item: GoModelRef) => item

describe("firstAllowedGoModel", () => {
  test("skips a model that needs Global regions and returns the next Go model", () => {
    const models = [
      { providerID: "opencode-go", modelID: "deepseek-v4-pro" },
      { providerID: "opencode", modelID: "big-pickle" },
      { providerID: "opencode-go", modelID: "kimi-k3" },
    ]

    expect(firstAllowedGoModel(models, ref)).toBe(models[2]!)
  })

  test("skips deprecated models", () => {
    const models = [
      { providerID: "opencode-go", modelID: "old-go", status: "deprecated" },
      { providerID: "opencode-go", modelID: "new-go", status: "active" },
    ]

    expect(firstAllowedGoModel(models, ref)).toBe(models[1]!)
  })

  test("picks the lowest featured rank over a newer free model listed first", () => {
    const models = [
      { providerID: "opencode-go", modelID: "muse-ember-1.1-free" },
      { providerID: "opencode-go", modelID: "glm-5.3", featuredRank: 2 },
      { providerID: "opencode-go", modelID: "kimi-k3", featuredRank: 1 },
    ]

    expect(firstAllowedGoModel(models, ref)).toBe(models[2]!)
  })

  test("skips featured models the workspace cannot use, for either reason", () => {
    const models: GoModelRef[] = [
      { providerID: "opencode-go", modelID: "contributor-go", featuredRank: 1, unavailable: ["training"] },
      { providerID: "opencode-go", modelID: "deepseek-v4-pro", featuredRank: 2, unavailable: ["region"] },
      { providerID: "opencode-go", modelID: "glm-5.3", featuredRank: 3, unavailable: [] },
    ]

    expect(firstAllowedGoModel(models, ref)).toBe(models[2]!)
  })

  test("keeps catalog order when no usable model is featured", () => {
    const models: GoModelRef[] = [
      { providerID: "opencode-go", modelID: "muse-ember-1.1-free", unavailable: [] },
      { providerID: "opencode-go", modelID: "kimi-k3", unavailable: [] },
    ]

    expect(firstAllowedGoModel(models, ref)).toBe(models[0]!)
  })

  test("an old Console's models keep today's Global-region fallback", () => {
    const models: GoModelRef[] = [
      { providerID: "opencode-go", modelID: "deepseek-v4-pro" },
      { providerID: "opencode-go", modelID: "kimi-k3" },
    ]

    expect(firstAllowedGoModel(models, ref)).toBe(models[1]!)
    // A reason list, even empty, is Console's own answer and replaces the client's Global-region defaults.
    const usable = { providerID: "opencode-go", modelID: "deepseek-v4-pro", unavailable: [] as const }
    expect(firstAllowedGoModel([usable], ref)).toBe(usable)
  })

  test("returns nothing when every Go model needs Global regions or a reason", () => {
    const models = [
      { providerID: "opencode-go", modelID: "deepseek-v4-pro" },
      { providerID: "opencode-go", modelID: "deepseek-v4-flash" },
      { providerID: "opencode", modelID: "big-pickle" },
    ]

    expect(firstAllowedGoModel(models, ref)).toBeUndefined()
    expect(firstAllowedGoModel([{ providerID: "anthropic", modelID: "claude-sonnet-5" }], ref)).toBeUndefined()
    expect(
      firstAllowedGoModel(
        [
          { providerID: "opencode-go", modelID: "contributor-go", unavailable: ["training"] },
          { providerID: "opencode-go", modelID: "deepseek-v4-pro", unavailable: ["region", "training"] },
        ],
        ref,
      ),
    ).toBeUndefined()
  })
})
