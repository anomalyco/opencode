// Whether this process has started shutting down for good. Stored on globalThis so every bundle or
// module instance in the process (CLI and TUI) sees the same flag.
const key = Symbol.for("opencode.processExiting")
const store = globalThis as typeof globalThis & { [key]?: boolean }

/** Record that the process is exiting; it will end with process.exit once teardown finishes. */
export function markProcessExiting() {
  store[key] = true
}

export function isProcessExiting() {
  return store[key] === true
}
