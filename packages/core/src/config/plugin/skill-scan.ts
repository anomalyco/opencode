export * as SkillScan from "./skill-scan.js"

import { FSUtil } from "@opencode/util/fs-util"
import path from "path"
import { stat } from "fs/promises"
import { Effect, FiberMap, Stream } from "effect"
import { Watcher } from "../../filesystem/watcher.js"

const MAX_DEPTH = 6

export const ignore = [...FSUtil.ignoreGlobs, "**/.*", "**/.*/**"]

const directoryIdentity = (target: string) =>
  Effect.promise(() =>
    stat(target, { bigint: true })
      .then((info) => `${info.dev}:${info.ino}`)
      .catch(() => undefined),
  )

export const makeWatches = Effect.fnUntraced(function* (onChange: (filepath: string) => Effect.Effect<void>) {
  const fs = yield* FSUtil.Service
  const watcher = yield* Watcher.Service
  const fibers = yield* FiberMap.make<string>()
  const identities = new Map<string, string>()

  const watch = Effect.fnUntraced(function* (next: Set<string>, directory: string, type: "file" | "directory") {
    const target = path.resolve(directory)
    const key = `${type}:${target}`
    const identity = type === "directory" ? yield* directoryIdentity(target) : undefined
    next.add(key)
    if (yield* FiberMap.has(fibers, key)) {
      if (type !== "directory" || (identity !== undefined && identities.get(key) === identity)) return
      // The native watcher is shared by path, so close the old subscriber before reopening.
      yield* FiberMap.remove(fibers, key)
    }
    const updates = yield* watcher.subscribe(
      type === "directory" ? { path: target, type, ignore } : { path: target, type },
    )
    identities.delete(key)
    if (identity !== undefined) identities.set(key, identity)
    yield* FiberMap.run(
      fibers,
      key,
      updates.pipe(
        Stream.runForEach((update) => {
          // A root event can mean replacement even when the filesystem reuses its inode.
          if (type === "directory" && path.resolve(update.path) === target) identities.delete(key)
          return onChange(update.path)
        }),
      ),
      { onlyIfMissing: true, startImmediately: true },
    )
  })

  function firstMissing(target: string): Effect.Effect<string | undefined> {
    const parent = path.dirname(target)
    if (parent === target) return Effect.undefined
    return fs.isDir(parent).pipe(Effect.flatMap((exists) => (exists ? Effect.succeed(target) : firstMissing(parent))))
  }

  const directory: (
    next: Set<string>,
    input: string,
  ) => Effect.Effect<{ readonly resolved: string | undefined; readonly roots: string[] }> = Effect.fnUntraced(
    function* (next: Set<string>, input: string) {
      const target = path.resolve(input)
      const resolved = yield* fs.realPath(input).pipe(Effect.orElseSucceed(() => undefined))
      if (resolved) {
        yield* watch(next, resolved, "directory")
        if (resolved !== target) yield* watch(next, target, "file")
        return { resolved, roots: resolved === target ? [target] : [target, resolved] }
      }
      const missing = yield* firstMissing(target)
      if (missing) yield* watch(next, missing, "file")
      if (
        yield* fs.realPath(input).pipe(
          Effect.as(true),
          Effect.orElseSucceed(() => false),
        )
      ) {
        if (missing) {
          const key = `file:${path.resolve(missing)}`
          next.delete(key)
          yield* FiberMap.remove(fibers, key)
        }
        return yield* directory(next, input)
      }
      return { resolved: undefined, roots: [target] }
    },
  )

  const prune = Effect.fnUntraced(function* (next: Set<string>) {
    for (const [key] of Array.from(fibers)) {
      if (next.has(key)) continue
      identities.delete(key)
      yield* FiberMap.remove(fibers, key)
    }
    for (const key of Array.from(identities.keys())) {
      if (!next.has(key)) identities.delete(key)
    }
  })

  return {
    file: (next: Set<string>, target: string) => watch(next, target, "file"),
    directory,
    prune,
  }
})

export const scan = Effect.fn("SkillScan.scan")(function* (root: string) {
  const fs = yield* FSUtil.Service
  const files: string[] = []
  const queue = [{ directory: root, depth: 0 }]
  for (const item of queue) {
    const entries = yield* fs.readDirectoryEntries(item.directory).pipe(Effect.orElseSucceed(() => []))
    const children = yield* Effect.forEach(
      entries.filter((entry) => !entry.name.startsWith(".") && !FSUtil.ignoredDirectories.includes(entry.name)),
      (entry) => {
        const target = path.join(item.directory, entry.name)
        if (entry.type !== "SymbolicLink") return Effect.succeed({ name: entry.name, path: target, type: entry.type })
        return fs.stat(target).pipe(
          Effect.map((info) => info.type),
          Effect.orElseSucceed(() => "Unknown" as const),
          Effect.map((type) => ({ name: entry.name, path: target, type })),
        )
      },
    )
    const skill = children.find((child) => child.type === "File" && child.name === "SKILL.md")
    if (skill) {
      files.push(skill.path)
      continue
    }
    if (item.depth === 0)
      files.push(
        ...children.filter((child) => child.type === "File" && child.name.endsWith(".md")).map((child) => child.path),
      )
    if (item.depth < MAX_DEPTH)
      queue.push(
        ...children
          .filter((child) => child.type === "Directory")
          .map((child) => ({ directory: child.path, depth: item.depth + 1 })),
      )
  }
  return files.toSorted()
})
