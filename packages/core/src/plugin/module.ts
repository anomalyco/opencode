export * as PluginModule from "./module.js"

import type { Plugin } from "@opencode/plugin/effect/plugin"
import { Host } from "@opencode/plugin/host"
import { GuiBundle, type Source } from "@opencode/schema/plugin"
import type { ConfigPolicy } from "@opencode/schema/config/policy"
import { createPluginSources } from "@opencode/plugin/source"
import { FSUtil } from "@opencode/util/fs-util"
import { Hash } from "@opencode/util/hash"
import { Npm } from "@opencode/util/npm"
import { Deferred, Effect, FiberSet, PubSub, Schema, Stream } from "effect"
import path from "path"
import { readFile, realpath, stat } from "node:fs/promises"
import { fileURLToPath, pathToFileURL } from "url"
import type { ConfigPluginSource } from "../config/plugin/source.js"
import type { Generation } from "../plugin.js"
import { readGuiFiles } from "./gui.js"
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
  const watch = Effect.fn("PluginModule.watch")(function* (file: string, ignore?: readonly string[]) {
    const key = ignore?.length ? `${file}\0${ignore.join(",")}` : file
    if (watched.has(key)) return
    watched.add(key)
    const ready = yield* Deferred.make<void>()
    const target = yield* Effect.promise(() => watchTarget(file, ignore))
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
const IGNORED_GUI_DIRS = [".git", "node_modules", "target"]

function watchTarget(file: string, ignore?: readonly string[]): Promise<Watcher.WatchInput> {
  return stat(file).then(
    (info) => (info.isDirectory() ? { path: file, type: "directory", ...(ignore?.length ? { ignore } : {}) } : { path: file, type: "file" }),
    (cause) => {
      if (path.dirname(file) === file) throw cause
      return watchTarget(path.dirname(file))
    },
  )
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
  watch: (file: string, ignore?: readonly string[]) => Effect.Effect<void>,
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
  const found = entrypoint || guiUrl || entrypoints.guiError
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
  if (entrypoints.guiError) {
    yield* Effect.logWarning("ignoring invalid ./gui-experimental export", {
      pluginID: plugin.id,
      reason: entrypoints.guiError,
    })
  }
  const gui = entrypoints.gui
    ? yield* loadGui(
        entrypoints.gui,
        installed?.directory ?? operation.target,
        plugin.id,
        operation.options,
        revision,
        local,
        watch,
      )
    : undefined
  // The TUI receives the same options as the server entry; they cross to a client, so they must be JSON.
  const tuiOptions = entrypoints.tui
    ? (gui?.options ??
      (yield* Schema.decodeUnknownEffect(GuiBundle.fields.options)(operation.options).pipe(
        Effect.mapError(
          (cause) => new LoadError({ message: "Plugin options must be JSON to reach its TUI entry", cause }),
        ),
      )))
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
    options: tuiOptions,
    revision,
    source: source(operation.target, installed?.version),
    effect: (host) => plugin.effect({ ...host, options: operation.options }),
  } satisfies Generation
})

const loadGui = Effect.fn("PluginModule.loadGui")(function* (
  entry: Host.GuiEntrypoint,
  packageRoot: string,
  pluginID: string,
  options: Record<string, unknown>,
  revision: string,
  local: boolean,
  watch: (file: string, ignore?: readonly string[]) => Effect.Effect<void>,
) {
  if (entry.format === "legacy-cjs") {
    yield* Effect.logWarning(
      "legacy Electron .cjs GUI bundle is no longer supported; migrate to Psychoscript plugin.toml",
      { pluginID, file: entry.file },
    )
    return undefined
  }
  const resolved = yield* Effect.promise(async () => {
    try {
      const [realRoot, realManifest] = await Promise.all([
        realpath(packageRoot),
        realpath(fileURLToPath(entry.manifest)),
      ])
      const info = await stat(realManifest)
      if (!info.isFile() || !FSUtil.contains(realRoot, realManifest)) return undefined
      return { directory: path.dirname(realManifest), manifest: realManifest }
    } catch {
      return undefined
    }
  })
  if (!resolved) {
    yield* Effect.logWarning("ignoring invalid or escaped ./gui-experimental plugin.toml manifest", {
      pluginID,
      manifest: entry.manifest,
    })
    return undefined
  }
  // A local plugin's `./gui-experimental` folder is outside the server entry's import graph: watch its directory and
  // hash kept files so web and remote clients receive `plugin.updated` on any GUI file edit without restarting the
  // server entry.
  if (local) yield* watch(resolved.directory, IGNORED_GUI_DIRS)
  const manifestHash = local
    ? yield* Effect.promise(() => readFile(resolved.manifest).then(Hash.sha256, () => undefined))
    : undefined
  if (local && !manifestHash) {
    yield* Effect.logWarning("ignoring unreadable ./gui-experimental plugin.toml manifest", {
      pluginID,
      manifest: resolved.manifest,
    })
    return undefined
  }
  const guiFiles = local ? yield* Effect.promise(() => readGuiFiles(resolved.directory)) : undefined
  // The GUI receives the same options as the server entry; they cross to the app, so they must be JSON.
  const guiOptions = yield* Schema.decodeUnknownEffect(GuiBundle.fields.options)(options).pipe(
    Effect.mapError(
      (cause) => new LoadError({ message: "Plugin options must be JSON to reach its ./gui-experimental", cause }),
    ),
  )
  return {
    directory: resolved.directory,
    manifest: resolved.manifest,
    revision: Hash.sha256(JSON.stringify([revision, manifestHash, guiFiles])),
    options: guiOptions,
  } satisfies GuiBundle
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
