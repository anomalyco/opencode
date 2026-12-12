import { readFileSync, readdirSync } from "node:fs"
import { fileURLToPath, pathToFileURL } from "node:url"
import path from "node:path"
import { Hash } from "@opencode/util/hash"

type LoadedSource = { version: string; module: unknown }
type TrackedFile = { digest: string; directory: boolean }
type SharedSource = {
  loaded: Promise<LoadedSource>
  files: Map<string, TrackedFile>
  owners: Set<(file: string) => void>
  state: { dispose?: () => void; disposed: boolean }
}

const shared = new Map<string, SharedSource>()

// Keep source fingerprints and import attempts together. Filesystem events
// should reload changed local graphs, not repeat unchanged evaluations.
// Entries are shared across instances by normalized entrypoint URL while at
// least one live instance owns them so multiple Locations reuse the same
// local plugin module evaluation without leaking entries or watchers.
export function createPluginSources(watch: (file: string) => Promise<void>) {
  const owned = new Map<string, SharedSource>()
  const watching = new Set<Promise<void>>()
  let disposed = false
  const scheduleWatch = (file: string) => {
    const pending = watch(file).finally(() => watching.delete(pending))
    watching.add(pending)
    // Watch setup can be interrupted while module evaluation is still pending.
    void pending.catch(() => {})
  }
  const awaitWatching = () => (watching.size > 0 ? Promise.all(watching) : undefined)
  const attach = (key: string, entry: SharedSource) => {
    const previous = owned.get(key)
    if (previous === entry) return
    if (previous) releaseSharedSource(key, previous, scheduleWatch)
    owned.set(key, entry)
    entry.owners.add(scheduleWatch)
    for (const file of entry.files.keys()) scheduleWatch(file)
  }
  return {
    read: async (entrypoint: string) => {
      if (watching.size > 0) await Promise.all(watching)
      const key = new URL(entrypoint).href
      const current = shared.get(key)
      const entry = current && isFresh(current.files) ? current : createSharedSource(key)
      if (disposed) {
        const tempOwner = () => {}
        entry.owners.add(tempOwner)
        return entry.loaded.finally(() => {
          releaseSharedSource(key, entry, tempOwner)
          return awaitWatching()
        })
      }
      attach(key, entry)
      return entry.loaded.finally(awaitWatching)
    },
    dispose: () => {
      disposed = true
      for (const [key, entry] of owned) releaseSharedSource(key, entry, scheduleWatch)
      owned.clear()
    },
  }
}

function isFresh(files: Map<string, TrackedFile>) {
  for (const [file, item] of files) {
    if (item.digest !== digest(file, item.directory)) return false
  }
  return true
}

function createSharedSource(key: string): SharedSource {
  const files = new Map<string, TrackedFile>()
  const owners = new Set<(file: string) => void>()
  const state: { dispose?: () => void; disposed: boolean } = { disposed: false }
  const track = (file: string, directory = false) => {
    if (files.has(file)) return
    files.set(file, { digest: digest(file, directory), directory })
    for (const owner of owners) owner(file)
  }
  track(fileURLToPath(key))
  // Cache the attempt before evaluating it: unchanged failing modules must
  // not repeat import-time effects on every filesystem notification.
  const loaded = (async () => {
    const { prepareSource } = await import("#plugin-source")
    const prepared: { version: string; load: () => Promise<unknown>; dispose?: () => void } = await prepareSource(
      key,
      track,
    )
    if (state.disposed) {
      prepared.dispose?.()
    }
    if (!state.disposed) {
      state.dispose = prepared.dispose
    }
    const module = await prepared.load()
    return { version: prepared.version, module }
  })()
  void loaded.catch(() => {})
  const entry: SharedSource = { loaded, files, owners, state }
  shared.set(key, entry)
  return entry
}

function releaseSharedSource(key: string, entry: SharedSource, owner: (file: string) => void) {
  entry.owners.delete(owner)
  if (entry.owners.size > 0) return
  if (shared.get(key) === entry) shared.delete(key)
  if (entry.state.disposed) return
  entry.state.disposed = true
  entry.state.dispose?.()
  entry.state.dispose = undefined
}

function digest(file: string, directory: boolean) {
  try {
    return Hash.sha256(directory ? JSON.stringify(readdirSync(file).sort()) : readFileSync(file))
  } catch {
    return "missing"
  }
}

export function localSource(spec: string, directory: string) {
  if (spec.startsWith("file://")) return new URL(spec)
  if (spec.startsWith("./") || spec.startsWith("../") || path.isAbsolute(spec))
    return pathToFileURL(path.resolve(directory, spec))
  return undefined
}
