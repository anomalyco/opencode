import { createRequire } from "node:module"
import { readFileSync } from "node:fs"
import path from "node:path"
import { fileURLToPath, pathToFileURL } from "node:url"
import { Host } from "./host.js"
import { provides } from "./runtime.js"
import { localSource, realSourcePath, realSourceURL } from "./source.js"
import { missingPackageTarget } from "./source.package.js"

let generation = Date.now()

export async function prepareSource(entrypoint: string, track: (file: string, directory?: boolean) => void) {
  const original = new URL(entrypoint)
  // Resolve from disk so a retargeted symlink bypasses Bun's cached symlink resolution.
  const entry = realSourceURL(original)
  const root = fileURLToPath(entry)
  const files = new Set<string>()
  const visit = (candidate: string, search = "") => {
    const file = realSourcePath(candidate)
    if (file !== root && (inNodeModules(candidate) || inNodeModules(file))) return
    if (search) {
      delete require.cache[candidate + search]
      if (file !== candidate) delete require.cache[file + search]
    }
    if (file !== candidate) {
      delete require.cache[candidate]
      track(candidate)
    }
    if (files.has(file)) return
    files.add(file)
    // Bun exposes ESM here too and keys the cache by resolved path. Delete known
    // keys even when absent: rejected evaluations are not enumerable, but deletion still invalidates them.
    delete require.cache[file]
    track(file)
    if (!/\.[cm]?[jt]sx?$/.test(file)) return
    // Scan dependencies only; the normal runtime loader still owns compilation,
    // package resolution, import attributes, and error reporting.
    const imports = (() => {
      try {
        return new Bun.Transpiler({
          loader: file.endsWith("tsx") ? "tsx" : file.endsWith("jsx") ? "jsx" : /\.[cm]?ts$/.test(file) ? "ts" : "js",
          target: "bun",
        }).scan(readFileSync(file, "utf8")).imports
      } catch {
        return []
      }
    })()
    for (const item of imports) {
      const local =
        item.path.startsWith("./") || item.path.startsWith("../")
          ? new URL(item.path, pathToFileURL(file))
          : localSource(item.path, path.dirname(file))
      if (!local) {
        if (provides(item.path)) continue
        try {
          Bun.resolveSync(item.path, path.dirname(file))
        } catch {
          const target = missingPackageTarget(item.path, file)
          if (target) track(target, true)
        }
        continue
      }
      const requested = fileURLToPath(local)
      // Resolving a workspace symlink can erase its node_modules boundary.
      if (inNodeModules(requested)) continue
      try {
        visit(
          item.kind === "require-call"
            ? createRequire(file).resolve(requested)
            : Bun.resolveSync(requested, path.dirname(file)),
          local.search,
        )
      } catch {
        // A missing local dependency may appear on the next save. Leave its
        // actual failure (or optional fallback) to the native loader.
        track(path.dirname(requested), true)
      }
    }
  }
  const requested = fileURLToPath(original)
  if (requested !== root) {
    delete require.cache[requested]
    if (original.search) delete require.cache[requested + original.search]
  }
  visit(root, original.search)
  return { version: String(++generation), load: () => Host.load(entry.href) }
}

function inNodeModules(file: string) {
  return file.split(path.sep).includes("node_modules")
}
