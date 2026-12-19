import { mkdirSync, mkdtempSync, rmSync, symlinkSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import path from "node:path"
import { real } from "./compat.js"
import { resolveEntry } from "./entry"

// Windows needs privileges for real symlinks; junctions need none and resolve the same way here.
const linkDir = (target: string, at: string) =>
  symlinkSync(target, at, process.platform === "win32" ? "junction" : "dir")

test("a retargeted plugin directory resolves its new TUI module (#71081)", () => {
  const store = mkdtempSync(path.join(tmpdir(), "opencode-entry-"))
  const v1 = path.join(store, "v1")
  const v2 = path.join(store, "v2")
  for (const version of [v1, v2]) {
    mkdirSync(path.join(version, "src"), { recursive: true })
    writeFileSync(path.join(version, "tui.ts"), "export default { id: 'repro.plugin' }")
  }
  const link = path.join(store, "plugin")
  linkDir(v1, link)
  try {
    const first = resolveEntry(link)
    expect("entry" in first && real(first.entry) === real(path.join(v1, "tui.ts"))).toBe(true)
    rmSync(link)
    linkDir(v2, link)
    const second = resolveEntry(link)
    expect("entry" in second && real(second.entry) === real(path.join(v2, "tui.ts"))).toBe(true)
  } finally {
    rmSync(link, { force: true })
  }
})

test("a TUI module outside the plugin's directory still fails containment", () => {
  const store = mkdtempSync(path.join(tmpdir(), "opencode-entry-"))
  const src = path.join(store, "src")
  mkdirSync(src, { recursive: true })
  writeFileSync(path.join(src, "index.ts"), "export default { id: 'repro.plugin' }")
  // The plugin directory holds a link out to the module, so the resolved entry escapes it.
  const dir = path.join(store, "plugin")
  mkdirSync(dir, { recursive: true })
  linkDir(src, path.join(dir, "tui"))
  const resolved = resolveEntry(dir)
  expect("error" in resolved && resolved.error.includes("outside the plugin's directory")).toBe(true)
})
