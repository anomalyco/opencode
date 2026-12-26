import { readlinkSync, realpathSync, watch, type WatchListener } from "node:fs"
import path from "node:path"

/**
 * Watch a path without letting a failed watch take down the TUI. fs.watch throws
 * synchronously when the host cannot allocate one (e.g. ENOSPC/EMFILE when the
 * inotify budget is exhausted) and emits "error" later if the watch breaks; an
 * unhandled "error" event crashes the process. Losing live-reload is recoverable,
 * so both paths close the watch and log. Honors the server's disable switch.
 */
export function safeWatch(target: string, listener: WatchListener<string>) {
  const disabled =
    process.env.OPENCODE_FILEWATCHER_DISABLE ??
    process.env.OPENCODE_DISABLE_FILEWATCHER ??
    process.env.OPENCODE_EXPERIMENTAL_DISABLE_FILEWATCHER
  if (disabled === "1" || disabled?.toLowerCase() === "true") return
  try {
    const watcher = watch(target, listener)
    watcher.on("error", (error) => {
      watcher.close()
      console.error("Watch failed, live-reload disabled", { target, error })
    })
    return watcher
  } catch (error) {
    console.error("Failed to watch path, live-reload disabled", { target, error })
    return
  }
}

/**
 * Directories to watch so edits to a file are seen even when the file is a symlink: the file's own directory, and the
 * directory its target lives in, because writes to the target land there. A dangling link still points at the
 * directory its target will come back to.
 */
export function fileWatchDirs(file: string) {
  const first = path.dirname(file)
  const dirs = [first]
  const same = (dir: string) => {
    try {
      return realpathSync(dir) === realpathSync(first)
    } catch {
      return dir === first
    }
  }
  const add = (dir: string) => {
    // Compare real paths: a config directory reached through a symlinked folder is still one directory.
    if (!same(dir)) dirs.push(dir)
  }
  try {
    add(path.dirname(realpathSync(file)))
  } catch {
    try {
      add(path.dirname(path.resolve(first, readlinkSync(file))))
    } catch {
      // Not a symlink, or the file does not exist yet: only its own directory is watched.
    }
  }
  return dirs
}

function targetName(file: string) {
  try {
    return path.basename(realpathSync(file))
  } catch {
    try {
      return path.basename(readlinkSync(file))
    } catch {
      return path.basename(file)
    }
  }
}

/**
 * Watch a file for changes, following it when it is a symlink. Whenever a watched directory reports an event the
 * target is resolved again, so a link that is created or repointed while running moves the second watcher to the new
 * target's directory. Events in the target's directory only count when they name the target file.
 */
export function watchFile(file: string, listener: () => void) {
  const watchers = new Map<string, ReturnType<typeof safeWatch>>()
  let closed = false
  let timer: ReturnType<typeof setTimeout> | undefined
  const sync = () => {
    if (closed) return
    const wanted = new Set(fileWatchDirs(file))
    for (const [dir, watcher] of watchers) {
      if (wanted.has(dir)) continue
      watcher?.close()
      watchers.delete(dir)
    }
    for (const dir of wanted) {
      if (watchers.has(dir)) continue
      watchers.set(
        dir,
        safeWatch(dir, (_event, filename) => {
          sync()
          // Replacing a link is a remove plus a create and can be reported once, before the new link exists.
          // Resolve again shortly after so the new target is still picked up.
          clearTimeout(timer)
          timer = setTimeout(sync, 100)
          timer.unref?.()
          if (dir === path.dirname(file) || filename === null || filename === targetName(file)) listener()
        }),
      )
    }
  }
  sync()
  return {
    dirs: () => [...watchers.keys()],
    close: () => {
      closed = true
      clearTimeout(timer)
      watchers.forEach((watcher) => watcher?.close())
      watchers.clear()
    },
  }
}
