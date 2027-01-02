export * as Host from "./host.js"

import { existsSync, readFileSync, realpathSync, statSync } from "node:fs"
import path from "node:path"
import { fileURLToPath } from "node:url"
import { Option, Schema } from "effect"
import { type PathConditions, resolveExports } from "resolve-pkg-maps"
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

export function resolve(input: Target): Entrypoints {
  // Canonicalize before calling the runtime resolver so Bun.resolveSync does not cache a symlinked directory's
  // target for the life of the process and return stale entrypoints after a retarget.
  const directory = realDirectory(input.directory)
  if (directory === undefined) return { server: undefined, tui: undefined, rpc: undefined, gui: undefined }
  // A local directory whose package.json names the package and maps `exports` resolves through them, like the
  // published package; without them it uses the conventional file names at its root. A named package without
  // matching self-referencing `exports` keeps its input path so a symlinked `node_modules/<name>` still resolves.
  const manifest = packageManifest(directory)
  const selfName = typeof manifest?.name === "string" && manifest.exports != null ? manifest.name : undefined
  const name = input.name || selfName
  const target: Target =
    input.name && selfName !== input.name ? input : { directory, ...(name !== undefined ? { name } : {}) }
  const locate = (subpath: string) => {
    if (!target.name) return resolveModule(path.resolve(target.directory, subpath || "index"), target.directory)
    if (input.name || !manifest?.exports) {
      return resolveModule(subpath ? target.name + "/" + subpath : target.name, target.directory)
    }
    // The runtime caches package self-references across reloads. Resolve the freshly read local map first.
    const conditions = process.versions.bun ? ["bun", "node", "import"] : ["node", "import"]
    const [file] = resolveExports(manifest.exports as PathConditions, subpath, conditions)
    if (!file.startsWith("./")) throw new Error(`Invalid local plugin export: ${file}`)
    return resolveModule(path.resolve(target.directory, file), target.directory)
  }
  const entry = (subpaths: readonly string[], required = false) => {
    for (const subpath of subpaths) {
      try {
        return locate(subpath)
      } catch (error) {
        if (required || !isMissing(error)) throw error
      }
    }
    return undefined
  }
  const server = entry(["server", ""])
  const tui = entry(["tui"])
  const rpc = entry(["rpc"])
  const { gui, guiError } = resolveGui(target, manifest?.exports, entry)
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
  entry: (subpaths: readonly string[], required?: boolean) => string | undefined,
): { readonly gui?: GuiEntrypoint; readonly guiError?: string } {
  try {
    if (target.name) {
      const declared =
        typeof exports === "object" &&
        exports !== null &&
        "./gui-experimental" in exports &&
        (exports as Record<string, unknown>)["./gui-experimental"] != null
      const file = entry(["gui-experimental"], declared)
      if (!file) return {}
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
