export * as ConfigEntryObserver from "./entry-observer.js"

import type { EventDomain } from "@opencode/plugin/effect/event"
import type { Entry } from "@opencode/schema/config"
import { FSUtil } from "@opencode/util/fs-util"
import { Effect, FiberMap, Option, PubSub, Stream } from "effect"
import path from "path"
import { isDeepStrictEqual } from "node:util"
import { Config } from "../../config.js"
import { Watcher } from "../../filesystem/watcher.js"

export const observe = Effect.fnUntraced(function* (
  config: Config.Interface,
  event: EventDomain,
  reload: Effect.Effect<void>,
  select?: (entries: readonly Entry[]) => unknown,
) {
  const loaded = { entries: yield* config.entries() }
  const refresh = Effect.gen(function* () {
    const entries = yield* config.entries()
    const changed = !select || !isDeepStrictEqual(select(loaded.entries), select(entries))
    loaded.entries = entries
    if (changed) yield* reload
  })
  yield* event.subscribe({ types: ["config.updated"] }).pipe(
    Stream.runForEach(() => refresh),
    Effect.forkScoped({ startImmediately: true }),
  )
  // Close the race between the first read and establishing the subscription.
  loaded.entries = yield* config.entries()
  return loaded
})

/**
 * Loads documents from config entries and reloads them when config is updated or a file changes
 * under one of `directories` in a config directory.
 */
export const observeSources = Effect.fnUntraced(function* <A>(input: {
  readonly config: Config.Interface
  readonly event: EventDomain
  readonly directories: readonly string[]
  readonly load: () => Effect.Effect<A[]>
  readonly reload: Effect.Effect<void>
}) {
  const config = input.config
  const watcher = Option.getOrUndefined(yield* Effect.serviceOption(Watcher.Service))
  const loaded = { documents: [] as A[] }
  const reload = input.load().pipe(
    Effect.tap((documents) => Effect.sync(() => (loaded.documents = documents))),
    Effect.andThen(input.reload),
  )
  // One trigger feed serializes reloads and shares one debounce window;
  // subscribing before the initial scan means updates racing the scan still
  // trigger a rebuild. Each source is subscribed eagerly on its own fiber
  // (Stream.merge and Stream.debounce both open upstream a fiber hop later)
  // so no update slips through while the debounce starts its pull.
  const changes = yield* PubSub.sliding<void>(1)
  const notify = () => PubSub.publish(changes, undefined)
  // A source directory that is a symlink (`<root>/agents -> /elsewhere/agents`) sits outside the
  // watched configuration roots, so the change feed never reports edits under its target.
  const resync = watcher
    ? yield* watchResolvedSources({ watcher, config, directories: input.directories, notify })
    : Effect.void
  yield* config.changes().pipe(
    Stream.filterEffect((update) =>
      Effect.map(config.entries(), (entries) => isDirectorySource(entries, update.path, input.directories)),
    ),
    Stream.runForEach(notify),
    Effect.forkScoped({ startImmediately: true }),
  )
  yield* input.event.subscribe({ types: ["config.updated"] }).pipe(
    Stream.runForEach(() => resync.pipe(Effect.andThen(notify()))),
    Effect.forkScoped({ startImmediately: true }),
  )
  const updates = yield* PubSub.subscribe(changes)
  yield* Stream.fromSubscription(updates).pipe(
    Stream.debounce("100 millis"),
    Stream.runForEach(() => reload),
    Effect.forkScoped({ startImmediately: true }),
  )
  yield* resync
  loaded.documents = yield* input.load()
  return loaded
})

/**
 * Watches the resolved target of every source directory that is a symlink to somewhere else, since
 * the config watch only follows the configuration roots' own trees.
 */
const watchResolvedSources = Effect.fnUntraced(function* (input: {
  readonly watcher: Watcher.Interface
  readonly config: Config.Interface
  readonly directories: readonly string[]
  readonly notify: () => Effect.Effect<void>
}) {
  const fs = yield* FSUtil.Service
  const targets = yield* FiberMap.make<string>()
  return Effect.gen(function* () {
    const resolved = new Set<string>()
    for (const entry of yield* input.config.entries()) {
      if (entry.type !== "directory") continue
      for (const name of input.directories) {
        const directory = path.join(entry.path, name)
        const real = yield* fs.realPath(directory).pipe(Effect.orElseSucceed(() => undefined))
        if (real !== undefined && real !== path.resolve(directory)) resolved.add(real)
      }
    }
    for (const [key] of Array.from(targets)) if (!resolved.has(key)) yield* FiberMap.remove(targets, key)
    for (const target of resolved) {
      yield* input.watcher
        .subscribe({ path: target, type: "directory", ignore: FSUtil.ignoreGlobs })
        .pipe(
          Effect.flatMap(Stream.runForEach(() => input.notify())),
          FiberMap.run(targets, target, { onlyIfMissing: true, startImmediately: true }),
        )
    }
  })
})

// Matches anything at or under <root>/<name> for a config directory. No file-suffix
// check: directory-level events such as renames carry no per-file paths.
export function isDirectorySource(entries: readonly Entry[], file: string, names: readonly string[]) {
  return entries.some(
    (entry) => entry.type === "directory" && names.some((name) => FSUtil.contains(path.join(entry.path, name), file)),
  )
}
