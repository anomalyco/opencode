import { describe, expect, test } from "bun:test"
import { providerIconID } from "./provider-icon"

describe("providerIconID", () => {
  test.each([
    { name: "the provider ID", provider: { id: "anthropic" }, expected: "anthropic" },
    { name: "the canonical provider", provider: { id: "my-claude", canonical: "anthropic" }, expected: "anthropic" },
    {
      name: "the canonical provider without -token-plan",
      provider: { id: "x", canonical: "zai-token-plan" },
      expected: "zai",
    },
    { name: "the provider ID without console-", provider: { id: "console-openai" }, expected: "openai" },
    { name: "nothing for synthetic", provider: { id: "synthetic" }, expected: undefined },
    { name: "nothing for a provider without a logo", provider: { id: "my-gateway" }, expected: undefined },
  ])("resolves $name", ({ provider, expected }) => {
    expect(providerIconID(provider)).toBe(expected)
  })

  test("prefers a model's vendor prefix over the provider", () => {
    expect(providerIconID({ id: "openrouter" }, "anthropic/claude-opus-4")).toBe("anthropic")
  })

  test("falls back to the provider when the vendor prefix has no logo", () => {
    expect(providerIconID({ id: "openrouter" }, "unknown-vendor/model")).toBe("openrouter")
  })
})
