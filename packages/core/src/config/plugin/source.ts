export * as ConfigPluginSource from "./source.js"

import { Directory, Document, type Entry } from "@opencode/schema/config"
import { ConfigPlugin } from "@opencode/schema/config/plugin"
import { FSUtil } from "@opencode/util/fs-util"
import { Global } from "@opencode/util/global"
import { containsDirectory, sameDirectory } from "@opencode/util/path"
import { Host } from "@opencode/plugin/host"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { Context, Effect, Layer, Option, PubSub, Scope, Stream } from "effect"
import path from "path"
import { fileURLToPath, pathToFileURL } from "url"
import { Config } from "../../config.js"
import { Watcher } from "../../filesystem/watcher.js"
import { Location } from "../../location.js"
import { PluginSourceDirectory } from "../../plugin/source-directory.js"
import { ConfigEntryObserver } from "./entry-observer.js"

export type Operation =
  | {
      readonly type: "add"
      readonly target: string
      readonly options: Record<string, unknown>
      readonly mtime?: number
    }
  | {
      readonly type: "remove"
      readonly target: string
    }

export interface Interface {
  readonly operations: () => Effect.Effect<readonly Operation[], never, Scope.Scope>
  readonly changes: () => Stream.Stream<void>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/ConfigPluginSource") {}

export const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const config = yield* Config.Service
    const watcher = yield* Watcher.Service
    const fs = yield* FSUtil.Service
    const location = yield* Location.Service
    const global = yield* Global.Service
    const configuredChanges = yield* PubSub.unbounded<void>()
    const watched = new Set<string>()

    // Configured local plugins can live outside config roots, where the
    // config change feed cannot see them; watch those targets directly.
    // Watches start on first sighting and are never torn down individually:
    // a stale watch after a config edit costs one deduped fs handle and a
    // no-op activation, and every watch dies with this layer's scope.
    const watchConfiguredSources = Effect.fn("ConfigPluginSource.watchConfiguredSources")(function* (
      entries: readonly Entry[],
      operations: readonly Operation[],
    ) {
      for (const operation of operations) {
        if (operation.type !== "add" || !path.isAbsolute(operation.target)) continue
        if (watched.has(operation.target)) continue
        // The config change feed already covers {plugin,plugins} directories.
        if (ConfigEntryObserver.isDirectorySource(entries, operation.target, PluginSourceDirectory.names)) continue
        watched.add(operation.target)
        const updates = yield* watcher.subscribe({
          path: operation.target,
          type: (yield* fs.isDir(operation.target)) ? "directory" : "file",
          ignore: FSUtil.ignoreGlobs,
        })
        yield* updates.pipe(
          Stream.runForEach(() => PubSub.publish(configuredChanges, undefined)),
          Effect.catchCause((cause) =>
            Effect.logError("configured plugin watch failed", { target: operation.target, cause }),
          ),
          Effect.forkScoped({ startImmediately: true }),
        )
      }
    })

    return Service.of({
      operations: Effect.fn("ConfigPluginSource.operations")(function* () {
        const entries = yield* config.entries()
        const operations = yield* scan(fs, location, global.home, entries)
        yield* watchConfiguredSources(entries, operations)
        return operations
      }),
      changes: () =>
        Stream.merge(
          config.changes().pipe(
            Stream.filterEffect((update) =>
              Effect.map(config.entries(), (entries) =>
                ConfigEntryObserver.isDirectorySource(entries, update.path, PluginSourceDirectory.names),
              ),
            ),
            Stream.map(() => undefined),
          ),
          Stream.fromPubSub(configuredChanges),
        ),
    })
  }),
)

export const node = makeLocationNode({
  service: Service,
  layer,
  deps: [Config.node, FSUtil.node, Global.node, Watcher.node, Location.node],
})

export const empty = makeLocationNode({
  service: Service,
  layer: Layer.succeed(
    Service,
    Service.of({
      operations: () => Effect.succeed([]),
      changes: () => Stream.never,
    }),
  ),
  deps: [],
})

function parse(input: ConfigPlugin.Plugin): Operation {
  if (typeof input !== "string") {
    return { type: "add", target: input.package, options: input.options ?? {} }
  }
  if (!input.startsWith("-")) return { type: "add", target: input, options: {} }
  if (input.length === 1) throw new Error("Plugin remove operation requires a target")
  return { type: "remove", target: input.slice(1) }
}

