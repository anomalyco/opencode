export * as Host from "./host.js"

import { existsSync, readFileSync, realpathSync, statSync } from "node:fs"
import path from "node:path"
import { fileURLToPath, pathToFileURL } from "node:url"
import { Option, Schema } from "effect"
import { containsDirectory } from "@opencode/util/path"
import { importModule, resolveModule } from "@opencode/util/runtime-import"

export interface Target {
  readonly directory: string
  readonly name?: string
}

export type GuiEntrypoint =
  | {
      /** A Psychoscript GUI plugin directory identified by its `plugin.toml` manifest file URL. */
      readonly format: "psychoscript"
      readonly manifest: string
    }
  | {
      /** A legacy Electron CommonJS GUI bundle (`.cjs` or `.js`) file URL. */
      readonly format: "legacy-cjs"
      readonly file: string
    }

export interface Entrypoints {
  readonly server?: string
  readonly tui?: string
  readonly rpc?: string
  /**
   * The `./gui-experimental` GUI entrypoint: either a Psychoscript `plugin.toml` manifest (or `plugin.toml` in a
   * local directory without `exports`, excluding contract `2.x` native TUI manifests) or a legacy prebuilt CommonJS
   * bundle (`gui-experimental.cjs` / `.js`).
   */
  readonly gui?: GuiEntrypoint
  /** Diagnostic message when a declared `./gui-experimental` export or local GUI entry is invalid or unsupported. */
  readonly guiError?: string
}

const MISSING_CODES = new Set([
  "ENOENT",
  "ENOTDIR",
  "MODULE_NOT_FOUND",
  "ERR_MODULE_NOT_FOUND",
  "ERR_PACKAGE_PATH_NOT_EXPORTED",
  "ERR_UNSUPPORTED_DIR_IMPORT",
])

const LOCAL_EXTENSIONS = [".ts", ".tsx", ".js", ".jsx", ".mts", ".mjs", ".cts", ".cjs"] as const
const BUN_CONDITIONS = new Set(["bun", "node", "import", "default"])
const NODE_CONDITIONS = new Set(["node", "import", "default"])

export function resolve(input: Target): Entrypoints {
  // Canonicalize before resolving so symlinked local directories always resolve against their live target.
  const directory = realDirectory(input.directory)
  if (directory === undefined) return { server: undefined, tui: undefined, rpc: undefined, gui: undefined }
  // A local directory whose package.json names the package and maps `exports` resolves through them, like the
  // published package; without them it uses the conventional file names at its root. A named package without
  // matching self-referencing `exports` keeps its input path so a symlinked `node_modules/<name>` still resolves.
  const manifest = packageManifest(directory)
  const selfName = typeof manifest?.name === "string" && manifest.exports != null ? manifest.name : undefined
  const localExports = !input.name && selfName !== undefined
  const name = input.name || selfName
  const target: Target =
    input.name && selfName !== input.name ? input : { directory, ...(name !== undefined ? { name } : {}) }
  const entry = (subpaths: readonly string[]) => {
    for (const subpath of subpaths) {
      if (localExports) {
        const resolved = resolveLocalExport(directory, manifest?.exports, subpath)
        if (resolved.file) return resolved.file
        continue
      }
      if (!target.name) {
        const resolved = resolveLocalFile(target.directory, subpath || "index")
        if (resolved) return resolved
        continue
      }
      const specifier = [target.name, subpath].filter(Boolean).join("/")
      try {
        return resolveModule(specifier, target.directory)
      } catch (error) {
        if (!isMissing(error)) throw error
      }
    }
    return undefined
  }
  const server = entry(["server", ""])
  const tui = entry(["tui"])
  const rpc = entry(["rpc"])
  const { gui, guiError } = resolveGui(target, manifest?.exports, localExports, entry)
  return { server, tui, rpc, gui, ...(guiError ? { guiError } : {}) }
}

export function load(entrypoint: string): Promise<unknown> {
  return importModule(entrypoint)
}

