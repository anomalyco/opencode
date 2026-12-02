export * as HiveMemoryDigest from "./digest.js"

import { stat } from "node:fs/promises"
import path from "node:path"

export type Kind = "scout_digest" | "research_brief"

export interface Block {
  readonly kind: Kind
  readonly target?: string
  /** The whole `<kind ...>…</kind>` block, verbatim. */
  readonly raw: string
}

export interface Stored {
  readonly ts: string
  readonly kind: Kind
  readonly raw: string
  readonly stale: boolean
}

/** Digest and brief blocks in a subagent's final message. */
export function extract(text: string): Block[] {
  return [...text.matchAll(/<(scout_digest|research_brief)\b([^>]*)>[\s\S]*?<\/\1>/g)].map((match) => ({
    kind: match[1] === "scout_digest" ? "scout_digest" : "research_brief",
    target: /\btarget\s*=\s*(?:"([^"]*)"|'([^']*)')/.exec(match[2])?.slice(1).find((value) => value !== undefined),
    raw: match[0],
  }))
}

/**
 * Folders (relative to `root`, `""` is the root) a block belongs to: the `target` when it names an existing file or
 * folder, otherwise the existing paths the block's text mentions.
 */
export async function folders(root: string, block: Block): Promise<string[]> {
  const named = block.target ? await resolve(root, block.target) : undefined
  if (named !== undefined) return [named]
  const mentioned = new Set<string>()
  for (const token of block.raw.match(/[\w@.+-]+(?:\/[\w@.+-]+)+/g) ?? []) {
    if (mentioned.size >= 5) break
    const folder = await resolve(root, token)
    if (folder !== undefined) mentioned.add(folder)
  }
  return [...mentioned].toSorted()
}

async function resolve(root: string, target: string) {
  const absolute = path.resolve(root, target)
  const info = await stat(absolute).catch(() => undefined)
  if (!info) return undefined
  const relative = path.relative(root, info.isDirectory() ? absolute : path.dirname(absolute)).split(path.sep).join("/")
  if (relative === ".." || relative.startsWith("../") || path.isAbsolute(relative)) return undefined
  if (relative.split("/").some((segment) => segment === ".hive" || segment === ".git" || segment === "node_modules"))
    return undefined
  return relative
}

export function render(digests: ReadonlyArray<Stored>) {
  if (digests.length === 0) return ""
  return [
    "## Digests",
    "",
    ...digests.flatMap((digest) => [
      `### ${digest.ts} ${digest.kind}`,
      ...(digest.stale ? ["stale: true"] : []),
      "",
      digest.raw,
      "",
    ]),
  ].join("\n")
}

/** Digests stored in a module note's `## Digests` section. */
export function parse(note: string): Stored[] {
  const start = note.indexOf("\n## Digests\n")
  if (start === -1) return []
  const section = note.slice(start)
  return [...section.matchAll(/^### (\S+) (scout_digest|research_brief)\n(stale: true\n)?\n(<\2\b[\s\S]*?<\/\2>)/gm)].map(
    (match) => ({
      ts: match[1],
      kind: match[2] === "scout_digest" ? "scout_digest" : "research_brief",
      stale: match[3] !== undefined,
      raw: match[4],
    }),
  )
}

/**
 * Digests of the next rebuild: stale ones from earlier rebuilds are dropped, then every digest older than the newest
 * file change in the folder is marked stale.
 */
export function refresh(digests: ReadonlyArray<Stored>, newestFile: number): Stored[] {
  return digests
    .filter((digest) => !digest.stale)
    .map((digest) => ({ ...digest, stale: newestFile > Date.parse(digest.ts) }))
}

/** Marks digests stale without dropping any. */
export const mark = (digests: ReadonlyArray<Stored>, newestFile: number): Stored[] =>
  digests.map((digest) => ({ ...digest, stale: digest.stale || newestFile > Date.parse(digest.ts) }))
