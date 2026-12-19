import { createRequire } from "node:module"
import { readFileSync, realpathSync } from "node:fs"
import path from "node:path"
import { fileURLToPath, pathToFileURL } from "node:url"
import { Host } from "./host.js"
import { provides } from "./runtime.js"
import { localSource } from "./source.js"
import { missingPackageTarget } from "./source.package.js"

let generation = Date.now()

const realPath = (file: string) => {
  try {
    return realpathSync(file)
  } catch {
    return file
  }
}

export async function prepareSource(entrypoint: string, track: (file: string, directory?: boolean) => void) {
  const original = new URL(entrypoint)
  const target = new URL(original)
  target.search = ""
  target.hash = ""
  // Resolve the entry from disk so a retargeted symlink loads its new target.
  const root = realPath(fileURLToPath(target))
  const entry = pathToFileURL(root)
  entry.search = original.search
  entry.hash = original.hash
  const files = new Set<string>()
  const invalidate = (file: string, search = "") => {
    delete require.cache[file + search]
    const resolved = realPath(file)
    if (resolved !== file) delete require.cache[resolved + search]
  }
  const visit = (file: string, search = "") => {
    if (file !== root && file.split(path.sep).includes("node_modules")) return
    if (search) invalidate(file, search)
    if (files.has(file)) return
    files.add(file)
    // Bun exposes ESM here too and keys the cache by resolved path. Delete known
    // keys even when absent: rejected evaluations are not enumerable, but deletion still invalidates them.
    invalidate(file)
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
      if (requested.split(path.sep).includes("node_modules")) continue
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
  visit(root)
  return { version: String(++generation), load: () => Host.load(entry.href) }
}
