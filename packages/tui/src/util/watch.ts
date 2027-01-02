import { watch, type FSWatcher, type WatchListener } from "node:fs"
import { isProcessExiting } from "@opencode/util/process-exit"

export { markProcessExiting } from "@opencode/util/process-exit"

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
 * Close a watcher from a cleanup path. On macOS, FSWatcher.close() tears down the FSEvents stream
 * synchronously on the JS thread and can block for seconds when fseventsd is congested. The TUI's
 * cleanups run inside renderer.destroy(), before the native terminal restore is written, so a slow
 * close delays both restoring the terminal and exiting. When the process itself is exiting, skip the
 * close: the CLI ends with process.exit, and the OS and fseventsd release the handles of a dead
 * process. Cleanups that run while the process keeps running (for example a dev reload that remounts
 * the TUI) still close their watchers, so handles do not accumulate.
 */
export function closeWatchOnCleanup(watcher: FSWatcher | undefined) {
  if (!watcher) return
  if (isProcessExiting()) return
  watcher.close()
}
