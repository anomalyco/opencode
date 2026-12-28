import os from "os"
import path from "path"

const home = os.homedir()

export function isHome(directory: string) {
  return path.resolve(directory) === path.resolve(home)
}

/**
 * True when `directory` is the home folder, an ancestor of it, or the
 * filesystem root. A worktree rooted there holds the whole home tree, so
 * indexing it would index home too.
 */
export function containsHome(directory: string) {
  const relative = path.relative(path.resolve(directory), path.resolve(home))
  return relative === "" || (!relative.startsWith("..") && !path.isAbsolute(relative))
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

// Home folders whose contents are rarely worth listing and can hold most of the
// inodes on the disk. Matches the macOS list for the user-facing folders, then
// adds the Linux cache directories.
const LINUX_HOME = [
  "Applications",
  "Desktop",
  "Documents",
  "Downloads",
  "Music",
  "Movies",
  "Pictures",
  "Public",
  "Videos",
  ".cache",
  ".cargo",
  ".config",
  ".docker",
  ".gradle",
  ".local",
  ".m2",
  ".mozilla",
  ".npm",
  ".nvm",
  ".rustup",
  ".var",
  ".vscode-server",
  "go",
  "node_modules",
  "snap",
]

/** Directory basenames to skip when scanning the home directory. */
export function names(): ReadonlySet<string> {
  if (process.platform === "darwin") return new Set(DARWIN_HOME)
  if (process.platform === "win32") return new Set(WIN32_HOME)
  return new Set(LINUX_HOME)
}

export * as Protected from "./protected.js"
