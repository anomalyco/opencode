import { execFile } from "node:child_process"

// On macOS a background service can outlive the GUI login session that started
// it. Its Mach bootstrap port then belongs to a session that no longer exists,
// so every process it spawns loses DNS (`getaddrinfo`), `scutil`, `getpwuid`,
// and the rest of the launchd services, while the service's own network calls
// keep working. The health endpoint reports that state so clients can replace
// the server instead of reusing it.
//
// `launchctl` reaches launchd through the same bootstrap as the shells the
// server spawns: in a live session it exits 0 (`Aqua`, `StandardIO`, `System`),
// and with a dead bootstrap it fails (`Could not print domain`). A probe costs
// one short-lived process, so the answer is cached.

const TIMEOUT_MS = 1_500
const CACHE_MS = 1_000

let cached: { readonly at: number; readonly healthy: boolean } | undefined

/** Whether this process still belongs to a live login session. */
export async function health(): Promise<boolean> {
  if (typeof process === "undefined" || process.platform !== "darwin") return true
  const now = Date.now()
  if (cached !== undefined && now - cached.at < CACHE_MS) return cached.healthy
  const healthy = await probe()
  cached = { at: Date.now(), healthy }
  return healthy
}

/**
 * Only a real non-zero exit status proves the bootstrap is dead. Spawn failures
 * and timeouts are unknown, and must never replace a server that still works.
 */
export function interpret(error: { readonly code?: number | string | null; readonly signal?: string | null } | null) {
  if (error === null) return true
  if (typeof error.code === "number") return error.code === 0
  return true
}

function probe() {
  return new Promise<boolean>((resolve) => {
    execFile("/bin/launchctl", ["managername"], { timeout: TIMEOUT_MS }, (error) => resolve(interpret(error)))
  })
}

export * as SessionBootstrap from "./session-bootstrap"
