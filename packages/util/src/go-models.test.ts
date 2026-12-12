import { describe, expect, test } from "bun:test"
import { balanceTwins, goFirst } from "./go-models.js"

const zen = (modelID: string, free = false) => ({ providerID: "opencode", modelID, free })
const go = (modelID: string) => ({ providerID: "opencode-go", modelID, free: false })
const ref = (item: { providerID: string; modelID: string }) => item

describe("balanceTwins", () => {
  test("marks the paid OpenCode copy of a model Go also serves", () => {
    expect(balanceTwins([zen("deepseek-v4.1-flash"), zen("claude-sonnet-5"), go("deepseek-v4.1-flash")])).toEqual(
      new Set(["deepseek-v4.1-flash"]),
    )
  })

  test("marks nothing without Go models", () => {
    expect(
      balanceTwins([
        zen("deepseek-v4.1-flash"),
        { providerID: "deepseek", modelID: "deepseek-v4.1-flash", free: false },
      ]).size,
    ).toBe(0)
  })

  test("leaves free models out", () => {
    expect(balanceTwins([zen("glm-5.3", true), go("glm-5.3")]).size).toBe(0)
  })
})

describe("goFirst", () => {
  test("moves the Go copy directly ahead of the OpenCode copy", () => {
    const items = [
      { providerID: "openai", modelID: "gpt-6" },
      { providerID: "opencode", modelID: "kimi-k3" },
      { providerID: "anthropic", modelID: "claude-sonnet-5" },
      { providerID: "opencode-go", modelID: "kimi-k3" },
    ]

    expect(goFirst(items, ref).map((item) => `${item.providerID}:${item.modelID}`)).toEqual([
      "openai:gpt-6",
      "opencode-go:kimi-k3",
      "opencode:kimi-k3",
      "anthropic:claude-sonnet-5",
    ])
  })

  test("keeps the order when no model is listed twice", () => {
    const items = [
      { providerID: "opencode", modelID: "kimi-k3" },
      { providerID: "opencode-go", modelID: "glm-5.3" },
    ]

    expect(goFirst(items, ref)).toEqual(items)
  })
})
