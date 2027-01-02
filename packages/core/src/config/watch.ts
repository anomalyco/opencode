export * as ConfigWatch from "./watch.js"

import path from "path"
import { Effect } from "effect"
import { FSUtil } from "@opencode/util/fs-util"
import type { Watcher } from "../filesystem/watcher.js"
import { ConfigDiscovery } from "./discovery.js"

// Case-insensitive everywhere: macOS volumes usually are too, and a false match only costs a reload.
function key(file: string) {
  return path.normalize(file).toLowerCase()
}

/** Canonical targets of symlinked references; writes to them happen outside the reference's directory. */
export const targets = Effect.fnUntraced(function* (references: Set<string>) {
  const fs = yield* FSUtil.Service
  const files = Array.from(references)
  const real = yield* Effect.forEach(files, (file) => fs.realPath(file).pipe(Effect.orElseSucceed(() => file)), {
    concurrency: "unbounded",
  })
  return real.filter((file, index) => file !== files[index])
})

/** Paths whose content or presence feeds the loaded config; other writes under watched roots do not. */
export function inputs(sources: ConfigDiscovery.Sources, references: Set<string>, real: readonly string[]) {
  const roots = [
    ...(sources.system ? [sources.system.path] : []),
    ...(sources.global ? [sources.global] : []),
    ...sources.project.map((root) => root.path),
  ]
  const paths = new Set(
    [
      ...roots,
      ...roots.flatMap((root) => ConfigDiscovery.names.map((name) => path.join(root, name))),
      ...sources.direct,
      ...sources.claude,
      ...sources.agents,
      ...(sources.explicit ? [sources.explicit] : []),
      ...references,
      ...real,
    ].map(key),
  )
  return (file: string) => paths.has(key(file))
}

export function plan(sources: ConfigDiscovery.Sources, targets: readonly string[] = []) {
  const directories = [
    ...(sources.system?.present ? [sources.system.path] : []),
    ...(sources.global ? [sources.global] : []),
    ...sources.project.filter((root) => root.present).map((root) => root.path),
  ]
  const files = [
    ...(sources.system ? [sources.system.path] : []),
    ...sources.direct,
    ...sources.project.map((root) => root.path),
    ...sources.claude,
    ...sources.agents,
    ...(sources.explicit ? [sources.explicit] : []),
    ...targets,
  ]
  // Keep a parent watch for each root so deletion/recreation is observable.
  const parents = Map.groupBy(
    files.filter((file) => !directories.some((directory) => file !== directory && FSUtil.contains(directory, file))),
    (file) => path.dirname(file),
  )
  return new Map(
    [
      ...directories.map((path) => ({
        path,
        type: "directory" as const,
        ignore: FSUtil.ignoreGlobs,
      })),
      // Skip filesystem roots (`C:\`, `E:\`, `/`) so `fs.watch` never attaches to an entire drive.
      ...Array.from(parents)
        .filter(([parent]) => path.dirname(parent) !== parent)
        .map(([parent, files]) => ({
          path: parent,
          type: "entries" as const,
          names: [...new Set(files.map((file) => path.basename(file)))].toSorted(),
        })),
    ].map((target) => [JSON.stringify(target), target satisfies Watcher.WatchInput]),
  )
}
