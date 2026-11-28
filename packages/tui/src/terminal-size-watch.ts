import { RendererControlState, type CliRenderer } from "@opentui/core"

type TtyStream = NodeJS.WriteStream & {
  getWindowSize?: () => number[]
  _refreshSize?: () => void
}

function readSize(): { cols: number; rows: number } | null {
  const stream = process.stdout as TtyStream
  if (!stream.isTTY) return null
  // Node refreshes columns/rows only from its own SIGWINCH handler and Bun has the
  // same cache, so ask the kernel. _refreshSize is Bun's; getWindowSize is ioctl-backed.
  stream._refreshSize?.()
  const size = typeof stream.getWindowSize === "function" ? stream.getWindowSize() : undefined
  const cols = size?.[0] || stream.columns
  const rows = size?.[1] || stream.rows
  if (!cols || !rows) return null
  return { cols, rows }
}

/**
 * Re-apply the terminal size when it changes behind SIGWINCH's back.
 *
 * The kernel sends SIGWINCH to the foreground process group of the controlling
 * terminal. A launcher that starts the process in its own session (setsid) — a
 * chroot/container wrapper, a supervisor, `setsid` itself — leaves the pty on
 * fd 0/1/2 while the process owns no terminal (`tty_nr=0`, `tpgid=-1`). The
 * signal then goes to another process and the TUI never re-lays out: on
 * Android/Termux, hiding the soft keyboard grows the pty from 48 to 78 rows
 * and the frame stays at 48 until the TUI restarts.
 *
 * A couple of ioctls per interval, no forks, idempotent: resize() is only
 * called when the kernel size differs from the geometry already laid out.
 */
export function watchTerminalSize(renderer: CliRenderer, intervalMs = 1000) {
  const timer = setInterval(() => {
    if (renderer.isDestroyed || renderer.controlState === RendererControlState.EXPLICIT_SUSPENDED) return
    const size = readSize()
    if (!size) return
    // terminalWidth/Height is the terminal; width/height is the drawn surface
    // (in split-footer mode height is the footer), so compare against the terminal.
    if (size.cols === renderer.terminalWidth && size.rows === renderer.terminalHeight) return
    renderer.resize(size.cols, size.rows)
  }, intervalMs)
  return () => clearInterval(timer)
}
