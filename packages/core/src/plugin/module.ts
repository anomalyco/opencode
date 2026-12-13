export * as PluginModule from "./module.js"

import type { Plugin } from "@opencode/plugin/effect/plugin"
import { Host } from "@opencode/plugin/host"
import type { Source } from "@opencode/schema/plugin"
import type { ConfigPolicy } from "@opencode/schema/config/policy"
import { createPluginSources } from "@opencode/plugin/source"
import { FSUtil } from "@opencode/util/fs-util"
import { Hash } from "@opencode/util/hash"
import { Npm } from "@opencode/util/npm"
import { Deferred, Effect, FiberSet, PubSub, Schema, Stream } from "effect"
import { createHash } from "node:crypto"
import path from "path"
import { readdir, readFile, realpath, stat } from "node:fs/promises"
import { fileURLToPath, pathToFileURL } from "url"
import type { ConfigPluginSource } from "../config/plugin/source.js"
import type { Generation, GuiDescriptor } from "../plugin/service.js"
import { PluginPromise } from "./promise.js"
import { Config } from "../config.js"
import { ManagedPolicy } from "../managed-policy.js"
import { Wildcard } from "../util/wildcard.js"
import { Watcher } from "../filesystem/watcher.js"

export const make = Effect.fn("PluginModule.make")(function* () {
  const config = yield* Config.Service
  const watcher = yield* Watcher.Service
  const scope = yield* Effect.scope
  const runPromise = yield* FiberSet.makeRuntimePromise()
  const changes = yield* PubSub.unbounded<void>()
  const watched = new Set<string>()
  const watch = Effect.fn("PluginModule.watch")(function* (file: string, policy: WatchPolicy = "default") {
    const key = `${policy}:${file}`
    if (watched.has(key)) return
    watched.add(key)
    const ready = yield* Deferred.make<void>()
    const target = yield* Effect.promise(() => watchTarget(file, policy))
    const updates = yield* watcher.subscribe(target, Deferred.succeed(ready, undefined))
    yield* updates.pipe(
      Stream.runForEach(() => PubSub.publish(changes, undefined)),
      Effect.ensuring(Deferred.succeed(ready, undefined)),
      Effect.forkIn(scope, { startImmediately: true }),
    )
    yield* Deferred.await(ready)
  })
  const sources = yield* Effect.acquireRelease(
    Effect.sync(() => createPluginSources((file) => runPromise(watch(file)))),
    (sources) => Effect.sync(() => sources.dispose()),
  )
  return {
    load: (input: Extract<ConfigPluginSource.Operation, { type: "add" }>, options?: { readonly install?: boolean }) =>
      Effect.gen(function* () {
        // Resolve `..` in a local path so the policy check and the load see the same directory.
        const operation = path.isAbsolute(input.target) ? { ...input, target: path.resolve(input.target) } : input
        const policies = ManagedPolicy.statements(yield* config.entries())
        const target = path.isAbsolute(operation.target)
          ? operation.target
          : yield* Effect.promise(() => Npm.installs(operation.target))
        // A spec npm can't parse names nothing a rule could match, so any plugin.use deny blocks it.
        const denied =
          target === undefined
            ? policies.some((policy) => policy.action === "plugin.use" && policy.effect === "deny")
            : policies.findLast((policy) => policy.action === "plugin.use" && matches(policy, target, operation.target))
                ?.effect === "deny"
        if (denied) return { blocked: true as const }
        return yield* load(operation, sources, watch, options)
      }),
    changes: () => Stream.fromPubSub(changes),
  }
})

// A deny also matches the spec as written. A Git or URL source, which npm records with a scheme unlike a package name
// or path, is only allowed by its exact source or a bare `*`, since a wildcard over a URL is not a safe boundary.
function matches(policy: ConfigPolicy.Info, target: string, spec: string) {
  if (policy.effect === "deny") return Wildcard.match(target, policy.resource) || Wildcard.match(spec, policy.resource)
  if (policy.resource !== "*" && /[*?]/.test(policy.resource) && !path.isAbsolute(target) && target.includes(":"))
    return false
  return Wildcard.match(target, policy.resource)
}

// A local plugin's directory (or legacy standalone file), where clients resolve its other parts.
export function source(target: string, version?: string): Source {
  if (path.isAbsolute(target)) return { type: "local", path: target }
  return { type: "package", target, ...(version ? { version } : {}) }
}

