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

// Windows requires Developer Mode or elevation to create symlinks.
test.skipIf(process.platform === "win32")("adding and removing plugins keeps a symlinked config and updates its target", async () => {
  await using root = await tmpdir()
  const target = path.join(root.path, "dotfiles", "opencode.json")
  const link = path.join(root.path, "config", "opencode.json")
  await mkdir(path.dirname(target), { recursive: true })
  await mkdir(path.dirname(link), { recursive: true })
  await Bun.write(target, JSON.stringify({ plugins: ["opencode-a", "opencode-b"] }))
  await symlink(target, link)

  expect(await removePluginConfig(link, "opencode-a")).toBe(true)
  expect((await lstat(link)).isSymbolicLink()).toBe(true)
  expect(await Bun.file(target).json()).toEqual({ plugins: ["opencode-b"] })

  expect(await writePluginConfig(link, "opencode-c")).toBe(true)
  expect((await lstat(link)).isSymbolicLink()).toBe(true)
  expect(await Bun.file(target).json()).toEqual({ plugins: ["opencode-b", "opencode-c"] })
})

// Windows requires Developer Mode or elevation to create symlinks.
test.skipIf(process.platform === "win32")("adding a plugin through a symlink whose target does not exist creates the target", async () => {
  await using root = await tmpdir()
  const target = path.join(root.path, "dotfiles", "opencode.json")
  const link = path.join(root.path, "config", "opencode.json")
  await mkdir(path.dirname(link), { recursive: true })
  await symlink(target, link)

  expect(await writePluginConfig(link, "opencode-a")).toBe(true)
  expect((await lstat(link)).isSymbolicLink()).toBe(true)
  expect(await Bun.file(target).json()).toEqual({ plugins: ["opencode-a"] })
})

// Windows requires Developer Mode or elevation to create symlinks.
test.skipIf(process.platform === "win32")("adding a plugin through a relative dangling symlink resolves from the real directory", async () => {
  await using root = await tmpdir()
  const dotfiles = path.join(root.path, "dotfiles")
  const config = path.join(root.path, "config")
  await mkdir(path.join(dotfiles, "opencode"), { recursive: true })
  await symlink(path.join(dotfiles, "opencode"), config)
  const link = path.join(config, "opencode.json")
  await symlink("../shared/opencode.json", link)

  expect(await writePluginConfig(link, "opencode-a")).toBe(true)
  expect((await lstat(link)).isSymbolicLink()).toBe(true)
  expect(await Bun.file(path.join(dotfiles, "shared", "opencode.json")).json()).toEqual({ plugins: ["opencode-a"] })
})

test("changing a plugin version preserves its options and JSONC comments", async () => {
  await using root = await tmpdir()
  const file = path.join(root.path, "opencode.jsonc")
  const text = '{ "plugins": [ /* configured */ { "package": "example@1", "options": { "enabled": false } } ] }'
  await Bun.write(file, text)

  expect(await writePluginConfig(file, "example@2")).toBe(true)
  expect(await Bun.file(file).text()).toBe(text.replace("example@1", "example@2") + "\n")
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
