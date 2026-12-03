export * as HiveTouch from "./touch.js"

/**
 * Files that ACP harnesses read or changed on behalf of an opencode session. ACP agents run their own tools, so
 * opencode's tool hooks never see these; the ACP provider records them here and the memory plugin listens.
 */
type Listener = (sessionID: string, paths: ReadonlyArray<string>) => void

const listeners = new Set<Listener>()

export function record(sessionID: string, paths: ReadonlyArray<string>) {
  if (paths.length === 0) return
  listeners.forEach((listener) => listener(sessionID, paths))
}

/** Returns a function that stops listening. */
export function listen(listener: Listener) {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}
