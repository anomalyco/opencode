export * as ConfigSkillPlugin from "./skill.js"

import { define } from "@opencode/plugin/effect/plugin"
import type { Entry } from "@opencode/schema/config"
import { FSUtil } from "@opencode/util/fs-util"
import { Global } from "@opencode/util/global"
import path from "path"
import { isDeepStrictEqual } from "node:util"
import { Effect, FiberMap, PubSub, SchemaIssue, Semaphore, Stream } from "effect"
import { Config } from "../../config.js"
import { Watcher } from "../../filesystem/watcher.js"
import { Location } from "../../location.js"
import { AbsolutePath } from "../../schema.js"
import { Skill } from "../../skill.js"
import { SkillDiscovery } from "../../skill/discovery.js"
import { SkillFile } from "./skill-file.js"
import { SkillScan } from "./skill-scan.js"

type Source = Skill.DirectorySource | Skill.UrlSource

/**
 * Watches skill sources and coalesces bursts of file events into one serialized rescan.
 * The skill plugin and the `.claude`/`.agents` compatibility plugin each own one pipeline.
 */
const sourceWatches = Effect.fnUntraced(function* () {
  const watcher = yield* Watcher.Service
  const watches = yield* FiberMap.make<string>()
  const changes = yield* PubSub.sliding<string>(1)
  const lock = Semaphore.makeUnsafe(1)
  const key = (type: "file" | "directory", target: string, identity?: string) =>
    identity ? `${type}\0${path.resolve(target)}\0${identity}` : `${type}\0${path.resolve(target)}`

  let kept: Set<string> | undefined

  const removeMatching = (type: "file" | "directory", target: string, except?: string): Effect.Effect<void> =>
    Effect.suspend(() => {
      const base = key(type, target)
      const prefix = `${base}\0`
      const matches = Array.from(watches, ([id]) => id).filter(
        (id) => id !== except && (id === base || id.startsWith(prefix)),
      )
      for (const id of matches) kept?.delete(id)
      if (except === undefined) kept?.delete(base)
      return Effect.forEach(matches, (id) => FiberMap.remove(watches, id), { discard: true })
    })

  const watch = Effect.fn("ConfigSkillPlugin.watch")(function* (target: string, type: "file" | "directory") {
    const resolved = path.resolve(target)
    const identity = type === "directory" ? yield* Watcher.directoryIdentity(resolved) : undefined
    const id = key(type, resolved, identity)
    kept?.add(id)
    // Stop and await any stale watch for the same target before opening the replacement so
    // @parcel/watcher finishes unsubscribing before the new subscription is created.
    yield* removeMatching(type, resolved, id)
    yield* watcher
      .subscribe(type === "directory" ? { path: resolved, type, ignore: SkillScan.ignore } : { path: resolved, type })
      .pipe(
        Effect.flatMap(Stream.runForEach((update) => PubSub.publish(changes, update.path).pipe(Effect.asVoid))),
        FiberMap.run(watches, id, { onlyIfMissing: true, startImmediately: true }),
      )
  })

  return {
    watch,
    /** Drops a watch for a target that disappeared, so its re-creation is watched again. */
    forget: (type: "file" | "directory", target: string) => removeMatching(type, target),
    /** Retains watches recorded during `effect` and drops only stale entries once it completes. */
    sync: <A, E, R>(effect: Effect.Effect<A, E, R>) =>
      Effect.suspend(() => {
        const desired = new Set<string>()
        kept = desired
        return effect.pipe(
          Effect.tap(() =>
            Effect.forEach(
              Array.from(watches, ([id]) => id).filter((id) => !desired.has(id)),
              (id) => FiberMap.remove(watches, id),
              { discard: true },
            ),
          ),
          Effect.ensuring(
            Effect.sync(() => {
              if (kept === desired) kept = undefined
            }),
          ),
        )
      }),
    /** Feeds one change into the rescan pipeline. */
    publish: (file: string) => PubSub.publish(changes, file).pipe(Effect.asVoid),
    /** Serializes rescans so two config updates cannot interleave their watch sets. */
    serialized: <A, E, R>(effect: Effect.Effect<A, E, R>) => lock.withPermit(effect),
    /**
     * Runs `rescan` once per burst. Subscribing before debouncing keeps updates that arrive
     * while the debounce starts its pull.
     */
    rescan: <R>(rescan: (file: string) => Effect.Effect<void, never, R>) =>
      PubSub.subscribe(changes).pipe(
        Effect.flatMap((updates) =>
          Stream.fromSubscription(updates).pipe(
            Stream.debounce("100 millis"),
            Stream.runForEach(rescan),
            Effect.forkScoped({ startImmediately: true }),
          ),
        ),
      ),
  }
})

