export * as HiveMemoryVault from "./vault.js"

import { mkdir, readFile, appendFile } from "node:fs/promises"
import path from "node:path"
import { Option, Schema } from "effect"

const decodeJson = Schema.decodeUnknownOption(Schema.fromJsonString(Schema.Unknown))

/** Folder name of the project memory vault, created under the project directory. */
export const name = ".hive"
export const ignoreFilters = ["node_modules/", "dist/", "build/", ".git/"]

export const paths = (root: string) => {
  const vault = path.join(root, name)
  return {
    vault,
    obsidian: path.join(vault, ".obsidian"),
    app: path.join(vault, ".obsidian", "app.json"),
    stateFile: path.join(vault, "STATE.md"),
    history: path.join(vault, "HISTORY.md"),
    modules: path.join(vault, "modules"),
    openspec: path.join(vault, "openspec"),
    specs: path.join(vault, "openspec", "specs"),
    changes: path.join(vault, "openspec", "changes"),
    json: path.join(vault, ".state.json"),
  }
}

export interface State {
  /** sha256 of the last SPEC.md converted into an OpenSpec change. */
  archivedHash?: string
  /** sha256 of the last SPEC.md whose conversion failed, so the same content is not retried on every idle. */
  failedHash?: string
  swarm?: string
}

/** Creates the vault skeleton. Never runs `openspec init`; the OpenSpec folders are made directly. Idempotent. */
export async function ensure(root: string) {
  const target = paths(root)
  await mkdir(target.obsidian, { recursive: true })
  await mkdir(target.modules, { recursive: true })
  await mkdir(target.specs, { recursive: true })
  await mkdir(target.changes, { recursive: true })
  if (!(await Bun.file(target.app).exists()))
    await Bun.write(target.app, JSON.stringify({ userIgnoreFilters: ignoreFilters }, null, 2) + "\n")
  if (!(await Bun.file(target.history).exists())) await Bun.write(target.history, "# History\n\n")
  await excludeFromGit(root)
}

/** Appends `.hive/` to the repository's `info/exclude` once. Does nothing outside a git repository. */
export async function excludeFromGit(root: string) {
  const result = await Bun.$`git -C ${root} rev-parse --git-path info/exclude`.quiet().nothrow()
  if (result.exitCode !== 0) return
  const relative = result.text().trim()
  if (!relative) return
  const file = path.resolve(root, relative)
  const entry = `${name}/`
  const current = await readFile(file, "utf8").catch(() => undefined)
  if (current?.split(/\r?\n/).some((line) => line.trim() === entry || line.trim() === name)) return
  await mkdir(path.dirname(file), { recursive: true })
  await appendFile(file, (current === undefined || current === "" || current.endsWith("\n") ? "" : "\n") + entry + "\n")
}

export async function readState(root: string): Promise<State> {
  const text = await Bun.file(paths(root).json)
    .text()
    .catch(() => "")
  if (!text) return {}
  const parsed = Option.getOrUndefined(decodeJson(text))
  if (typeof parsed !== "object" || parsed === null) return {}
  const record = parsed as Record<string, unknown>
  return {
    archivedHash: typeof record.archivedHash === "string" ? record.archivedHash : undefined,
    failedHash: typeof record.failedHash === "string" ? record.failedHash : undefined,
    swarm: typeof record.swarm === "string" ? record.swarm : undefined,
  }
}

export async function writeState(root: string, state: State) {
  await Bun.write(paths(root).json, JSON.stringify(state, null, 2) + "\n")
}

/** Appends `- <ISO date> [[<note>]] <summary>` to HISTORY.md. */
export async function appendHistory(root: string, input: { date: Date; note: string; summary: string }) {
  const file = paths(root).history
  const current = await Bun.file(file)
    .text()
    .catch(() => "# History\n\n")
  const prefix = current.endsWith("\n") ? "" : "\n"
  await Bun.write(
    file,
    `${current}${prefix}- ${input.date.toISOString()} [[${input.note}]] ${input.summary.replace(/\s+/g, " ").trim()}\n`,
  )
}

/** Writes `content` unless it only differs in the `updated:` frontmatter line. Returns whether the file changed. */
export async function writeIfChanged(file: string, content: string) {
  const current = await Bun.file(file)
    .text()
    .catch(() => undefined)
  if (current !== undefined && stripUpdated(current) === stripUpdated(content)) return false
  await mkdir(path.dirname(file), { recursive: true })
  await Bun.write(file, content)
  return true
}

const stripUpdated = (text: string) => text.replace(/^updated: .*$/m, "")
