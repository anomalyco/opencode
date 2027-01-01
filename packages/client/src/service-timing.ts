import { shutdownDeadline, shutdownLogFlush } from "./service.js"

export type EnsureTiming = {
  readonly pollInterval: number
  readonly requestTimeout: number
  readonly spawnDelay: number
  readonly maxSpawnDelay: number
  readonly promiseTimeout: number
  readonly stopPollInterval: number
  readonly stopPollAttempts: number
  readonly unresponsiveAttempts: number
  readonly finalProbeTimeout: number
}

const timings = new WeakMap<object, EnsureTiming>()
const stopPollInterval = 50

// A freshly spawned service registers in ~250 ms, so the poll cadence is a large share of the
// time a client waits for it. Probes are sequential, so the wait between them only matters while
// the connection is refused; both variants give up after promiseTimeout of wall-clock time.
export const defaultEnsureTiming: EnsureTiming = {
  pollInterval: 25,
  requestTimeout: 2_000,
  spawnDelay: 5_000,
  maxSpawnDelay: 30_000,
  promiseTimeout: 120_000,
  stopPollInterval,
  // Give a stopping service its whole shutdown deadline before SIGKILL cuts its teardown short.
  stopPollAttempts: Math.ceil((shutdownDeadline + shutdownLogFlush) / stopPollInterval),
  // A stalled service can miss probes while it boots a Location for 11-15 s. Refused connections
  // fail immediately, so this grace window only delays replacing a live but unresponsive owner.
  unresponsiveAttempts: 9,
  // Give the final health probe a little extra headroom so a recovering owner is reused, not killed.
  finalProbeTimeout: 3_000,
}

export function ensureTiming(options: object) {
  return timings.get(options) ?? defaultEnsureTiming
}

// Keep test timing out of the public lifecycle option types.
export function withEnsureTiming<A extends object>(options: A, overrides: Partial<EnsureTiming>): A {
  timings.set(options, { ...defaultEnsureTiming, ...overrides })
  return options
}