/**
 * The id of a plugin without a server part: its package name, or a local directory's name when it has no
 * package.json name. A server part names its plugin in `Plugin.define` instead.
 */
export function packageID(target: Target) {
  if (target.name) return target.name
  const name = packageManifest(target.directory)?.name
  return typeof name === "string" && name ? name : path.basename(target.directory)
}

// The fields resolution reads from a local directory's package.json.
const Manifest = Schema.fromJsonString(
  Schema.Struct({ name: Schema.optional(Schema.Unknown), exports: Schema.optional(Schema.Unknown) }),
)

function resolveGui(
  target: Target,
  exports: unknown,
  localExports: boolean,
  entry: (subpaths: readonly string[]) => string | undefined,
): { readonly gui?: GuiEntrypoint; readonly guiError?: string } {
  try {
    if (target.name) {
      const declared =
        typeof exports === "object" &&
        exports !== null &&
        "./gui-experimental" in exports &&
        (exports as Record<string, unknown>)["./gui-experimental"] != null
      if (localExports) {
        const resolved = resolveLocalExport(target.directory, exports, "gui-experimental")
        if (resolved.file) {
          const gui = classifyGui(resolved.file)
          return gui ? { gui } : { guiError: `Unsupported ./gui-experimental target: ${resolved.file}` }
        }
        if (resolved.error && (declared || !resolved.missing)) return { guiError: resolved.error }
        if (declared) return { guiError: "Unable to resolve ./gui-experimental export" }
        return {}
      }
      let file: string
      try {
        file = resolveModule(`${target.name}/gui-experimental`, target.directory)
      } catch (error) {
        if (declared || !isMissing(error)) {
          return { guiError: error instanceof Error ? error.message : String(error) }
        }
        return {}
      }
      const gui = classifyGui(file)
      return gui ? { gui } : { guiError: `Unsupported ./gui-experimental target: ${file}` }
    }
    const manifest = entry(["plugin.toml"])
    const file =
      manifest && !isNativeTuiManifest(manifest, target.directory)
        ? manifest
        : entry(["gui-experimental.cjs", "gui-experimental.js"])
    if (file) {
      const gui = classifyGui(file)
      return gui ? { gui } : { guiError: `Invalid GUI entrypoint: ${file}` }
    }
    if (manifest) return {}
    const localManifest = path.join(target.directory, "plugin.toml")
    const info = statSync(localManifest, { throwIfNoEntry: false })
    if (info && !info.isFile()) return { guiError: `plugin.toml is not a file: ${localManifest}` }
    return {}
  } catch (error) {
    return { guiError: error instanceof Error ? error.message : String(error) }
  }
}

// Local directories bypass Bun.resolveSync because Bun caches package.json exports, self-references, and file lookups
// for the life of the process. Checking the live filesystem ensures edits, deletions, and files written after an
// initial probe take effect without restarting the server.
function resolveLocalFile(directory: string, subpath: string): string | undefined {
  const base = path.resolve(directory, subpath)
  if (path.extname(base)) {
    const info = statSync(base, { throwIfNoEntry: false })
    return info?.isFile() ? pathToFileURL(base).href : undefined
  }
  for (const ext of LOCAL_EXTENSIONS) {
    const candidate = base + ext
    if (statSync(candidate, { throwIfNoEntry: false })?.isFile()) return pathToFileURL(candidate).href
  }
  if (!statSync(base, { throwIfNoEntry: false })?.isDirectory()) return undefined
  for (const ext of LOCAL_EXTENSIONS) {
    const candidate = path.join(base, `index${ext}`)
    if (statSync(candidate, { throwIfNoEntry: false })?.isFile()) return pathToFileURL(candidate).href
  }
  return undefined
}

type LocalExportResult = { readonly file?: string; readonly error?: string; readonly missing?: boolean }
type ExportTarget = { readonly rel: string } | { readonly error: string }
type ExportMatch =
  | { readonly found: false; readonly error?: string }
  | { readonly found: true; readonly target: unknown; readonly star?: string; readonly error?: undefined }

