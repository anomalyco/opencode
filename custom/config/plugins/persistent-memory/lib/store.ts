/**
 * Small synchronous JSON store helpers with atomic writes.
 * Synchronous read-modify-write keeps concurrent tool calls in one server process
 * from interleaving (the server is single threaded for JS callbacks).
 */

import * as fs from "node:fs"
import * as path from "node:path"

export function readJson<T>(file: string, fallback: () => T): T {
  try {
    const raw = fs.readFileSync(file, "utf8")
    return JSON.parse(raw) as T
  } catch (err: any) {
    if (err && err.code === "ENOENT") return fallback()
    // Corrupt file: keep a copy for the user, never crash the plugin.
    try {
      fs.copyFileSync(file, `${file}.corrupt-${Date.now()}`)
    } catch {
      /* ignore */
    }
    return fallback()
  }
}

export function writeJsonAtomic(file: string, data: unknown): void {
  fs.mkdirSync(path.dirname(file), { recursive: true })
  const tmp = `${file}.tmp-${process.pid}-${Math.random().toString(36).slice(2, 8)}`
  fs.writeFileSync(tmp, JSON.stringify(data, null, 2), "utf8")
  fs.renameSync(tmp, file)
}

export function fileExists(file: string): boolean {
  try {
    return fs.statSync(file).isFile()
  } catch {
    return false
  }
}

export function ensureDir(dir: string): void {
  fs.mkdirSync(dir, { recursive: true })
}

/** Recursively copy a directory. `filter` receives absolute source path + entry name. */
export function copyDir(
  src: string,
  dest: string,
  filter: (srcPath: string, name: string, isDir: boolean) => boolean = () => true,
): number {
  let count = 0
  if (!fs.existsSync(src)) return 0
  fs.mkdirSync(dest, { recursive: true })
  for (const entry of fs.readdirSync(src, { withFileTypes: true })) {
    const srcPath = path.join(src, entry.name)
    if (!filter(srcPath, entry.name, entry.isDirectory())) continue
    const destPath = path.join(dest, entry.name)
    if (entry.isDirectory()) {
      count += copyDir(srcPath, destPath, filter)
    } else if (entry.isFile()) {
      fs.copyFileSync(srcPath, destPath)
      count++
    }
  }
  return count
}

export function removeDirIfExists(dir: string): void {
  try {
    fs.rmSync(dir, { recursive: true, force: true })
  } catch {
    /* ignore */
  }
}
