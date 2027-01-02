import { readFileSync, readdirSync, realpathSync } from "node:fs"
import { fileURLToPath, pathToFileURL } from "node:url"
import path from "node:path"
import { Hash } from "@opencode/util/hash"

// Keep source fingerprints and import attempts together. Filesystem events
// should reload changed local graphs, not repeat unchanged evaluations.
export function createPluginSources(watch: (file: string) => Promise<void>) {
  const sources = new Map<string, Source>()
  const cleanups: Array<() => void> = []
  const watching = new Set<Promise<void>>()
  return {
    read: async (entrypoint: string) => {
      await Promise.all(watching)
      const previous = sources.get(entrypoint)
      if (previous && [...previous.files].every(([file, item]) => item.digest === digest(file, item.directory)))
        return previous.loaded

      const files: Source["files"] = new Map()
      const track = (file: string, directory = false) => {
        if (files.has(file)) return
        files.set(file, { digest: digest(file, directory), directory })
        const pending = watch(file).finally(() => watching.delete(pending))
        watching.add(pending)
        // Watch setup can be interrupted while module evaluation is still pending.
        void pending.catch(() => {})
        // Edits or atomic replacements of a symlink target emit no events in the
        // link's directory, so watch the resolved target alongside the link.
        const resolved = realSourcePath(file)
        if (resolved !== file) track(resolved, directory)
      }
      track(fileURLToPath(entrypoint))
      const { prepareSource } = await import("#plugin-source")
      const prepared: { version: string; load: () => Promise<unknown>; dispose?: () => void } = await prepareSource(
        entrypoint,
        track,
      )
      if (prepared.dispose) cleanups.push(prepared.dispose)
      // Cache the attempt before evaluating it: unchanged failing modules must
      // not repeat import-time effects on every filesystem notification.
      const loaded = prepared.load().then((module) => ({ version: prepared.version, module }))
      sources.set(entrypoint, { loaded, files })
      return loaded.finally(() => Promise.all(watching))
    },
    dispose: () => {
      for (const cleanup of cleanups.splice(0)) cleanup()
      sources.clear()
    },
  }
}

type Source = {
  loaded: Promise<{ version: string; module: unknown }>
  files: Map<string, { digest: string; directory: boolean }>
}

function digest(file: string, directory: boolean) {
  try {
    // Include the resolved path so retargeting a symlink to identical bytes
    // (for example, an entry shim with different relative helpers) still reloads.
    const target = realpathSync.native(file)
    const content = Hash.sha256(directory ? JSON.stringify(readdirSync(target).sort()) : readFileSync(target))
    return `${target}\0${content}`
  } catch {
    return "missing"
  }
}

export function realSourcePath(file: string) {
  try {
    return realpathSync.native(file)
  } catch {
    return file
  }
}

export function realSourceURL(url: URL) {
  const file = fileURLToPath(url)
  const resolved = realSourcePath(file)
  if (resolved === file) return url
  const next = pathToFileURL(resolved)
  next.search = url.search
  next.hash = url.hash
  return next
}

// `.\` and `..\` are relative only where `\` separates paths; elsewhere it is part of a name.
export function isRelativeSource(spec: string) {
  return (
    spec.startsWith("./") ||
    spec.startsWith("../") ||
    (path.sep === "\\" && (spec.startsWith(".\\") || spec.startsWith("..\\")))
  )
}

export function localSource(spec: string, directory: string) {
  if (spec.startsWith("file://")) return new URL(spec)
  if (isRelativeSource(spec) || path.isAbsolute(spec)) return pathToFileURL(path.resolve(directory, spec))
  return undefined
}
