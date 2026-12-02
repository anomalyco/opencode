import { describe, expect, test } from "bun:test"
import { createTitleModelOptions } from "./title-model"

describe("createTitleModelOptions", () => {
  test("prepends Automatic, sorts by provider popularity then name, and preserves unknown configured models", () => {
    const catalog = [
      { id: "zeta", name: "Zeta", provider: { id: "zzz", name: "ZZZ" } },
      { id: "claude-sonnet-4", name: "Claude Sonnet 4", provider: { id: "anthropic", name: "Anthropic" } },
      { id: "claude-haiku-5-5", name: "Claude Haiku 5.5", provider: { id: "anthropic", name: "Anthropic" } },
    ]

    expect(
      createTitleModelOptions({
        automaticLabel: "Automatic",
        current: "custom/my-title-model#low",
        models: catalog,
      }),
    ).toEqual([
      { value: "", label: "Automatic", group: "" },
      { value: "custom/my-title-model#low", label: "custom/my-title-model#low", group: "" },
      { value: "anthropic/claude-haiku-5-5", label: "Claude Haiku 5.5", group: "Anthropic" },
      { value: "anthropic/claude-sonnet-4", label: "Claude Sonnet 4", group: "Anthropic" },
      { value: "zzz/zeta", label: "Zeta", group: "ZZZ" },
    ])

    // A configured model present in the catalog must not be duplicated at the top of the list.
    expect(
      createTitleModelOptions({
        automaticLabel: "Automatic",
        current: "anthropic/claude-haiku-5-5",
        models: catalog,
      }),
    ).toEqual([
      { value: "", label: "Automatic", group: "" },
      { value: "anthropic/claude-haiku-5-5", label: "Claude Haiku 5.5", group: "Anthropic" },
      { value: "anthropic/claude-sonnet-4", label: "Claude Sonnet 4", group: "Anthropic" },
      { value: "zzz/zeta", label: "Zeta", group: "ZZZ" },
    ])
  })
})