const formatIssue = SchemaIssue.makeFormatterDefault()

export const Plugin = define({
  id: "opencode.config.skill",
  effect: Effect.fn(function* (ctx) {
    const config = yield* Config.Service
    const discovery = yield* SkillDiscovery.Service
    const fs = yield* FSUtil.Service
    const global = yield* Global.Service
    const location = yield* Location.Service
    const loaded: { sources: Source[]; skills: Skill.Info[]; complete: boolean } = {
      sources: [],
      skills: [],
      complete: false,
    }
    const sources = yield* sourceWatches()

    function firstMissing(target: string): Effect.Effect<string | undefined> {
      const parent = path.dirname(target)
      if (parent === target) return Effect.undefined
      return fs.isDir(parent).pipe(Effect.flatMap((exists) => (exists ? Effect.succeed(target) : firstMissing(parent))))
    }

    const watchDirectory: (directory: string) => Effect.Effect<string[]> = Effect.fn(
      "ConfigSkillPlugin.watchDirectory",
    )(function* (directory: string) {
      const target = path.resolve(directory)
      const resolved = yield* fs.realPath(directory).pipe(Effect.orElseSucceed(() => undefined))
      if (resolved) {
        yield* sources.watch(resolved, "directory")
        if (resolved !== target) yield* sources.watch(target, "file")
        return resolved === target ? [target] : [target, resolved]
      }
      const missing = yield* firstMissing(target)
      if (missing) yield* sources.watch(missing, "file")
      if (
        yield* fs.realPath(directory).pipe(
          Effect.as(true),
          Effect.orElseSucceed(() => false),
        )
      ) {
        if (missing) yield* sources.forget("file", missing)
        return yield* watchDirectory(directory)
      }
      return [target]
    })

    function resolve(entries: Entry[]) {
      const result: Source[] = []
      const add = (source: Source) => {
        if (result.some((item) => Skill.Source.equals(item, source))) return
        result.push(source)
      }
      const directories = entries.flatMap((entry) => (entry.type === "directory" ? [entry.path] : []))
      const items = entries.flatMap((entry) => (entry.type === "document" ? (entry.info.skills ?? []) : []))
      for (const directory of directories) {
        add(Skill.DirectorySource.make({ type: "directory", path: AbsolutePath.make(path.join(directory, "skill")) }))
        add(Skill.DirectorySource.make({ type: "directory", path: AbsolutePath.make(path.join(directory, "skills")) }))
      }
      for (const item of items) {
        if (URL.canParse(item) && /^(https?:)$/.test(new URL(item).protocol)) {
          add(Skill.UrlSource.make({ type: "url", url: item }))
          continue
        }
        const expanded = FSUtil.expandHome(item, global.home)
        add(
          Skill.DirectorySource.make({
            type: "directory",
            path: AbsolutePath.make(path.isAbsolute(expanded) ? expanded : path.join(location.directory, expanded)),
          }),
        )
      }
      return result
    }

    const load = Effect.fn("ConfigSkillPlugin.load")(function* (source: Source) {
      const directories =
        source.type === "directory"
          ? [source.path]
          : yield* discovery.pull(source.url).pipe(
              Effect.catchCause((cause) =>
                Effect.logWarning("failed to load skill source", {
                  source: Skill.Source.key(source),
                  cause,
                }).pipe(Effect.as([] as AbsolutePath[])),
              ),
            )
      // A failed pull yields no directories, the same as an empty index.
      if (source.type === "url" && directories.length === 0) loaded.complete = false
      const roots = (yield* Effect.forEach(directories, watchDirectory)).flat()
      const skills: Skill.Info[] = []
      for (const directory of directories) {
        for (const filepath of yield* SkillScan.scan(directory)) {
          const resolved = yield* fs.realPath(filepath).pipe(Effect.orElseSucceed(() => filepath))
          if (!roots.some((root) => FSUtil.contains(root, resolved))) yield* sources.watch(resolved, "file")
          const content = yield* fs.readFileStringSafe(filepath).pipe(Effect.orElseSucceed(() => undefined))
          if (!content) continue
          const parsed = SkillFile.parse(directory, filepath, content)
          if (parsed._tag === "Skipped") {
            yield* Effect.logWarning("skill file skipped", {
              filepath,
              reason: parsed.reason,
              ...(parsed.reason === "frontmatter" ? { issue: formatIssue(parsed.issue) } : {}),
            })
            continue
          }
          skills.push(parsed.skill)
        }
      }
      yield* Effect.logDebug("skill source loaded", {
        source: Skill.Source.key(source),
        type: source.type,
        directories,
        skills: skills.map((skill) => skill.id),
      })
      return skills
    })

    const refresh = Effect.fn("ConfigSkillPlugin.refresh")(
      function* (file?: string) {
        // Without a changed file the rescan comes from config. The same sources are already loaded and
        // watched, so skip it unless the last rescan left a remote source unloaded.
        if (!file) {
          const next = resolve(yield* config.entries())
          if (loaded.complete && isDeepStrictEqual(loaded.sources, next)) return false
          loaded.sources = next
        }
        loaded.complete = true
        const skills = new Map<Skill.ID, Skill.Info>()
        const current = loaded.sources
        yield* sources.sync(
          Effect.gen(function* () {
            for (const source of current) {
              for (const skill of yield* load(source)) skills.set(skill.id, skill)
            }
          }),
        )
        loaded.skills = Array.from(skills.values())
        if (file) {
          yield* Effect.logInfo("skills rescanned", {
            file,
            sources: current.map(Skill.Source.key),
            skills: loaded.skills.map((skill) => skill.id),
          })
        }
        return true
      },
      (effect, _file?: string) => sources.serialized(effect),
    )

    // Editor saves arrive as bursts of watcher events; settle before rescanning once.
    yield* sources.rescan((file) => refresh(file).pipe(Effect.andThen(ctx.skill.reload())))
    // Subscribe before the first config read so an update in between still triggers a rescan.
    yield* ctx.event.subscribe({ types: ["config.updated"] }).pipe(
      Stream.runForEach(() =>
        refresh().pipe(Effect.flatMap((rescanned) => (rescanned ? ctx.skill.reload() : Effect.void))),
      ),
      Effect.forkScoped({ startImmediately: true }),
    )
    yield* refresh()
    yield* ctx.skill.transform((editor) => {
      for (const skill of loaded.skills) editor.add(skill)
    })
  }),
})

