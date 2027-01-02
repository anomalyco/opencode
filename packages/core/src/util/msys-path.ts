import { spawnSync } from "node:child_process"
import { existsSync } from "node:fs"
import path from "path"
import { lazy } from "./lazy.js"

const mounts = new Map<string, string>()

/**
 * Map a path from Git Bash or MSYS2, such as `/tmp/x`, to the Windows path that shell uses for it. Only the first
 * folder is looked up, because it can be a mount of its own: Git Bash mounts `/tmp` on the user's temp directory.
 */
export function msysPath(input: string) {
  if (process.platform !== "win32" || !process.env.MSYSTEM) return input
  const mount = input.match(/^\/[^\\/]+/)?.[0]
  if (!mount || mount === "/." || mount === "/..") return input
  const target = mounts.get(mount) ?? locate(mount)
  // `/Users/x` names nothing in the shell, so it keeps meaning the current drive.
  return target && existsSync(target) ? target + input.slice(mount.length) : input
}

function locate(mount: string) {
  const command = cygpath()
  if (!command) return
  const result = spawnSync(command, ["-m", mount], { encoding: "utf8", windowsHide: true, timeout: 5_000 })
  if (result.status !== 0) return
  const target = result.stdout.trim()
  mounts.set(mount, target)
  return target
}

// A bare name, or `which`, would first find a cygpath.exe in the current directory, which may be untrusted.
const cygpath = lazy(() =>
  (process.env.PATH ?? "")
    .split(path.delimiter)
    .map((dir) => dir.trim().replace(/^"(.*)"$/, "$1"))
    .filter((dir) => path.isAbsolute(dir))
    .map((dir) => path.join(dir, "cygpath.exe"))
    .find((file) => existsSync(file)),
)
