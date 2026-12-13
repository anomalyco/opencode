import { describe, expect, test } from "bun:test"
import type { ConfigEntry } from "@opencode/client/promise"
import { createRoot, createSignal } from "solid-js"
import { createAgentModelSelection, extractGlobalAgentModels, parseAgentModelRef } from "./agent-models"

type ConfigDocument = Extract<ConfigEntry, { type: "document" }>

const document = (agents: NonNullable<ConfigDocument["info"]["agents"]>): ConfigEntry => ({
  type: "document",
  info: { agents },
})

const directory = (path: string): ConfigEntry => ({
  type: "directory",
  path,
})

describe("agent model selection", () => {
  test("parses provider/model and optional effort variant", () => {
    expect(parseAgentModelRef("")).toBeUndefined()
    expect(parseAgentModelRef("anthropic/claude-haiku-5-5")).toEqual({
      providerID: "anthropic",
      modelID: "claude-haiku-5-5",
    })
    expect(parseAgentModelRef("openrouter/openai/gpt-5-mini#low")).toEqual({
      providerID: "openrouter",
      modelID: "openai/gpt-5-mini",
      variant: "low",
    })
    expect(parseAgentModelRef("anthropic/claude-haiku-5-5#")).toEqual({
      providerID: "anthropic",
      modelID: "claude-haiku-5-5",
    })
    expect(parseAgentModelRef("not-a-model")).toBeUndefined()
  })

  test("extracts global agent models and visible subagents while ignoring project entries", () => {
    const entries: ConfigEntry[] = [
      document({
        title: { model: { providerID: "anthropic", model: "claude-haiku-5-5" } },
        explore: { model: { providerID: "openai", model: "gpt-5-mini", variant: "low" } },
        reviewer: { mode: "subagent", description: "Reviews diffs", model: { providerID: "anthropic", model: "claude-sonnet-4-6" } },
        analyst: { mode: "all", description: "Analyzes traces" },
        secret: { mode: "subagent", hidden: true },
        writer: { mode: "primary" },
        disabledSubagent: { mode: "subagent", disabled: true },
      }),
      document({
        general: { description: "Custom general description" },
      }),
      directory("/project/.opencode"),
      document({
        explore: { model: { providerID: "project", model: "ignored" } },
        projectOnly: { mode: "subagent", description: "Should not appear globally" },
      }),
    ]

    expect(extractGlobalAgentModels(entries)).toEqual({
      models: {
        title: "anthropic/claude-haiku-5-5",
        explore: "openai/gpt-5-mini#low",
        reviewer: "anthropic/claude-sonnet-4-6",
      },
      subagents: [
        { id: "general", builtin: true, description: "Custom general description" },
        { id: "explore", builtin: true },
        { id: "analyst", builtin: false, description: "Analyzes traces" },
        { id: "reviewer", builtin: false, description: "Reviews diffs" },
      ],
    })
  })

  test("omits built-in subagents disabled in global config", () => {
    const entries: ConfigEntry[] = [
      document({
        explore: { disabled: true },
      }),
    ]

    expect(extractGlobalAgentModels(entries)).toEqual({
      models: {},
      subagents: [{ id: "general", builtin: true }],
    })
  })

  test("coalesces model and variant selection from DialogSelectModel into a single config write", async () => {
    const writes: string[] = []

    await createRoot(async (dispose) => {
      try {
        const [current, setCurrent] = createSignal("")

        const selection = createAgentModelSelection(
          {
            ready: Object.assign(() => true, { promise: undefined }),
            listed: () => [],
            find: () => undefined,
            favorite: { list: () => [], toggle() {} },
            setVisibility() {},
          },
          {
            current,
            select: (value) => {
              writes.push(value)
              setCurrent(value)
            },
          },
        )

        selection.set({ providerID: "anthropic", modelID: "claude-haiku-5-5" })
        selection.variant.set("low")
        await Promise.resolve()

        expect(writes).toEqual(["anthropic/claude-haiku-5-5#low"])
        expect(selection.variant.current({ providerID: "anthropic", modelID: "claude-haiku-5-5" })).toBe("low")
        expect(selection.variant.current({ providerID: "openai", modelID: "gpt-5-mini" })).toBeUndefined()

        selection.set({ providerID: "openai", modelID: "gpt-5-mini" })
        await Promise.resolve()

        expect(writes).toEqual(["anthropic/claude-haiku-5-5#low", "openai/gpt-5-mini"])
      } finally {
        dispose()
      }
    })
  })
})
