import { type EnsureTiming, withEnsureTiming } from "../../src/service-timing"

const timing: Partial<EnsureTiming> = {
  pollInterval: 20,
  requestTimeout: 100,
  spawnDelay: 200,
  maxSpawnDelay: 1_200,
  stopPollInterval: 5,
  stopPollAttempts: 30,
  unresponsiveAttempts: 3,
  finalProbeTimeout: 150,
}

export function accelerate<A extends object, B>(fn: (options?: A) => B) {
  return (options: A, overrides?: Partial<EnsureTiming>) =>
    fn(withEnsureTiming(options, overrides === undefined ? timing : { ...timing, ...overrides }))
}

export async function waitForExit(pid: number) {
  for (let attempt = 0; attempt < 600; attempt++) {
    try {
      process.kill(pid, 0)
    } catch {
      return
    }
    await Bun.sleep(5)
  }
  throw new Error(`Timed out waiting for process ${pid}`)
}
