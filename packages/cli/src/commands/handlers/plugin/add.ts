import { EOL } from "node:os"
import path from "node:path"
import { mkdir, readFile, readlink, realpath, rename, writeFile } from "node:fs/promises"
import { Effect } from "effect"
import { applyEdits, modify, parse, type ParseError } from "jsonc-parser"
import { Global } from "@opencode/util/global"
import { Npm } from "@opencode/util/npm"
import { Host } from "@opencode/plugin/host"
import { Commands } from "../../commands"
import { Runtime } from "../../../framework/runtime"
import { resolveConfigPath } from "../mcp/add"
import { Config } from "../../../config"

export default Runtime.handler(
  Commands.commands.plugin.commands.add,
  Effect.fn("cli.plugin.add")(function* (input) {
    if (!(yield* Effect.promise(() => Npm.isInstallablePackage(input.package))))
      return yield* Effect.fail(new Error("Plugin target must be an npm registry package or Git package specifier"))
    const npm = yield* Npm.Service
    const installed = yield* npm.add(input.package)
    const entrypoints = Host.resolve(installed)
    const target = configurationTarget(entrypoints)
    if (!target)
      return yield* Effect.fail(new Error(`Plugin package has no server, GUI, or TUI entrypoint: ${input.package}`))
    const warning = legacyGuiWarning(input.package, entrypoints)
    if (warning) process.stderr.write(warning + EOL)

    if (target === "server") {
      const global = yield* Global.Service
      const configPath = yield* Effect.promise(() => resolveConfigPath(global.config))
      const changed = yield* Effect.promise(() => writePluginConfig(configPath, input.package))
      process.stdout.write(
        changed
          ? `Plugin "${input.package}" installed and added to ${configPath}${EOL}`
          : `Plugin "${input.package}" is already configured in ${configPath}${EOL}`,
      )
      return
    }

    const config = yield* Config.Service
    const info = yield* config.get()
    const previous = yield* Effect.promise(() => configured(info.plugins, input.package))
    yield* config.update((draft) => {
      const plugins = (draft.plugins ??= [])
      if (plugins.some((entry) => targetOf(entry) === input.package)) return
      const index = plugins.findIndex((entry) => targetOf(entry) === previous)
      if (index < 0) {
        plugins.push(input.package)
        return
      }
      const entry = plugins[index]
      plugins[index] = typeof entry === "string" ? input.package : { ...entry, package: input.package }
    })
    process.stdout.write(`TUI plugin "${input.package}" installed and added to ${config.path}${EOL}`)
  }),
)

// The server lists packages with a server or GUI part, and the TUI loads their TUI parts from that list; the desktop
// app reads GUI parts only from the global opencode.json. Only a TUI-only package belongs in the TUI's own config.
export function configurationTarget(entrypoints: Host.Entrypoints) {
  if (entrypoints.server || entrypoints.gui) return "server" as const
  if (entrypoints.tui) return "tui" as const
}

export function legacyGuiWarning(spec: string, entrypoints: Host.Entrypoints) {
  if (entrypoints.gui?.format !== "legacy-cjs") return undefined
  return `Warning: plugin "${spec}" exports a legacy CommonJS ./gui-experimental bundle that is no longer supported by OpenCode Desktop; export a Psychoscript plugin.toml manifest from ./gui-experimental instead.`
}

export async function writePluginConfig(configPath: string, spec: string) {
  const text = await readFile(configPath, "utf8").catch((error) => {
    if (typeof error === "object" && error !== null && "code" in error && error.code === "ENOENT") return "{}"
    throw error
  })
  const errors: ParseError[] = []
  const config: unknown = parse(text, errors, { allowTrailingComma: true })
  if (errors.length || typeof config !== "object" || config === null || Array.isArray(config))
    throw new Error(`Invalid global configuration: ${configPath}`)
  const plugins = "plugins" in config ? config.plugins : []
  if (!Array.isArray(plugins)) throw new Error(`Invalid plugins configuration: ${configPath}`)
  const previous = await configured(plugins, spec)
  if (previous === spec) return false

  const index = previous === undefined ? -1 : plugins.findIndex((entry) => targetOf(entry) === previous)
  const updated = applyEdits(
    text,
    index < 0
      ? modify(text, ["plugins"], [...plugins, spec], { formattingOptions: { tabSize: 2, insertSpaces: true } })
      : modify(text, typeof plugins[index] === "string" ? ["plugins", index] : ["plugins", index, "package"], spec, {}),
  )
  // Rename onto the file a symlinked config points to, so the link (e.g. into a dotfiles repo) is kept.
  const target = await resolveConfigTarget(configPath)
  await mkdir(path.dirname(target), { recursive: true })
  const temporary = target + ".tmp"
  await writeFile(temporary, updated.endsWith("\n") ? updated : updated + "\n", { mode: 0o600 })
  await rename(temporary, target)
  return true
}

// Follow a chain of symlinks to the file to write, stopping at a dangling link's target or a missing config path.
async function resolveConfigTarget(configPath: string) {
  let current = configPath
  for (let hops = 0; hops < 40; hops++) {
    const resolved = await realpath(current).catch((error) => {
      if (hasErrorCode(error, "ENOENT")) return undefined
      throw error
    })
    if (resolved !== undefined) return resolved
    const link = await readlink(current).catch((error) => {
      if (hasErrorCode(error, "ENOENT") || hasErrorCode(error, "EINVAL")) return undefined
      throw error
    })
    if (link === undefined) return current
    current = path.resolve(await realpath(path.dirname(current)), link)
  }
  throw new Error(`Could not resolve symlinked configuration: ${configPath}`)
}

function hasErrorCode(error: unknown, code: string) {
  return typeof error === "object" && error !== null && "code" in error && error.code === code
}

function targetOf(entry: unknown) {
  if (typeof entry === "string") return entry
  if (typeof entry === "object" && entry !== null && "package" in entry && typeof entry.package === "string")
    return entry.package
}

async function configured(plugins: readonly unknown[] | undefined, spec: string) {
  if (!plugins?.length) return
  const targets = plugins.map(targetOf)
  if (targets.includes(spec)) return spec
  if (!(await Npm.isRegistryPackage(spec))) return
  const name = await Npm.installs(spec)
  if (!name) return
  // A named Git spec can also start with "name@". Never replace it with a registry package.
  for (const target of targets) {
    if (target === name || (target?.startsWith(name + "@") && (await Npm.isRegistryPackage(target)))) return target
  }
}
