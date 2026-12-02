export * as HiveMemoryTouched from "./touched.js"

import { stat } from "node:fs/promises"
import path from "node:path"

export const isHiveAgent = (agent: string | undefined) => agent?.startsWith("hive/") === true

/** Active swarm name of a `hive/<swarm>/<agent>` id. */
export const swarmOf = (agent: string) => {
  const parts = agent.split("/")
  return parts[0] === "hive" && parts.length >= 3 ? parts[1] : undefined
}

const FILE_TOOLS = new Set(["read", "edit", "write"])

/** Absolute paths that a completed read, edit, write or patch call touched. */
export function pathsOf(tool: string, input: unknown, directory: string): string[] {
  if (typeof input !== "object" || input === null) return []
  const record = input as Record<string, unknown>
  const raw = (() => {
    if (FILE_TOOLS.has(tool)) return typeof record.path === "string" ? [record.path] : []
    if (tool === "patch" && typeof record.patchText === "string") return patchFiles(record.patchText)
    return []
  })()
  return raw.map((item) => path.resolve(directory, item))
}

function patchFiles(patch: string) {
  return [...patch.matchAll(/^\*\*\* (?:Add File|Update File|Delete File|Move to): (.+?)\s*$/gm)].map((match) => match[1])
}

/**
 * Folder, relative to `root` with `/` separators (`""` is the root), that a touched path belongs to. A directory is its
 * own folder; a file, including one that no longer exists, belongs to its parent. Paths outside `root`, inside `.hive`,
 * `.git` or `node_modules` have no folder.
 */
export async function folderOf(root: string, target: string) {
  const info = await stat(target).catch(() => undefined)
  const directory = info?.isDirectory() ? target : path.dirname(target)
  const relative = path.relative(root, directory).split(path.sep).join("/")
  if (relative === ".." || relative.startsWith("../") || path.isAbsolute(relative)) return undefined
  const segments = relative === "" ? [] : relative.split("/")
  if (segments.some((segment) => segment === ".hive" || segment === ".git" || segment === "node_modules")) return undefined
  return relative
}
