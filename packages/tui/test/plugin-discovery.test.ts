import { expect, test } from "bun:test"
import fs from "node:fs/promises"
import os from "node:os"
import path from "node:path"
import { localPluginDirectories, mergePluginTargets } from "../src/plugin/discovery"

test("deduplicates equivalent local plugin targets while retaining the final source", () => {
  const directory = "/project"
  const discovered = { entry: "/project/.opencode/plugins/example", install: true, optional: true }
  const server = { entry: "./.opencode/plugins/example", install: false, optional: true }

  expect(mergePluginTargets([discovered, server], directory)).toEqual([server])
})

test("preserves the first target position when a later source overrides it", () => {
  const first = { entry: "example", install: true, optional: true }
  const other = { entry: "other", install: true, optional: true }
  const configured = { entry: { package: "example", options: { enabled: true } }, install: true, optional: false }

  expect(mergePluginTargets([first, other, configured], "/project")).toEqual([configured, other])
})

test("localPluginDirectories includes all global config directories before project directories", async () => {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), "opencode-plugin-dirs-"))
  try {
    const base = path.join(root, "base")
    const override = path.join(root, "override")
    const alias = path.join(root, "alias")
    const project = path.join(root, "project")
    await fs.mkdir(override, { recursive: true })
    await fs.symlink(override, alias, process.platform === "win32" ? "junction" : undefined)
    await fs.mkdir(path.join(project, ".git"), { recursive: true })
    expect(await localPluginDirectories(project, [base, alias, override])).toEqual([
      path.join(base, "plugins"),
      path.join(override, "plugins"),
      path.join(project, ".opencode", "plugins"),
    ])
  } finally {
    await fs.rm(root, { recursive: true, force: true })
  }
})
