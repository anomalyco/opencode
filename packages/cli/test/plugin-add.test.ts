import { expect, test } from "bun:test"
import { mkdir, writeFile } from "node:fs/promises"
import path from "node:path"
import { Host } from "@opencode/plugin/host"
import { configurationTarget, legacyGuiWarning } from "../src/commands/handlers/plugin/add"
import { tmpdir } from "./fixture/tmpdir"

const name = "@fixture/plugin"
const parts = {
  server: { ".": "./index.js" },
  tui: { "./tui": "./tui.js" },
  gui: { "./gui-experimental": "./gui/plugin.toml" },
  legacyGui: { "./gui-experimental": "./gui-experimental.cjs" },
}

test.each([
  { parts: ["gui"] as const, target: "server", warns: false },
  { parts: ["tui", "gui"] as const, target: "server", warns: false },
  { parts: ["server"] as const, target: "server", warns: false },
  { parts: ["server", "tui", "gui"] as const, target: "server", warns: false },
  { parts: ["legacyGui"] as const, target: "server", warns: true },
  { parts: ["server", "legacyGui"] as const, target: "server", warns: true },
  { parts: ["tui"] as const, target: "tui", warns: false },
  { parts: [] as const, target: undefined, warns: false },
])("configures a package with $parts parts in the $target config", async (input) => {
  await using root = await tmpdir()
  const directory = path.join(root.path, "node_modules", name)
  const exports = Object.assign({}, ...input.parts.map((part) => parts[part]))
  await mkdir(directory, { recursive: true })
  await Promise.all([
    writeFile(path.join(directory, "package.json"), JSON.stringify({ name, exports })),
    ...Object.values(exports).map(async (file) => {
      const target = path.join(directory, String(file))
      await mkdir(path.dirname(target), { recursive: true })
      await writeFile(target, "")
    }),
  ])

  const entrypoints = Host.resolve({ directory, name })
  expect(configurationTarget(entrypoints)).toBe(input.target)
  const warning = legacyGuiWarning(name, entrypoints)
  if (input.warns) {
    expect(warning).toContain("legacy CommonJS")
    expect(warning).toContain("plugin.toml")
  } else {
    expect(warning).toBeUndefined()
  }
})
