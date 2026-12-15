import path from "node:path"
import type { FileSystemEntry } from "@opencode/client"
import { parseFileLineRange } from "./parse"

export type ReferenceEntry = {
  readonly name: string
  readonly path: string
  readonly hidden?: boolean
}

export type ReferenceMatch<T extends ReferenceEntry = ReferenceEntry> = {
  readonly reference: T
  readonly nested: boolean
  readonly subquery: string
  readonly lineRange?: { startLine: number; endLine?: number }
}

/** The path module for a server's paths, inferred from one of its absolute paths. */
export function serverPathFlavor(directory: string) {
  return /^(?:[a-z]:[\\/]|\\\\|\/\/[^/])/i.test(directory) ? path.win32 : path.posix
}

/** Joins `directory` and `relativePath` using the server's path flavor. */
export function joinServerPath(directory: string, relativePath: string) {
  return serverPathFlavor(directory).join(directory, relativePath)
}

function escapeURLPath(value: string) {
  return value
    .replaceAll("%", "%25")
    .replaceAll("\t", "%09")
    .replaceAll("\n", "%0A")
    .replaceAll("\r", "%0D")
}

/** Builds a `file://` URL for an absolute POSIX, Windows drive, or UNC path on the server. */
export function serverFileURL(file: string) {
  const url = new URL("file:///")
  if (serverPathFlavor(file) === path.win32) {
    const normalized = file.replaceAll("\\", "/")
    if (normalized.startsWith("//")) {
      const rest = normalized.slice(2)
      const slash = rest.indexOf("/")
      url.hostname = slash === -1 ? rest : rest.slice(0, slash)
      url.pathname = escapeURLPath(slash === -1 ? "/" : rest.slice(slash))
      return url
    }
    url.pathname = `/${escapeURLPath(normalized)}`
    return url
  }
  url.pathname = escapeURLPath(file).replaceAll("\\", "%5C")
  return url
}

/**
 * Returns the file-search base for an `@` query, stripping both complete `#start(-end)?` suffixes
 * and a bare trailing `#` while the user is typing a line range.
 */
export function mentionSearchBase(query: string) {
  const base = parseFileLineRange(query).base
  return base.length > 1 && base.endsWith("#") ? base.slice(0, -1) : base
}

/**
 * Matches an `@` autocomplete query against visible configured references.
 * Exact `@alias` stays bare (`nested: false`); `@alias/...` routes into the referenced directory (`nested: true`).
 */
export function matchReferenceQuery<T extends ReferenceEntry>(
  query: string,
  references: readonly T[],
): ReferenceMatch<T> | undefined {
  const parsed = parseFileLineRange(query)
  const base = mentionSearchBase(query)
  const visible = references.filter((item) => !item.hidden)
  const exact = visible.find((item) => item.name === base)
  if (exact) {
    return {
      reference: exact,
      nested: false,
      subquery: "",
      lineRange: parsed.lineRange,
    }
  }

  const nested = visible
    .filter((item) => base.startsWith(`${item.name}/`))
    .toSorted((left, right) => right.name.length - left.name.length)[0]
  if (!nested) return undefined

  return {
    reference: nested,
    nested: true,
    subquery: base.slice(nested.name.length + 1),
    lineRange: parsed.lineRange,
  }
}

/**
 * Resolves a filesystem entry returned from a referenced directory into its alias-prefixed display
 * path and server path, rejecting any path that escapes the referenced directory.
 */
export function resolveReferenceFile(
  rootDir: string,
  alias: string,
  entry: FileSystemEntry,
): { displayPath: string; serverPath: string } | undefined {
  const flavor = serverPathFlavor(rootDir)
  const trimmed = flavor === path.win32 ? entry.path.replace(/^\.[\\/]/, "") : entry.path.replace(/^\.\//, "")
  if (!trimmed || flavor.isAbsolute(trimmed)) return undefined

  const resolved = flavor.resolve(rootDir, trimmed)
  const relative = flavor.relative(rootDir, resolved)
  if (!relative || relative === ".." || relative.startsWith(`..${flavor.sep}`) || flavor.isAbsolute(relative)) {
    return undefined
  }

  const normalized = flavor === path.win32 ? relative.replaceAll("\\", "/") : relative
  const clean = normalized.replace(/^\/+/, "")
  if (!clean) return undefined

  const suffix = entry.type === "directory" && !clean.endsWith("/") ? `${clean}/` : clean
  const serverRelative = entry.type === "directory" ? `${relative}${flavor.sep}` : relative
  return {
    displayPath: `${alias}/${suffix}`,
    serverPath: flavor.join(rootDir, serverRelative),
  }
}