function resolveLocalExport(directory: string, exportsField: unknown, subpath: string): LocalExportResult {
  const exportKey = subpath ? `./${subpath}` : "."
  const matched = matchExport(exportsField, exportKey)
  if (matched.error) return { error: matched.error }
  if (!matched.found) return {}
  const conditions = process.versions.bun ? BUN_CONDITIONS : NODE_CONDITIONS
  const targets = expandExportTarget(matched.target, conditions, exportKey, matched.star) ?? []
  let lastError: LocalExportResult | undefined
  for (const item of targets) {
    if ("error" in item) {
      lastError = { error: item.error }
      continue
    }
    const invalid = validateExportTarget(directory, item.rel, exportKey)
    if (invalid) {
      lastError = { error: invalid }
      continue
    }
    const candidate = path.resolve(directory, item.rel)
    const info = statSync(candidate, { throwIfNoEntry: false })
    if (!info) {
      lastError = { error: `Missing export target "${item.rel}" for "${exportKey}"`, missing: true }
      continue
    }
    if (!info.isFile()) {
      lastError = { error: `Export target "${item.rel}" for "${exportKey}" is not a file`, missing: true }
      continue
    }
    return { file: pathToFileURL(candidate).href }
  }
  return lastError ?? {}
}

function matchExport(exportsField: unknown, exportKey: string): ExportMatch {
  if (exportsField === null || exportsField === undefined) return { found: false }
  if (typeof exportsField === "string" || Array.isArray(exportsField)) {
    return exportKey === "." ? { found: true, target: exportsField } : { found: false }
  }
  if (typeof exportsField !== "object") {
    return { found: false, error: `Invalid package.json exports for "${exportKey}"` }
  }
  const record = exportsField as Record<string, unknown>
  const keys = Object.keys(record)
  if (keys.length === 0) return { found: false }
  const hasSubpath = keys.some((key) => key.startsWith("."))
  const hasCondition = keys.some((key) => !key.startsWith("."))
  if (hasSubpath && hasCondition) {
    return { found: false, error: "Invalid package.json exports: cannot mix subpath and condition keys" }
  }
  if (!hasSubpath) {
    return exportKey === "." ? { found: true, target: record } : { found: false }
  }
  if (Object.hasOwn(record, exportKey)) {
    const value = record[exportKey]
    return value === null ? { found: false } : { found: true, target: value }
  }
  const pattern = matchExportPattern(keys, exportKey)
  if (!pattern) return { found: false }
  const value = record[pattern.key]
  return value === null ? { found: false } : { found: true, target: value, star: pattern.star }
}

function matchExportPattern(keys: readonly string[], exportKey: string) {
  let best: { readonly key: string; readonly prefix: number; readonly star: string } | undefined
  for (const key of keys) {
    const index = key.indexOf("*")
    if (index < 0 || key.indexOf("*", index + 1) >= 0) continue
    const prefix = key.slice(0, index)
    const suffix = key.slice(index + 1)
    if (exportKey.length < prefix.length + suffix.length) continue
    if (!exportKey.startsWith(prefix) || !exportKey.endsWith(suffix)) continue
    if (!best || prefix.length > best.prefix || (prefix.length === best.prefix && key.length > best.key.length)) {
      best = { key, prefix: prefix.length, star: exportKey.slice(prefix.length, exportKey.length - suffix.length) }
    }
  }
  return best
}

function expandExportTarget(
  target: unknown,
  conditions: ReadonlySet<string>,
  exportKey: string,
  star?: string,
): readonly ExportTarget[] | undefined {
  if (target === null) return []
  if (typeof target === "string") {
    return [{ rel: star !== undefined ? target.replaceAll("*", star) : target }]
  }
  if (Array.isArray(target)) {
    return target.flatMap((item) => expandExportTarget(item, conditions, exportKey, star) ?? [])
  }
  if (typeof target === "object" && target !== null) {
    for (const [key, value] of Object.entries(target)) {
      if (!conditions.has(key)) continue
      const resolved = expandExportTarget(value, conditions, exportKey, star)
      if (resolved !== undefined) return resolved
    }
    return undefined
  }
  return [{ error: `Invalid package.json export target for "${exportKey}"` }]
}