/** Loads `.claude` and `.agents` skills through the same pipeline, filtered to the compatibility roots. */
export const CompatibilityPlugin = define({
  id: "opencode.config.compatibility",
  effect: Effect.fn(function* (ctx) {
    const config = yield* Config.Service
    const fs = yield* FSUtil.Service
    const sources = yield* sourceWatches()
    const skills: Skill.Info[] = []
    const compatibility = () =>
      config.compatibility ? config.compatibility() : Effect.succeed({ claude: [], agents: [] })

    const refresh = Effect.fn("ConfigCompatibilityPlugin.refresh")(
      function* () {
        const roots = yield* compatibility()
        const directories = [...roots.claude, ...roots.agents].map((root) => path.join(root, "skills"))
        const loaded = new Map<Skill.ID, Skill.Info>()
        yield* sources.sync(
          Effect.gen(function* () {
            for (const directory of directories) {
              const resolved = yield* fs.realPath(directory).pipe(Effect.orElseSucceed(() => undefined))
              if (!resolved) continue
              yield* sources.watch(resolved, "directory")
              for (const filepath of yield* SkillScan.scan(resolved)) {
                const content = yield* fs.readFileStringSafe(filepath).pipe(Effect.orElseSucceed(() => undefined))
                if (!content) continue
                const parsed = SkillFile.parse(resolved, filepath, content)
                if (parsed._tag === "Skipped") {
                  yield* Effect.logWarning("skill file skipped", {
                    filepath,
                    reason: parsed.reason,
                    ...(parsed.reason === "frontmatter" ? { issue: formatIssue(parsed.issue) } : {}),
                  })
                  continue
                }
                loaded.set(parsed.skill.id, parsed.skill)
              }
            }
          }),
        )
        skills.splice(0, skills.length, ...loaded.values())
      },
      (effect) => sources.serialized(effect),
    )

    yield* sources.rescan(() => refresh().pipe(Effect.andThen(ctx.skill.reload())))
    yield* config.changes().pipe(
      Stream.filterEffect((update) =>
        Effect.map(compatibility(), (roots) => isCompatibilitySource(roots, update.path)),
      ),
      Stream.runForEach((update) => sources.publish(update.path)),
      Effect.forkScoped({ startImmediately: true }),
    )
    yield* refresh()
    yield* ctx.skill.transform((editor) => {
      for (const skill of skills) editor.add(skill)
    })
  }),
})

const sourceDirectories = [".claude", ".agents"] as const

function isCompatibilitySource(
  roots: { readonly claude: readonly string[]; readonly agents: readonly string[] },
  file: string,
) {
  return (
    sourceDirectories.some((name) => path.basename(file) === name) ||
    [...roots.claude, ...roots.agents].some((root) => FSUtil.contains(root, file))
  )
}
