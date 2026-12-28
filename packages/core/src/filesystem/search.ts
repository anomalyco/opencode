export * as FileSystemSearch from "./search.js"

import { makeLocationNode } from "@opencode/util/effect/app-node"
import path from "path"
import { Clock, Context, Deferred, Duration, Effect, Layer, Option, Scope } from "effect"
import { Fff } from "#fff"
import fuzzysort from "fuzzysort"
import { FileSystem } from "@opencode/schema/filesystem"
import { Environment } from "../environment/index.js"
import { Location } from "../location.js"
import { Ripgrep } from "../ripgrep.js"
import { RelativePath } from "../schema.js"
import { UnavailableError } from "./error.js"
import { Protected } from "./protected.js"

export interface Interface {
  readonly find: (input: FileSystem.FindInput) => Effect.Effect<FileSystem.Entry[], UnavailableError>
}

export interface Options {
  readonly fff?: boolean
}

export class Service extends Context.Service<Service, Interface>()("@opencode/FileSystem/Search") {}

const REFRESH_INTERVAL = Duration.toMillis("10 seconds")
// A home scan that just timed out is unlikely to finish on the retry. Wait
// longer before trying again so an open home folder is not rescanned forever.
const HOME_RETRY_INTERVAL = Duration.toMillis("5 minutes")
// A home folder holds far more files than a project. Bound both the work and
// the index it produces so opening one cannot walk the whole disk at full size.
const HOME_SCAN_LIMIT = 20_000
const HOME_SCAN_TIMEOUT = Duration.seconds(20)
type Prepared = ReturnType<typeof fuzzysort.prepare>

function emptyIndex() {
  return { files: new Map<string, Prepared>(), directories: new Map<string, Prepared>() }
}

function search(index: ReturnType<typeof emptyIndex>, input: FileSystem.FindInput, sep: string) {
  const items =
    input.type === "file"
      ? Array.from(index.files.values())
      : input.type === "directory"
        ? Array.from(index.directories.values())
        : [...index.files.values(), ...index.directories.values()]
  // `all` lists entries for an empty query (e.g. a bare `@`), as the fff backend does.
  const result = fuzzysort.go(input.query, items, { limit: input.limit ?? 50, all: true })
  // Targets are owned by the current location index. The only global fuzzysort
  // state left is its query cache, which must not retain every query forever.
  fuzzysort.cleanup()
  return result.map((item) => {
    const relative = item.target
    const type = relative.endsWith(sep) ? ("directory" as const) : ("file" as const)
    return FileSystem.Entry.make({
      path: RelativePath.make(relative),
      type,
    })
  })
}

const ripgrepLayer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const location = yield* Location.Service
    const environment = yield* Environment.Service
    const ripgrep = yield* Ripgrep.Service
    const scope = yield* Scope.Scope
    const clock = yield* Clock.Clock
    const sep = environment.path.sep
    const broad = environment.local && Protected.containsHome(location.directory)
    let index = emptyIndex()
    let initialized = false
    let settledAt = Number.NEGATIVE_INFINITY
    let refreshInterval = REFRESH_INTERVAL
    let refreshing: Deferred.Deferred<void> | undefined
    const scan = Effect.gen(function* () {
      const next = emptyIndex()
      const previous = index
      if (!initialized) index = next
      const controller = new AbortController()
      const found = ripgrep.find({
        environment,
        cwd: location.directory,
        pattern: "*",
        // Hidden home entries are caches and tool state far more often than
        // files worth picking. Keep them for real projects.
        hidden: !broad,
        limit: broad ? HOME_SCAN_LIMIT : location.vcs ? Number.MAX_SAFE_INTEGER : 100_000,
        exclude: broad
          ? [...Protected.names()].map((name) => `${name}/**`).concat("**/node_modules/**")
          : undefined,
        signal: controller.signal,
        onEntry: (entry) =>
          Effect.sync(() => {
            next.files.set(entry.path, previous.files.get(entry.path) ?? fuzzysort.prepare(entry.path))
            const parts = entry.path.split("/")
            parts.slice(0, -1).forEach((_, offset) => {
              const directory = parts.slice(0, offset + 1).join("/") + sep
              if (!next.directories.has(directory))
                next.directories.set(directory, previous.directories.get(directory) ?? fuzzysort.prepare(directory))
            })
          }),
      })
      const scanned = found.pipe(Effect.map(Option.some))
      // Only a home-sized scan is bounded. A large project must keep the time it
      // needs, or it would stay on its first partial index forever.
      const bounded = broad
        ? Effect.raceFirst(
            scanned,
            Effect.sleep(HOME_SCAN_TIMEOUT).pipe(
              // Abort before the race interrupts the child, so a stuck rg stops
              // on the signal instead of waiting for interruption alone.
              Effect.tap(() => Effect.sync(() => controller.abort())),
              Effect.as(Option.none()),
            ),
          )
        : scanned
      const outcome = yield* bounded.pipe(Effect.ensuring(Effect.sync(() => controller.abort())))
      // A timeout keeps the partial index on the first scan so search still
      // answers, and keeps the previous complete index on later ones.
      if (!initialized || Option.isSome(outcome)) index = next
      refreshInterval = Option.isNone(outcome) ? HOME_RETRY_INTERVAL : REFRESH_INTERVAL
      if (Option.isNone(outcome))
        yield* Effect.logWarning("file search scan timed out", {
          directory: location.directory,
          limit: broad ? HOME_SCAN_LIMIT : undefined,
        })
      initialized = true
    }).pipe(Effect.orDie)
    const refresh = Effect.suspend(() => {
      if (refreshing) return initialized ? Effect.void : Deferred.await(refreshing)
      if (initialized && clock.currentTimeMillisUnsafe() < settledAt + refreshInterval) return Effect.void

      const attempt = Deferred.makeUnsafe<void>()
      refreshing = attempt
      return scan.pipe(
        Effect.onExit((exit) =>
          Effect.sync(() => {
            settledAt = clock.currentTimeMillisUnsafe()
            if (refreshing === attempt) refreshing = undefined
            Deferred.doneUnsafe(attempt, exit)
          }),
        ),
        Effect.forkIn(scope),
        Effect.flatMap(() => (initialized ? Effect.void : Deferred.await(attempt))),
      )
    })
    return Service.of({
      find: (input) =>
        environment.rg
          ? Effect.gen(function* () {
              yield* refresh
              return search(index, input, sep)
            })
          : Effect.fail(new UnavailableError({ message: "Search is not available in this environment" })),
    })
  }),
)

