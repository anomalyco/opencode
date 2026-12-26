import os from "os"
import path from "path"

const home = os.homedir()

export function isHome(directory: string) {
  return path.resolve(directory) === path.resolve(home)
}

/** Whether `directory` is home or holds it, so working that directory's tree means working home's. */
export function containsHome(directory: string) {
  const relative = path.relative(path.resolve(directory), home)
  // Windows returns an absolute path for two directories on different drives.
  if (relative === "" || path.isAbsolute(relative)) return relative === ""
  return relative !== ".." && !relative.startsWith(`..${path.sep}`)
}

const DARWIN_HOME = [
  "Music",
  "Pictures",
  "Movies",
  "Downloads",
  "Desktop",
  "Documents",
  "Public",
  "Applications",
  "Library",
]

const WIN32_HOME = ["AppData", "Downloads", "Desktop", "Documents", "Pictures", "Music", "Videos", "OneDrive"]

/** Directory basenames to skip when scanning the home directory. */
export function names(): ReadonlySet<string> {
  if (process.platform === "darwin") return new Set(DARWIN_HOME)
  if (process.platform === "win32") return new Set(WIN32_HOME)
  return new Set()
}

export * as Protected from "./protected.js"
