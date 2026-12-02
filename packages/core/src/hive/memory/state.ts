export * as HiveMemoryState from "./state.js"

import { readdir } from "node:fs/promises"
import path from "node:path"
import { HiveMemoryVault } from "./vault.js"

/** Rewrites STATE.md from the vault's current contents; the `updated:` line alone never causes a rewrite. */
export async function write(root: string, now: Date) {
  const vault = HiveMemoryVault.paths(root)
  const state = await HiveMemoryVault.readState(root)
  const modules = (await readdir(vault.modules).catch(() => []))
    .filter((name) => name.endsWith(".md"))
    .map((name) => name.slice(0, -3))
    .toSorted()
  const specs = (await readdir(vault.specs, { withFileTypes: true }).catch(() => []))
    .filter((entry) => entry.isDirectory())
    .map((entry) => entry.name)
    .toSorted()
  const history = (await Bun.file(vault.history).text().catch(() => ""))
    .split(/\r?\n/)
    .filter((line) => line.startsWith("- "))
    .slice(-10)
  const content =
    [
      "---",
      'title: "Hive state"',
      "type: state",
      `updated: ${now.toISOString()}`,
      "tags: [hive, state]",
      "---",
      "",
      "# Hive state",
      "",
      "## Active swarm",
      state.swarm ?? "none",
      "",
      "## Modules",
      ...(modules.length === 0 ? ["- none"] : modules.map((name) => `- [[${name}]]`)),
      "",
      "## Specs",
      ...(specs.length === 0 ? ["- none"] : specs.map((name) => `- [[${path.posix.join("openspec/specs", name, "spec")}]]`)),
      "",
      "## Recent changes",
      ...(history.length === 0 ? ["- none"] : history),
    ].join("\n") + "\n"
  return HiveMemoryVault.writeIfChanged(vault.stateFile, content)
}