// A missing dependency may have missing parents too. Watch the nearest existing
// ancestor recursively so creating the rest of the path can trigger recovery.
type WatchPolicy = "default" | "gui"

const IGNORED_GUI_DIRS = new Set([...FSUtil.ignoredDirectories, "target"])
const WATCH_IGNORE_GLOBS = [...FSUtil.ignoreGlobs, "target", "**/target/**"]

function watchTarget(file: string, policy: WatchPolicy): Promise<Watcher.WatchInput> {
  return stat(file).then(
    (info) =>
      info.isDirectory()
        ? policy === "gui"
          ? { path: file, type: "directory", ignore: WATCH_IGNORE_GLOBS }
          : { path: file, type: "directory" }
        : { path: file, type: "file" },
    (cause) => {
      if (path.dirname(file) === file) throw cause
      return watchTarget(path.dirname(file), policy)
    },
  )
}

const GuiOptions = Schema.Record(Schema.String, Schema.Json)

function isPsychoscriptScript(name: string) {
  return (
    name.endsWith(".js") ||
    name.endsWith(".jsx") ||
    name.endsWith(".tsx") ||
    (name.endsWith(".ts") && !name.endsWith(".d.ts"))
  )
}

function hasIgnoredDirSegment(segments: readonly string[]) {
  return segments.some((segment) => segment.startsWith(".") || IGNORED_GUI_DIRS.has(segment))
}

function canonicalRelative(root: string, target: string) {
  if (!FSUtil.contains(root, target)) return undefined
  const rel = path.relative(root, target)
  return rel ? rel.split(path.sep).join("/") : ""
}

function isKeptGuiFile(rel: string) {
  const parts = rel.split("/")
  const name = parts.pop()
  if (!name || name.startsWith(".")) return false
  if (hasIgnoredDirSegment(parts)) return false
  return (
    isPsychoscriptScript(name) ||
    name === "plugin.toml" ||
    name.endsWith(".json") ||
    (parts.at(-1) === "icons" && name.endsWith(".svg"))
  )
}

async function hashGuiDirectory(root: string): Promise<string> {
  const entries: Array<[string, Uint8Array]> = []
  const visited = new Set<string>([root])

  async function walk(dir: string, prefix: string) {
    const dirents = await readdir(dir, { withFileTypes: true })
    for (const dirent of dirents) {
      const name = dirent.name
      const fullPath = path.join(dir, name)
      const rel = prefix ? `${prefix}/${name}` : name

      if (dirent.isDirectory()) {
        if (name.startsWith(".") || IGNORED_GUI_DIRS.has(name)) continue
        const real = await realpath(fullPath).catch(() => undefined)
        const canonRel = real ? canonicalRelative(root, real) : undefined
        if (!real || canonRel === undefined || visited.has(real)) continue
        if (canonRel && hasIgnoredDirSegment(canonRel.split("/"))) continue
        visited.add(real)
        await walk(fullPath, rel)
        continue
      }

      if (dirent.isSymbolicLink()) {
        const real = await realpath(fullPath).catch(() => undefined)
        const canonRel = real ? canonicalRelative(root, real) : undefined
        if (!real || canonRel === undefined) continue
        const info = await stat(real).catch(() => undefined)
        if (!info) continue
        if (info.isDirectory()) {
          if (name.startsWith(".") || IGNORED_GUI_DIRS.has(name) || visited.has(real)) continue
          // Apply the ignored-directory policy to the resolved canonical path so an alias into node_modules/ or .git/
          // cannot pull ignored trees into gui.revision.
          if (canonRel && hasIgnoredDirSegment(canonRel.split("/"))) continue
          visited.add(real)
          await walk(real, rel)
          continue
        }
        if (info.isFile() && canonRel && isKeptGuiFile(rel) && isKeptGuiFile(canonRel)) {
          entries.push([rel, await readFile(real)])
        }
        continue
      }

      if (dirent.isFile() && isKeptGuiFile(rel)) {
        entries.push([rel, await readFile(fullPath)])
      }
    }
  }

  await walk(root, "")
  entries.sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0))
  const hash = createHash("sha256")
  for (const [rel, bytes] of entries) {
    hash.update(rel)
    hash.update("\0")
    hash.update(bytes)
    hash.update("\0")
  }
  return hash.digest("hex")
}

