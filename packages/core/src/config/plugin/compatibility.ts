export * as ConfigCompatibilityPlugin from "./compatibility.js"

import { define } from "@opencode/plugin/effect/plugin"
import { FSUtil } from "@opencode/util/fs-util"
import path from "path"
import { stat } from "fs/promises"
import { Effect, FiberMap, PubSub, Semaphore, Stream } from "effect"
import { Config } from "../../config.js"
import { Watcher } from "../../filesystem/watcher.js"
import { Skill } from "../../skill.js"
import { SkillFile } from "./skill-file.js"
import { SkillScan } from "./skill-scan.js"

export const Plugin = define({
  id: "opencode.config.compatibility",
  effect: Effect.fn(function* (ctx) {
    const config = yield* Config.Service
    const fs = yield* FSUtil.Service
    const watcher = yield* Watcher.Service
    const watches = yield* FiberMap.make<string>()
    const directoryWatches = new Map<string, string>()
    const changes = yield* PubSub.sliding<string>(1)
    const lock = Semaphore.makeUnsafe(1)
    const skills: Skill.Info[] = []
    const compatibility = () =>
      config.compatibility ? config.compatibility() : Effect.succeed({ claude: [], agents: [] })

    const watch = Effect.fn("ConfigCompatibilityPlugin.watch")(function* (
      nextKeys: Set<string>,
      target: string,
      type: "file" | "directory",
    ) {
      const identity =
        type === "directory"
          ? yield* Effect.promise(() =>
              stat(target, { bigint: true })
                .then((info) => `${info.dev}:${info.ino}`)
                .catch(() => undefined),
            )
          : undefined
      // Native directory watches may not survive same-path replacement.
      const key = type === "directory" ? `${type}:${target}:${identity}` : `${type}:${target}`
      if (type === "directory") {
        const previous = directoryWatches.get(target)
        if (previous && previous !== key) {
          // The native watcher is shared by path, so close the old subscriber first.
          yield* FiberMap.remove(watches, previous)
        }
        directoryWatches.set(target, key)
      }
      nextKeys.add(key)
      if (yield* FiberMap.has(watches, key)) return
      const updates = yield* watcher.subscribe(
        type === "directory" ? { path: target, type, ignore: SkillScan.ignore } : { path: target, type },
      )
      yield* FiberMap.run(
        watches,
        key,
        updates.pipe(Stream.runForEach((update) => PubSub.publish(changes, update.path).pipe(Effect.asVoid))),
        { onlyIfMissing: true, startImmediately: true },
      )
    })

    const refresh = Effect.fn("ConfigCompatibilityPlugin.refresh")(
      function* () {
        const nextKeys = new Set<string>()
        const roots = yield* compatibility()
        const directories = [...roots.claude, ...roots.agents].map((root) => path.join(root, "skills"))
        const loaded = new Map<Skill.ID, Skill.Info>()
        for (const directory of directories) {
          const target = path.resolve(directory)
          const resolved = yield* fs.realPath(directory).pipe(Effect.orElseSucceed(() => undefined))
          if (!resolved) {
            yield* watch(nextKeys, target, "file")
            continue
          }
          yield* watch(nextKeys, resolved, "directory")
          if (resolved !== target) yield* watch(nextKeys, target, "file")
          for (const filepath of yield* SkillScan.scan(resolved)) {
            const content = yield* fs.readFileStringSafe(filepath).pipe(Effect.orElseSucceed(() => undefined))
            if (!content) continue
            const parsed = SkillFile.parse(resolved, filepath, content)
            if (parsed._tag === "Parsed") loaded.set(parsed.skill.id, parsed.skill)
          }
        }
        for (const [target, key] of Array.from(directoryWatches)) {
          if (nextKeys.has(key)) continue
          yield* FiberMap.remove(watches, key)
          directoryWatches.delete(target)
        }
        for (const [key] of Array.from(watches)) {
          if (!nextKeys.has(key)) yield* FiberMap.remove(watches, key)
        }
        skills.splice(0, skills.length, ...loaded.values())
      },
      (effect) => lock.withPermit(effect),
    )

    const reload = refresh().pipe(Effect.andThen(ctx.skill.reload()))
    const updates = yield* PubSub.subscribe(changes)
    yield* Stream.fromSubscription(updates).pipe(
      Stream.debounce("100 millis"),
      Stream.runForEach(() => reload),
      Effect.forkScoped({ startImmediately: true }),
    )
    yield* config.changes().pipe(
      Stream.filterEffect((update) =>
        Effect.map(compatibility(), (roots) => isCompatibilitySource(roots, update.path)),
      ),
      Stream.runForEach((update) => PubSub.publish(changes, update.path).pipe(Effect.asVoid)),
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
