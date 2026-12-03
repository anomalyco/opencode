export * as HiveMemoryNotes from "./notes.js"

import { readdir, stat } from "node:fs/promises"
import path from "node:path"
import { Option, Schema } from "effect"
import { HiveMemoryDigest } from "./digest.js"
import { HiveMemoryVault } from "./vault.js"

/**
 * Notes are flat files: `modules/<folder path with / replaced by .>.md`, so Obsidian wikilinks are the bare name
 * (`[[src.tool]]`). The project root folder is `_root`.
 */
export const noteName = (folder: string) => (folder === "" ? "_root" : folder.split("/").join("."))

export interface Scan {
  readonly folder: string
  /** Direct children files, sorted. */
  readonly files: ReadonlyArray<{ readonly name: string; readonly exports: ReadonlyArray<string> }>
  /** Folders reached by relative import specifiers, sorted, never including `folder`. */
  readonly imports: ReadonlyArray<string>
  /** Newest mtime among `files`, in epoch milliseconds. */
  readonly newest: number
}

const SOURCE = /\.(?:[cm]?[jt]s|[jt]sx)$/
const MAX_SOURCE_BYTES = 512 * 1024
const SKIPPED = new Set([".hive", ".git", "node_modules"])

/** Git-visible files of one folder: tracked plus untracked-but-not-ignored. Without a repository, plain files except dotfiles. */
export async function listFiles(root: string, folder: string) {
  const directory = path.join(root, folder)
  const result = await Bun.$`git -C ${directory} ls-files -z --cached --others --exclude-standard -- .`.quiet().nothrow()
  const candidates =
    result.exitCode === 0
      ? result
          .text()
          .split("\0")
          .filter((item) => item !== "" && !item.includes("/"))
      : (await readdir(directory, { withFileTypes: true }).catch(() => []))
          .filter((entry) => entry.isFile() && !entry.name.startsWith("."))
          .map((entry) => entry.name)
  const files: string[] = []
  for (const name of candidates.toSorted()) {
    // `ls-files --cached` still lists a tracked file that was deleted from the working tree.
    if ((await stat(path.join(directory, name)).catch(() => undefined))?.isFile()) files.push(name)
  }
  return files
}

export async function scan(root: string, folder: string): Promise<Scan> {
  const names = await listFiles(root, folder)
  const imports = new Set<string>()
  let newest = 0
  const files: Array<{ name: string; exports: string[] }> = []
  for (const name of names) {
    const file = path.join(root, folder, name)
    const info = await stat(file)
    newest = Math.max(newest, info.mtimeMs)
    if (!SOURCE.test(name) || info.size > MAX_SOURCE_BYTES) {
      files.push({ name, exports: [] })
      continue
    }
    const text = await Bun.file(file).text()
    files.push({ name, exports: exportsOf(text) })
    for (const specifier of importSpecifiers(text)) {
      const target = await importFolder(root, folder, specifier)
      if (target !== undefined && target !== folder) imports.add(target)
    }
  }
  return { folder, files, imports: [...imports].toSorted(), newest }
}

/** Cheap deterministic scan for exported names; `export * as X` counts as `X`. */
export function exportsOf(source: string) {
  const names = new Set<string>()
  for (const match of source.matchAll(
    /^export\s+(?:declare\s+)?(?:async\s+)?(?:function\s*\*?|const|let|var|abstract\s+class|class|interface|type|enum)\s+([A-Za-z_$][\w$]*)/gm,
  ))
    names.add(match[1])
  for (const match of source.matchAll(/^export\s+\*\s+as\s+([A-Za-z_$][\w$]*)/gm)) names.add(match[1])
  return [...names].toSorted()
}

