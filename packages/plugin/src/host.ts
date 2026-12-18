export * as Host from "./host.js"

import { existsSync, readFileSync, statSync } from "node:fs"
import path from "node:path"
import { fileURLToPath } from "node:url"
import { Option, Schema } from "effect"
import { type PathConditions, resolveExports } from "resolve-pkg-maps"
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
   * local directory without `exports`) or a legacy prebuilt CommonJS bundle (`gui-experimental.cjs` / `.js`).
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
  // A local directory whose package.json names the package and maps `exports` resolves through them, like the
  // published package; without them it uses the conventional file names at its root.
  const manifest = packageManifest(input.directory)
  const target =
    !input.name && typeof manifest?.name === "string" && manifest.exports !== undefined
      ? { ...input, name: manifest.name }
      : input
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
        if (required || !(error instanceof Error) || !("code" in error) || !MISSING_CODES.has(String(error.code)))
          throw error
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
    const file = entry(["plugin.toml", "gui-experimental.cjs", "gui-experimental.js"])
    if (file) {
      const gui = classifyGui(file)
      return gui ? { gui } : { guiError: `Invalid GUI entrypoint: ${file}` }
    }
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

// A package.json that is not a JSON object counts as missing, so one broken plugin directory never stops the rest
// from resolving: it falls back to the conventional root file names.
function packageManifest(directory: string) {
  const file = path.join(directory, "package.json")
  if (!existsSync(file)) return undefined
  return Option.getOrUndefined(Schema.decodeUnknownOption(Manifest)(readFileSync(file, "utf8")))
}
