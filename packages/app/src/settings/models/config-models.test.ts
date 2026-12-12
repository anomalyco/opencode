import { describe, expect, test } from "bun:test"
import type { ConfigEntry } from "@opencode/client/promise"
import { configuredModels } from "./config-models"

function document(path: string, providers: Record<string, { models: Record<string, {}> }>) {
  return { type: "document", path, info: { providers } } as ConfigEntry
}

describe("configured models", () => {
  test("merges the global documents and stops at the first directory", () => {
    const models = configuredModels([
      document("/home/opencode.json", { local: { models: { one: {}, two: {} } } }),
      document("/home/opencode.jsonc", {
        local: { models: { three: {} } },
        other: { models: { x: {} } },
      }),
      { type: "directory", path: "/project" } as ConfigEntry,
      document("/project/.opencode/opencode.json", { local: { models: { project: {} } } }),
    ])

    expect([...models.get("local")!]).toEqual(["one", "two", "three"])
    expect([...models.get("other")!]).toEqual(["x"])
  })

  test("a configuration without a directory contributes every document", () => {
    const models = configuredModels([
      document("/home/opencode.json", { local: { models: { one: {} } } }),
      document("/home/opencode.jsonc", { local: { models: { two: {} } } }),
    ])

    expect([...models.get("local")!]).toEqual(["one", "two"])
  })
})