function importSpecifiers(source: string) {
  const specifiers = new Set<string>()
  for (const match of source.matchAll(/(?:\bfrom\s*|\bimport\s*\(?\s*|\brequire\s*\(\s*)["'](\.{1,2}(?:\/[^"']*)?)["']/g))
    specifiers.add(match[1])
  return [...specifiers]
}

async function importFolder(root: string, folder: string, specifier: string) {
  const target = path.resolve(root, folder, specifier)
  const directory = (await stat(target).catch(() => undefined))?.isDirectory() ? target : path.dirname(target)
  const relative = path.relative(root, directory).split(path.sep).join("/")
  if (relative === ".." || relative.startsWith("../") || path.isAbsolute(relative)) return undefined
  if (relative.split("/").some((segment) => SKIPPED.has(segment))) return undefined
  return relative
}

const quote = (value: string) => JSON.stringify(value)

function frontmatter(type: "module" | "stub", folder: string, now: Date) {
  return [
    "---",
    `title: ${quote(folder === "" ? "(root)" : folder)}`,
    `type: ${type}`,
    `path: ${quote(folder)}`,
    `updated: ${now.toISOString()}`,
    `tags: [hive, ${type}]`,
    "---",
    "",
  ]
}

export function renderModule(input: {
  scan: Scan
  now: Date
  digests: ReadonlyArray<HiveMemoryDigest.Stored>
}) {
  const { scan } = input
  return (
    [
      ...frontmatter("module", scan.folder, input.now),
      `# ${scan.folder === "" ? "(root)" : scan.folder}`,
      "",
      "## Files",
      ...scan.files.flatMap((file) => [
        `- \`${file.name}\``,
        ...(file.exports.length === 0 ? [] : [`  - exports: ${file.exports.map((item) => `\`${item}\``).join(", ")}`]),
      ]),
      "",
      "## Imports",
      ...(scan.imports.length === 0 ? ["- none"] : scan.imports.map((item) => `- [[${noteName(item)}]]`)),
      "",
      HiveMemoryDigest.render(input.digests),
    ]
      .join("\n")
      .trimEnd() + "\n"
  )
}

/** `linkedFrom` holds note names (see {@link noteName}). */
export function renderStub(input: { folder: string; now: Date; linkedFrom: ReadonlyArray<string> }) {
  return (
    [
      ...frontmatter("stub", input.folder, input.now),
      `# ${input.folder === "" ? "(root)" : input.folder}`,
      "",
      "Neighbour of a touched folder; not scanned in full yet.",
      "",
      "## Linked from",
      ...input.linkedFrom.toSorted().map((item) => `- [[${item}]]`),
    ].join("\n") + "\n"
  )
}

const noteFile = (root: string, folder: string) => path.join(HiveMemoryVault.paths(root).modules, `${noteName(folder)}.md`)

const readNote = (file: string) =>
  Bun.file(file)
    .text()
    .catch(() => undefined)

/**
 * Writes the full note of every touched folder (and of every folder a digest names) and a stub for each folder one
 * import hop away that has no full note. Existing digests survive a rebuild unless they are stale. Returns the notes
 * that changed.
 */
export async function rebuild(input: {
  root: string
  now: Date
  touched: ReadonlySet<string>
  digests?: ReadonlyMap<string, ReadonlyArray<HiveMemoryDigest.Stored>>
}) {
  const changed: string[] = []
  const scanned: Scan[] = []
  const folders = new Set([...input.touched, ...(input.digests?.keys() ?? [])])
  for (const folder of [...folders].toSorted()) {
    const result = await scan(input.root, folder)
    if (result.files.length === 0) continue
    scanned.push(result)
    const file = noteFile(input.root, folder)
    const stored = HiveMemoryDigest.parse((await readNote(file)) ?? "")
    const digests = HiveMemoryDigest.refresh([...stored, ...(input.digests?.get(folder) ?? [])], result.newest)
    if (await HiveMemoryVault.writeIfChanged(file, renderModule({ scan: result, now: input.now, digests })))
      changed.push(file)
  }

  const full = new Set(scanned.map((item) => item.folder))
  const linked = new Map<string, Set<string>>()
  for (const item of scanned)
    for (const target of item.imports) {
      if (full.has(target)) continue
      linked.set(target, (linked.get(target) ?? new Set()).add(item.folder))
    }
  for (const [folder, from] of [...linked].toSorted(([a], [b]) => a.localeCompare(b))) {
    const file = noteFile(input.root, folder)
    const existing = await readNote(file)
    if (existing?.includes("\ntype: module\n")) continue
    if ((await listFiles(input.root, folder)).length === 0) continue
    const previous = [...(existing?.matchAll(/^- \[\[([^\]]+)\]\]$/gm) ?? [])].map((match) => match[1])
    const linkedFrom = new Set([...[...from].map(noteName), ...previous])
    if (
      await HiveMemoryVault.writeIfChanged(
        file,
        renderStub({ folder, now: input.now, linkedFrom: [...linkedFrom] }),
      )
    )
      changed.push(file)
  }
  return changed
}

/** Marks digests stale in notes that were not rebuilt, so STATE and readers see that the folder changed. */
export async function markStale(root: string, now: Date) {
  const changed: string[] = []
  const modules = HiveMemoryVault.paths(root).modules
  for (const name of (await readdir(modules).catch(() => [])).filter((item) => item.endsWith(".md")).toSorted()) {
    const file = path.join(modules, name)
    const text = (await readNote(file)) ?? ""
    const stored = HiveMemoryDigest.parse(text)
    if (stored.length === 0) continue
    const folder = inside(root, Option.getOrUndefined(decodeFolder(/^path: (".*")$/m.exec(text)?.[1] ?? "")))
    if (folder === undefined) continue
    const result = await scan(root, folder)
    if (result.files.length === 0) continue
    const digests = HiveMemoryDigest.mark(stored, result.newest)
    if (digests.every((digest, index) => digest.stale === stored[index].stale)) continue
    if (await HiveMemoryVault.writeIfChanged(file, renderModule({ scan: result, now, digests })))
      changed.push(file)
  }
  return changed
}

const decodeFolder = Schema.decodeUnknownOption(Schema.fromJsonString(Schema.String))

/** The frontmatter is editable text, so its folder must stay inside the project (same rule as digest targets). */
function inside(root: string, folder: string | undefined) {
  if (folder === undefined || path.isAbsolute(folder) || folder === ".." || folder.startsWith("../")) return undefined
  const relative = path.relative(root, path.resolve(root, folder))
  return relative === ".." || relative.startsWith(`..${path.sep}`) || path.isAbsolute(relative) ? undefined : folder
}