const Module = Schema.Struct({
  default: Schema.Union([
    Schema.Struct({
      id: Schema.String,
      effect: Schema.declare<Plugin["effect"]>((input): input is Plugin["effect"] => typeof input === "function"),
    }),
    Schema.Struct({
      id: Schema.String,
      setup: Schema.declare<Parameters<typeof PluginPromise.fromPromise>[0]["setup"]>(
        (input): input is Parameters<typeof PluginPromise.fromPromise>[0]["setup"] => typeof input === "function",
      ),
    }),
  ]),
})

export class LoadError extends Schema.TaggedError<LoadError>()("PluginModule.LoadError", {
  message: Schema.String,
  cause: Schema.optional(Schema.Defect()),
}) {}

const load = Effect.fn("PluginModule.load")(function* (
  operation: Extract<ConfigPluginSource.Operation, { type: "add" }>,
  sources: ReturnType<typeof createPluginSources>,
  watch: (file: string, policy?: WatchPolicy) => Effect.Effect<void>,
  options?: { readonly install?: boolean },
) {
  const local = path.isAbsolute(operation.target)
  const npm = yield* Npm.Service
  const installed = local
    ? undefined
    : options?.install === false
      ? yield* npm.resolve(operation.target)
      : yield* npm.add(operation.target)
  // Legacy auto-discovery still admits standalone server sources. Configured
  // local plugins always arrive here as directories.
  const entrypoints: Host.Entrypoints =
    local && (yield* Effect.promise(() => stat(operation.target))).isFile()
      ? { server: pathToFileURL(operation.target).href }
      : yield* Effect.sync(() => Host.resolve(installed ?? { directory: operation.target }))
  const entrypoint = entrypoints.server
  // A TUI-only package is not the server's to list; the TUI loads it from its own config.
  const guiUrl = entrypoints.gui
    ? entrypoints.gui.format === "psychoscript"
      ? entrypoints.gui.manifest
      : entrypoints.gui.file
    : undefined
  const found = entrypoint || guiUrl
  if (!local && options?.install === false && !found) return { pending: true as const }
  if (!found) return yield* new LoadError({ message: `Plugin entrypoint not found: ${operation.target}` })
  yield* Effect.log({ msg: "loading plugin", id: operation.target, entrypoint: found })
  // A package with only a GUI part (and maybe a TUI part) has nothing to run here: its id is its package name, and its
  // other parts load from this listing.
  const server = entrypoint
    ? yield* loadServer(entrypoint, local ? sources : undefined, installed?.revision)
    : undefined
  const plugin = server?.plugin ?? {
    id: Host.packageID(installed ?? { directory: operation.target }),
    effect: () => Effect.void,
  }
  const revision = JSON.stringify([operation, server ? server.version : installed?.revision])
  const gui = entrypoints.gui
    ? yield* resolveGuiDescriptor({
        gui: entrypoints.gui,
        packageRoot: installed?.directory ?? operation.target,
        pluginID: plugin.id,
        target: operation.target,
        options: operation.options,
        revision,
        local,
        watch,
      })
    : undefined
  return {
    id: plugin.id,
    features: {
      ...(entrypoint ? { server: true as const } : {}),
      ...(entrypoints.tui ? { tui: true as const } : {}),
      ...(entrypoint && entrypoints.rpc ? { rpc: true as const } : {}),
      ...(gui ? { gui: true as const } : {}),
    },
    gui,
    revision,
    source: source(operation.target, installed?.version),
    effect: (host) => plugin.effect({ ...host, options: operation.options }),
  } satisfies Generation
})

