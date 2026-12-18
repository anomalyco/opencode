export * as Host from "./host.js"

import { existsSync, readFileSync, statSync } from "node:fs"
import path from "node:path"
import { fileURLToPath } from "node:url"
import { Option, Schema } from "effect"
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
   * The `./gui-experimental` or `./gui-rune` GUI entrypoint: either a Psychoscript `plugin.toml` manifest (or
   * `plugin.toml` / `gui/plugin.toml` in a local directory without `exports`) or a legacy prebuilt CommonJS bundle
   * (`gui-experimental.cjs` / `.js`).
   */
  readonly gui?: GuiEntrypoint
  /** Diagnostic message when a declared `./gui-experimental`, `./gui-rune`, or local GUI entry is invalid. */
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
  const entry = (subpaths: readonly string[]) => {
    for (const subpath of subpaths) {
      const specifier = target.name
        ? [target.name, subpath].filter(Boolean).join("/")
        : path.resolve(target.directory, subpath || "index")
      try {
        return resolveModule(specifier, target.directory)
      } catch (error) {
        if (!isMissingError(error)) throw error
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

type GuiResolution = { readonly gui?: GuiEntrypoint; readonly guiError?: string }

function isMissingError(error: unknown): boolean {
  return error instanceof Error && "code" in error && MISSING_CODES.has(String(error.code))
}

function hasDeclaredExport(exports: unknown, key: string): boolean {
  if (typeof exports !== "object" || exports === null) return false
  if (!(key in exports)) return false
  return Object.getOwnPropertyDescriptor(exports, key)?.value != null
}

function resolvePackageGuiSubpath(
  targetName: string,
  directory: string,
  exports: unknown,
  subpath: "gui-experimental" | "gui-rune",
): GuiResolution {
  const key = `./${subpath}`
  try {
    const file = resolveModule(`${targetName}/${subpath}`, directory)
    const gui = classifyGui(file)
    if (!gui) return { guiError: `Unsupported ${key} target: ${file}` }
    if (subpath === "gui-rune" && gui.format !== "psychoscript") {
      return { guiError: `Unsupported ./gui-rune target: ${file}` }
    }
    return { gui }
  } catch (error) {
    if (hasDeclaredExport(exports, key) || !isMissingError(error)) {
      return { guiError: error instanceof Error ? error.message : String(error) }
    }
    return {}
  }
}

function resolveGui(
  target: Target,
  exports: unknown,
  entry: (subpaths: readonly string[]) => string | undefined,
): GuiResolution {
  try {
    if (target.name) {
      const experimental = resolvePackageGuiSubpath(target.name, target.directory, exports, "gui-experimental")
      if (experimental.gui?.format === "psychoscript") return experimental
      const rune = resolvePackageGuiSubpath(target.name, target.directory, exports, "gui-rune")
      if (rune.gui || rune.guiError) return rune
      return experimental
    }
    const file = entry(["plugin.toml", "gui/plugin.toml", "gui-experimental.cjs", "gui-experimental.js"])
    if (file) {
      const gui = classifyGui(file)
      return gui ? { gui } : { guiError: `Invalid GUI entrypoint: ${file}` }
    }
    for (const rel of ["plugin.toml", path.join("gui", "plugin.toml")]) {
      const candidate = path.join(target.directory, rel)
      const info = statSync(candidate, { throwIfNoEntry: false })
      if (info && !info.isFile()) return { guiError: `plugin.toml is not a file: ${candidate}` }
    }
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