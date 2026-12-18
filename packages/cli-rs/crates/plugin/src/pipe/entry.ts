// The TUI module a plugin's directory resolves to, checked against the plugin's real directory.
// Split from `host.ts` so tests can run it against synthetic plugin trees.

import path from "node:path"
import { existsSync, readFileSync } from "node:fs"
import { inside, real } from "./compat.js"

// A confined plugin's resolution the resolve hook refused says so (`is outside the plugin's approved files`).
const OUTSIDE = "is outside the plugin's approved files"

const message = (error: unknown) => (error instanceof Error ? error.message : String(error))

export function resolveEntry(dir: string): { entry: string } | { error: string } | { missing: string } {
  let name: string | undefined
  const file = path.join(dir, "package.json")
  if (existsSync(file)) {
    try {
      const json = JSON.parse(readFileSync(file, "utf8"))
      if (typeof json?.name === "string" && json.exports !== undefined) name = json.name
    } catch {}
  }
  const specifier = name ? `${name}/tui` : path.resolve(dir, "tui")
  const entry = (() => {
    try {
      return Bun.resolveSync(specifier, dir)
    } catch (error) {
      // A confined plugin's resolution the hook refused is its failure; one that finds nothing has no TUI module.
      if (message(error).includes(OUTSIDE)) return { error: message(error) }
      return { missing: message(error) }
    }
  })()
  if (typeof entry !== "string") return entry
  const root = real(dir)
  const contained = (candidate: string) =>
    existsSync(candidate) && inside(root, real(candidate)) && path.relative(root, real(candidate)) !== ""
  if (contained(entry)) return { entry }
  // Bun.resolveSync caches a directory link's target, so once the plugin directory is retargeted
  // under a running client (`ln -sfn`, stow, Nix activation) resolution keeps returning the old
  // store's entry while `real(dir)` names the new one (`opencode#71081`). Resolving from the real
  // directory bypasses that cache; the containment check itself stays.
  if (path.resolve(dir) !== root) {
    const specifier = name ? `${name}/tui` : path.resolve(root, "tui")
    const retry = (() => {
      try {
        return Bun.resolveSync(specifier, root)
      } catch {
        return undefined
      }
    })()
    if (typeof retry === "string" && contained(retry)) return { entry: retry }
  }
  return { error: `its TUI module ${entry} is outside the plugin's directory` }
}