const scan = Effect.fn("ConfigPluginSource.scan")(function* (
  fs: FSUtil.Interface,
  location: Location.Interface,
  home: string,
  entries: readonly Entry[],
) {
  const discovered = yield* Effect.forEach(
    entries.filter((entry): entry is Directory => entry.type === "directory"),
    (entry) =>
      PluginSourceDirectory.discover(fs, entry.path).pipe(
        Effect.map((targets) =>
          targets.map((target) => ({ root: entry.path, operation: { type: "add" as const, target, options: {} } })),
        ),
      ),
  ).pipe(Effect.map((items) => items.flat()))
  const configured = entries
    .filter((entry): entry is Document => entry.type === "document")
    .flatMap((entry) =>
      (entry.info.plugins ?? []).map(parse).map((operation) => {
        if (operation.type === "remove") return operation
        const directory = entry.path ? path.dirname(entry.path) : location.directory
        const target = operation.target.startsWith("file://")
          ? fileURLToPath(operation.target)
          : operation.target.startsWith("./") || operation.target.startsWith("../")
            ? path.resolve(directory, operation.target)
            : FSUtil.expandHome(operation.target, home)
        return { ...operation, target }
      }),
    )
  const resolved = yield* Effect.forEach(configured, (operation) =>
    Effect.gen(function* () {
      if (operation.type === "remove" || !path.isAbsolute(operation.target)) return Option.some(operation)
      if (yield* fs.isFile(operation.target)) {
        yield* Effect.logWarning("configured plugin path must be a directory", { target: operation.target })
        return Option.none<Operation>()
      }
      return Option.some<Operation>(operation)
    }),
  ).pipe(Effect.map((operations) => operations.flatMap(Option.toArray)))
  // Explicit config is applied last so it can remove auto-discovered packages.
  const evaluated = yield* Effect.forEach([...discovered.map((item) => item.operation), ...resolved], (operation) =>
    Effect.gen(function* () {
      if (operation.type === "remove" || !path.isAbsolute(operation.target)) return [operation]
      if (!(yield* fs.existsSafe(operation.target))) return [operation]
      const directory = yield* fs.isDir(operation.target)
      const entrypoints: Host.Entrypoints = directory
        ? yield* Effect.sync(() => Host.resolve({ directory: operation.target }))
        : { server: pathToFileURL(operation.target).href }
      // A directory without a server part still lists for its GUI part (including legacy or invalid declarations so
      // PluginModule can emit warnings and preserve any TUI part). A TUI-only directory stays the TUI's own.
      const hasGui = entrypoints.gui !== undefined || entrypoints.guiError !== undefined
      if (!entrypoints.server && !hasGui) {
        // Discovered directories can be helper folders. A `plugin.toml` that is not a GUI part is a native TUI plugin.
        if (
          resolved.includes(operation) &&
          !entrypoints.tui &&
          !(yield* fs.existsSafe(path.join(operation.target, "plugin.toml")))
        ) {
          yield* Effect.logWarning("configured plugin directory has no server, TUI, or GUI entrypoint", {
            target: operation.target,
          })
        }
        return []
      }
      if (directory && entrypoints.server) {
        const root = yield* fs.resolve(operation.target)
        const resolved = yield* fs.resolve(fileURLToPath(entrypoints.server))
        if (!FSUtil.contains(root, resolved)) {
          yield* Effect.logWarning("ignoring plugin whose server entrypoint resolves outside its directory", {
            target: operation.target,
            root,
            entrypoint: resolved,
          })
          return []
        }
      }
      // The `./gui-experimental` manifest is left out: its content keys the GUI's own revision, so editing it reloads
      // the GUI without restarting this and every later server plugin.
      const times = yield* Effect.forEach(
        [
          ...[entrypoints.server, entrypoints.tui, entrypoints.rpc].flatMap((entry) =>
            entry === undefined ? [] : [fileURLToPath(entry)],
          ),
          path.join(directory ? operation.target : path.dirname(operation.target), "package.json"),
        ],
        (entry) =>
          fs.stat(entry).pipe(
            Effect.map((info) => Option.getOrElse(info.mtime, () => new Date(0)).getTime()),
            Effect.orElseSucceed(() => 0),
          ),
      )
      return [{ ...operation, mtime: Math.max(...times) }]
    }),
  )
  const kept = yield* shadowNestedWorktree(
    fs,
    location,
    discovered.flatMap((item, index) => (evaluated[index] ?? []).map((operation) => ({ root: item.root, operation }))),
  )
  return [...kept, ...evaluated.slice(discovered.length).flat()]
})

const shadowNestedWorktree = Effect.fnUntraced(function* (
  fs: FSUtil.Interface,
  location: Location.Interface,
  items: readonly { readonly root: string; readonly operation: Operation }[],
) {
  if (location.vcs?.type !== "git" || location.project.canonical === location.project.directory) {
    return items.map((item) => item.operation)
  }
  const canonical = yield* fs.resolve(location.project.canonical)
  const worktree = yield* fs.resolve(location.project.directory)
  if (sameDirectory(canonical, worktree) || !containsDirectory(canonical, worktree)) {
    return items.map((item) => item.operation)
  }
  const roots = new Map(
    yield* Effect.forEach(
      [...new Set(items.map((item) => item.root).filter((root) => path.basename(root) === ".opencode"))],
      (root) => fs.resolve(path.dirname(root)).pipe(Effect.map((parent) => [root, parent] as const)),
    ),
  )
  // A git worktree nested inside its canonical checkout inherits the canonical
  // `.opencode` root as an ancestor. Drop canonical copies shadowed at the same
  // relative plugin path by an eligible plugin in the active worktree.
  const shadowed = new Set(
    items
      .filter((item) => {
        const parent = roots.get(item.root)
        return parent !== undefined && sameDirectory(parent, worktree)
      })
      .map((item) => path.relative(item.root, item.operation.target)),
  )
  return items
    .filter((item) => {
      const parent = roots.get(item.root)
      return (
        parent === undefined ||
        !sameDirectory(parent, canonical) ||
        !shadowed.has(path.relative(item.root, item.operation.target))
      )
    })
    .map((item) => item.operation)
})