const FFF_SCAN_WAIT = Duration.seconds(3)

type CreatePicker = (options: Fff.Init) => Fff.Result<Fff.Picker>

function createPicker(
  create: CreatePicker,
  directory: string,
): { ok: true; value: Fff.Picker } | { ok: false; error: unknown } {
  try {
    return create({
      basePath: directory,
      aiMode: true,
      disableMmapCache: true,
      disableContentIndexing: true,
    })
  } catch (error) {
    return { ok: false, error }
  }
}

// Each fff picker owns its own scanner, watcher and git threads, so it starts on the first search
// instead of when the Location boots.
export const makeFffLayer = (create: CreatePicker) =>
  Layer.effect(
    Service,
    Effect.gen(function* () {
      const location = yield* Location.Service
      let state: { readonly result: ReturnType<typeof createPicker>; scanned: boolean } | "closed" | undefined
      // The layer owns the picker before it exists: creating and publishing it is one synchronous,
      // uninterruptible step, so an interrupted search can't leave a native picker without this finalizer.
      yield* Effect.addFinalizer(() =>
        Effect.sync(() => {
          if (typeof state === "object" && state.result.ok) state.result.value.destroy()
          state = "closed"
        }),
      )
      const acquire = Effect.uninterruptible(
        Effect.sync(() => {
          if (state !== undefined) return { current: state, created: false }
          state = { result: createPicker(create, location.directory), scanned: false }
          return { current: state, created: true }
        }),
      )
      const picker = Effect.gen(function* () {
        const { current, created } = yield* acquire
        if (current === "closed") return undefined
        if (!current.result.ok) {
          if (created) yield* Effect.logWarning("failed to initialize fff", { error: current.result.error })
          return undefined
        }
        if (!current.scanned) {
          const value = current.result.value
          yield* Effect.gen(function* () {
            while (value.isScanning()) yield* Effect.sleep("20 millis")
          }).pipe(Effect.timeoutOption(FFF_SCAN_WAIT))
          current.scanned = true
        }
        return current.result.value
      })
      return Service.of({
        find: (input) =>
          Effect.gen(function* () {
            const finder = yield* picker
            if (!finder) return []
            const options = { pageIndex: 0, pageSize: input.limit ?? 50 }
            const items = (() => {
              if (input.type === "file") {
                const found = finder.fileSearch(input.query.trim(), options)
                if (!found.ok) throw found.error
                return found.value.items.map((item, index) => ({
                  path: item.relativePath,
                  type: "file" as const,
                  score: found.value.scores[index]?.total ?? 0,
                }))
              }
              if (input.type === "directory") {
                const found = finder.directorySearch(input.query.trim(), options)
                if (!found.ok) throw found.error
                return found.value.items.map((item, index) => ({
                  path: item.relativePath,
                  type: "directory" as const,
                  score: found.value.scores[index]?.total ?? 0,
                }))
              }
              const found = finder.mixedSearch(input.query.trim(), options)
              if (!found.ok) throw found.error
              return found.value.items.map((item, index) => ({
                path: item.item.relativePath,
                type: item.type,
                score: found.value.scores[index]?.total ?? 0,
              }))
            })()
            return items
              .sort((a, b) => b.score - a.score || a.path.length - b.path.length)
              .map((item) => {
                const relative = (path.sep === "\\" ? item.path.replaceAll("\\", "/") : item.path).replace(/\/$/, "")
                return FileSystem.Entry.make({
                  path: RelativePath.make(relative + (item.type === "directory" ? path.sep : "")),
                  type: item.type,
                })
              })
          }),
      })
    }),
  )

export const fffLayer = makeFffLayer(Fff.create)

const layer = (options?: Options) =>
  Layer.unwrap(
    Effect.gen(function* () {
      const location = yield* Location.Service
      const environment = yield* Environment.Service
      // fff indexes a directory on the server's own disk in-process, so only the server's own environment can use it.
      // Ripgrep routes through the Location environment spawner.
      if (!environment.local) return ripgrepLayer
      if (options?.fff === false || (options?.fff === undefined && process.platform === "win32") || !Fff.available())
        return ripgrepLayer
      // fff indexes and watches everything below its base path. A worktree
      // rooted at home, or at an ancestor of home, would index the home tree,
      // so only a location whose nearest worktree does not contain home may
      // use fff. Non-VCS locations can contain many repositories, so avoid
      // eagerly content-indexing the entire aggregate tree.
      return location.vcs && !Protected.containsHome(location.project.directory) ? fffLayer : ripgrepLayer
    }),
  )

export function configured(options?: Options) {
  return makeLocationNode({
    service: Service,
    layer: layer(options),
    deps: [Location.node, Environment.node, Ripgrep.node],
  })
}

export const node = configured()