const resolveGuiDescriptor = Effect.fn("PluginModule.resolveGuiDescriptor")(function* (input: {
  readonly gui: Host.GuiEntrypoint
  readonly packageRoot: string
  readonly pluginID: string
  readonly target: string
  readonly options: Record<string, unknown>
  readonly revision: string
  readonly local: boolean
  readonly watch: (file: string, policy?: WatchPolicy) => Effect.Effect<void>
}) {
  const realPackageRoot = yield* Effect.tryPromise({
    try: () => realpath(input.packageRoot),
    catch: (cause) => new LoadError({ message: `Failed to resolve plugin package root: ${input.target}`, cause }),
  })

  if (input.gui.format === "psychoscript") {
    const rawManifest = fileURLToPath(input.gui.manifest)
    const rawGuiDir = path.dirname(rawManifest)
    const [realManifest, realGuiDir] = yield* Effect.tryPromise({
      try: () => Promise.all([realpath(rawManifest), realpath(rawGuiDir)]),
      catch: (cause) =>
        new LoadError({ message: `Failed to resolve ./gui-experimental manifest: ${input.target}`, cause }),
    })
    if (
      !FSUtil.contains(realPackageRoot, realGuiDir) ||
      !FSUtil.contains(realPackageRoot, realManifest) ||
      !FSUtil.contains(realGuiDir, realManifest)
    ) {
      return yield* new LoadError({
        message: `Plugin ./gui-experimental directory escapes package root: ${input.target}`,
      })
    }
    // A local plugin's Psychoscript GUI folder is outside the server entry's import graph: watch it and hash its kept
    // files so edits bump gui.revision without restarting the server plugin.
    if (input.local) yield* input.watch(realGuiDir, "gui")
    const contentHash = input.local
      ? yield* Effect.tryPromise({
          try: () => hashGuiDirectory(realGuiDir),
          catch: (cause) =>
            new LoadError({ message: `Failed to hash ./gui-experimental directory: ${input.target}`, cause }),
        })
      : undefined
    // The GUI receives the same options as the server entry; they cross to the app, so they must be JSON.
    const guiOptions = yield* Schema.decodeUnknownEffect(GuiOptions)(input.options).pipe(
      Effect.mapError(
        (cause) => new LoadError({ message: "Plugin options must be JSON to reach its ./gui-experimental", cause }),
      ),
    )
    return {
      format: "psychoscript",
      directory: realGuiDir,
      manifest: realManifest,
      revision: Hash.sha256(JSON.stringify([input.revision, "psychoscript", realManifest, contentHash])),
      options: guiOptions,
      packageRoot: realPackageRoot,
      rawPackageRoot: input.packageRoot,
      rawDirectory: rawGuiDir,
      rawManifest,
    } satisfies GuiDescriptor
  }

  const rawFile = fileURLToPath(input.gui.file)
  const realFile = yield* Effect.tryPromise({
    try: () => realpath(rawFile),
    catch: (cause) => new LoadError({ message: `Failed to resolve ./gui-experimental file: ${input.target}`, cause }),
  })
  if (!FSUtil.contains(realPackageRoot, realFile)) {
    return yield* new LoadError({
      message: `Plugin ./gui-experimental file escapes package root: ${input.target}`,
    })
  }
  yield* Effect.logWarning(
    "plugin exports a legacy CommonJS ./gui-experimental bundle; migrate to a Psychoscript plugin.toml manifest",
    {
      pluginID: input.pluginID,
      target: input.target,
      file: realFile,
    },
  )
  if (input.local) yield* input.watch(realFile, "gui")
  const bundleHash = input.local
    ? Hash.sha256(
        yield* Effect.tryPromise({
          try: () => readFile(realFile),
          catch: (cause) =>
            new LoadError({ message: `Failed to read ./gui-experimental file: ${input.target}`, cause }),
        }),
      )
    : undefined
  return {
    format: "legacy-cjs",
    file: realFile,
    revision: Hash.sha256(JSON.stringify([input.revision, "legacy-cjs", realFile, bundleHash])),
    packageRoot: realPackageRoot,
    rawPackageRoot: input.packageRoot,
    rawFile,
  } satisfies GuiDescriptor
})

const loadServer = Effect.fn("PluginModule.loadServer")(function* (
  entrypoint: string,
  sources: ReturnType<typeof createPluginSources> | undefined,
  revision: string | undefined,
) {
  const loaded = yield* Effect.promise(() =>
    sources ? sources.read(entrypoint) : Host.load(entrypoint).then((module) => ({ module, version: revision })),
  )
  const value = (yield* Schema.decodeUnknownEffect(Module)(loaded.module).pipe(
    Effect.mapError(
      (cause) =>
        new LoadError({
          message: "Plugin must export a default definition with an id and an effect or setup function.",
          cause,
        }),
    ),
  )).default
  return { plugin: "effect" in value ? value : PluginPromise.fromPromise(value), version: loaded.version }
})