function validateExportTarget(directory: string, rel: string, exportKey: string): string | undefined {
  if (!rel.startsWith("./")) return `Invalid package.json export target "${rel}" for "${exportKey}"`
  const segments = rel.slice(2).split("/")
  if (
    segments.some(
      (segment) => segment === "" || segment === "." || segment === ".." || /[\\]|%2e|%2f|%5c/i.test(segment),
    )
  ) {
    return `Invalid package.json export target "${rel}" for "${exportKey}"`
  }
  if (!containsDirectory(directory, path.resolve(directory, rel))) {
    return `Invalid package.json export target "${rel}" for "${exportKey}"`
  }
  return undefined
}

function classifyGui(file: string): GuiEntrypoint | undefined {
  let pathname: string
  try {
    pathname = fileURLToPath(file)
  } catch {
    return undefined
  }
  const info = statSync(pathname, { throwIfNoEntry: false })
  if (!info?.isFile()) return undefined
  if (path.basename(pathname) === "plugin.toml") {
    return { format: "psychoscript", manifest: file }
  }
  if (/\.c?js$/.test(pathname)) {
    return { format: "legacy-cjs", file }
  }
  return undefined
}

// Matches `opencode_plugin::source::SOURCES` in packages/cli-rs.
const MAX_NATIVE_MANIFEST_BYTES = 1024 * 1024

// Mirrors `opencode_plugin::source::carrier` in packages/cli-rs (which leaves 1.x manifests to Desktop):
// a conventional root `plugin.toml` declaring contract 2.x belongs to the native TUI script carrier, not Desktop GUI.
function isNativeTuiManifest(file: string, root: string): boolean {
  try {
    const pathname = fileURLToPath(file)
    if (path.basename(pathname) !== "plugin.toml") return false
    const realManifest = realpathSync(pathname)
    if (!containsDirectory(realpathSync(root), realManifest)) return false
    const info = statSync(realManifest, { throwIfNoEntry: false })
    if (!info?.isFile() || info.size > MAX_NATIVE_MANIFEST_BYTES) return false
    const contract = manifestValue(readFileSync(realManifest, "utf8"), "contract")
    return contract !== undefined && /^2\.\d+$/.test(contract)
  } catch {
    return false
  }
}

// Reads a top-level string key before the first `[table]` header, allowing single or double quotes and a trailing
// `#` comment. Matches `opencode_plugin::source::manifest_value`.
function manifestValue(text: string, key: string): string | undefined {
  for (const raw of text.split("\n")) {
    const line = raw.trim()
    if (line.startsWith("#")) continue
    if (line.startsWith("[")) return undefined
    const eq = line.indexOf("=")
    if (eq < 0 || line.slice(0, eq).trim() !== key) continue
    const value = line.slice(eq + 1).trimStart()
    const quote = value[0]
    if (quote !== '"' && quote !== "'") return undefined
    const end = value.indexOf(quote, 1)
    if (end < 0) return undefined
    const rest = value.slice(end + 1).trimStart()
    return rest === "" || rest.startsWith("#") ? value.slice(1, end) : undefined
  }
  return undefined
}

// A package.json that is not a JSON object counts as missing, so one broken plugin directory never stops the rest
// from resolving: it falls back to the conventional root file names.
function packageManifest(directory: string) {
  const file = path.join(directory, "package.json")
  if (!existsSync(file)) return undefined
  return Option.getOrUndefined(Schema.decodeUnknownOption(Manifest)(readFileSync(file, "utf8")))
}

function realDirectory(directory: string) {
  try {
    return realpathSync(directory)
  } catch (error) {
    if (isMissing(error)) return undefined
    throw error
  }
}

function isMissing(error: unknown) {
  return error instanceof Error && "code" in error && MISSING_CODES.has(String(error.code))
}
