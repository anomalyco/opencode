import { expect, test } from "bun:test"
import { lstat, mkdir, symlink, writeFile } from "node:fs/promises"
import path from "node:path"
import { Host } from "@opencode/plugin/host"
import { configurationTarget, legacyGuiWarning, writePluginConfig } from "../src/commands/handlers/plugin/add"
import { removePluginConfig } from "../src/commands/handlers/plugin/remove"
import { tmpdir } from "./fixture/tmpdir"

const name = "@fixture/plugin"

test("adding a new version replaces the configured package in place", async () => {
  await using root = await tmpdir()
  const file = path.join(root.path, "opencode.json")
  const other = ["@fixture/plugin-extra@1", "github:fixture/plugin#main"]
  await Bun.write(file, JSON.stringify({ plugins: [name + "@1.0.0", ...other] }))

  expect(await writePluginConfig(file, name + "@2.0.0")).toBe(true)
  expect(await Bun.file(file).json()).toEqual({ plugins: [name + "@2.0.0", ...other] })
  expect(await writePluginConfig(file, name + "@2.0.0")).toBe(false)
})

test("changing a plugin version preserves its options and JSONC comments", async () => {
  await using root = await tmpdir()
  const file = path.join(root.path, "opencode.jsonc")
  const text = '{ "plugins": [ /* configured */ { "package": "example@1", "options": { "enabled": false } } ] }'
  await Bun.write(file, text)

  expect(await writePluginConfig(file, "example@2")).toBe(true)
  expect(await Bun.file(file).text()).toBe(text.replace("example@1", "example@2") + "\n")
})

// Creating symlinks requires privileges on Windows.
test.skipIf(process.platform === "win32")("adding and removing a plugin keeps a symlinked config", async () => {
  await using root = await tmpdir()
  const target = path.join(root.path, "dotfiles.json")
  const file = path.join(root.path, "opencode.json")
  await Bun.write(target, JSON.stringify({ plugins: ["github:fixture/first"] }))
  await symlink(target, file)

  expect(await writePluginConfig(file, "github:fixture/second")).toBe(true)
  expect((await lstat(file)).isSymbolicLink()).toBe(true)
  expect(await Bun.file(target).json()).toEqual({ plugins: ["github:fixture/first", "github:fixture/second"] })

  expect(await removePluginConfig(file, "github:fixture/first")).toBe(true)
  expect((await lstat(file)).isSymbolicLink()).toBe(true)
  expect(await Bun.file(target).json()).toEqual({ plugins: ["github:fixture/second"] })
})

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
