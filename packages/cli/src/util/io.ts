import { fstatSync } from "node:fs"
import { text } from "node:stream/consumers"

export async function readStdin(signal?: AbortSignal) {
  if (!signal) return text(process.stdin)
  if (signal.aborted) {
    process.stdin.destroy()
    return ""
  }
  const abort = () => {
    process.stdin.destroy()
  }
  signal.addEventListener("abort", abort, { once: true })
  return text(process.stdin)
    .catch((error) => {
      if (signal.aborted) return ""
      throw error
    })
    .finally(() => {
      signal.removeEventListener("abort", abort)
    })
}

/**
 * Reads a redirected regular file in full. Any other non-TTY stdin (pipes, FIFOs, sockets, or special
 * devices) is read in full only if data or EOF arrives within `grace` milliseconds; otherwise it is
 * closed unread so an open, silent stdin pipe from a parent process or SSH session does not hang `run`.
 */
export async function readStdinIfReady(grace: number, signal?: AbortSignal) {
  if (signal?.aborted) {
    process.stdin.destroy()
    return undefined
  }
  const ready = fstatSync(0).isFile() ? true : await waitForStdinReady(grace, signal)
  if (!ready || signal?.aborted) {
    process.stdin.destroy()
    return undefined
  }
  const value = await readStdin(signal)
  return signal?.aborted ? undefined : value
}

function waitForStdinReady(grace: number, signal?: AbortSignal) {
  if (process.stdin.readableLength > 0) return Promise.resolve(true)
  if (process.stdin.readableEnded || process.stdin.destroyed) return Promise.resolve(false)
  return new Promise<boolean>((resolve) => {
    const onReady = () => finish(true)
    const onDone = () => finish(false)
    const timer = setTimeout(onDone, grace)
    const finish = (ready: boolean) => {
      clearTimeout(timer)
      process.stdin.off("readable", onReady)
      process.stdin.off("end", onDone)
      process.stdin.off("close", onDone)
      process.stdin.off("error", onDone)
      signal?.removeEventListener("abort", onDone)
      resolve(ready)
    }
    process.stdin.once("end", onDone)
    process.stdin.once("close", onDone)
    process.stdin.once("error", onDone)
    signal?.addEventListener("abort", onDone, { once: true })
    // Attach "readable" last because registering it can kick off `_read()` synchronously.
    process.stdin.once("readable", onReady)
  })
}
