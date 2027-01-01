import { afterEach, expect, jest, setSystemTime, test } from "bun:test"
import {
  contenderFinished,
  contenderPool,
  type ServiceContender,
  spawnServiceContender,
} from "../src/service-contender"
import { defaultEnsureTiming } from "../src/service-timing"

const start = Date.UTC(2026, 0, 1)
const spawned: ServiceContender[] = []
afterEach(() => {
  jest.useRealTimers()
  setSystemTime()
  spawned.splice(0).forEach((contender) => {
    contender.release()
    contender.child.kill("SIGKILL")
  })
})

test("remembers the first startup failure and reports it once no attempt is left", async () => {
  const pool = contenderPool({ ...defaultEnsureTiming, spawnDelay: 0 })
  const survivor = running()
  const failed = failing("first failure")
  pool.add(survivor)
  pool.add(failed)
  await finished(failed)

  expect(pool.reap()).toBeUndefined()
  expect(pool.failure()?.message).toContain("first failure")
  expect(pool.shouldRecruit(false)).toBe(false)

  survivor.child.kill("SIGKILL")
  await finished(survivor)
  expect(pool.reap()?.message).toContain("first failure")
})

test("reports a startup failure while a descendant keeps stderr open", async () => {
  // stderr never closes, so the contender counts as finished a drain delay after exit; fake timers run that delay.
  jest.useFakeTimers()
  const pool = contenderPool({ ...defaultEnsureTiming, spawnDelay: 0 })
  const failed = spawn(
    `const descendant = require("node:child_process").spawn(process.execPath, ["-e", "setTimeout(() => {}, 60_000)"], { stdio: ["ignore", "ignore", "inherit"] })
    console.error("descendant " + descendant.pid)
    console.error("storage initialization denied")
    process.exit(17)`,
  )
  pool.add(failed)
  await Promise.all([
    new Promise((resolve) => failed.child.once("exit", resolve)),
    new Promise<void>((resolve) => {
      const read = () => {
        if (!failed.stderr().includes("storage initialization denied")) return
        failed.child.stderr?.off("data", read)
        resolve()
      }
      failed.child.stderr?.on("data", read)
    }),
  ])
  // On Windows the descendant doesn't keep the inherited stderr handle open, so the attempt finishes at exit.
  if (process.platform !== "win32") expect(contenderFinished(failed)).toBe(false)
  jest.runOnlyPendingTimers()
  expect(contenderFinished(failed)).toBe(true)
  const descendant = Number(failed.stderr().match(/descendant (\d+)/)?.[1])
  try {
    const error = pool.reap()
    expect(error?.message).toContain("Server process exited with code 17")
    expect(error?.message).toContain("storage initialization denied")
  } finally {
    if (descendant) {
      try {
        process.kill(descendant, "SIGKILL")
      } catch {
        // Already exited before cleanup.
      }
    }
  }
})

test("evicting a replaced owner forgets its failure and restarts the spawn clock", async () => {
  const pool = contenderPool({ ...defaultEnsureTiming, spawnDelay: 60_000 })
  const owner = running()
  const failed = failing("old failure")
  pool.add(owner)
  pool.add(failed)
  await finished(failed)
  expect(pool.reap()).toBeUndefined()
  expect(pool.failure()).toBeDefined()

  pool.evict(owner.child.pid!)

  expect(pool.failure()).toBeUndefined()
  expect(pool.reap()).toBeUndefined()
  expect(pool.shouldRecruit(false)).toBe(true)
  expect(owner.child.exitCode).toBeNull()
})

test("stopOthers terminates and drops pre-handoff contenders without failing the pool", async () => {
  const pool = contenderPool({ ...defaultEnsureTiming, spawnDelay: 0 })
  const owner = running()
  const stale =
    process.platform === "win32"
      ? running()
      : spawn(`process.on("SIGTERM", () => {}); console.error("ready"); setTimeout(() => {}, 60_000)`)
  if (process.platform !== "win32") {
    await new Promise<void>((resolve) => {
      const read = () => {
        if (!stale.stderr().includes("ready")) return
        stale.child.stderr?.off("data", read)
        resolve()
      }
      stale.child.stderr?.on("data", read)
      read()
    })
  }
  pool.add(owner)
  pool.add(stale)
  expect(pool.shouldRecruit(false)).toBe(false)

  await pool.stopOthers(owner.child.pid!)

  expect(stale.child.exitCode !== null || stale.child.signalCode !== null).toBe(true)
  expect(pool.reap()).toBeUndefined()
  expect(pool.failure()).toBeUndefined()
  expect(owner.child.exitCode).toBeNull()
  expect(pool.shouldRecruit(false)).toBe(true)
})

test("an unanswered registration gets one spawn delay before an attempt competes", () => {
  const timing = { ...defaultEnsureTiming, spawnDelay: 60_000 }
  expect(contenderPool(timing).shouldRecruit(false)).toBe(true)

  const registered = contenderPool(timing)
  expect(registered.shouldRecruit(true)).toBe(false)
  registered.recruitNow()
  expect(registered.shouldRecruit(true)).toBe(true)
})

test("keeps at most two attempts alive", async () => {
  const pool = contenderPool({ ...defaultEnsureTiming, spawnDelay: 0 })
  const exiting = clean()
  pool.add(running())
  pool.add(exiting)
  expect(pool.shouldRecruit(false)).toBe(false)

  await finished(exiting)
  expect(pool.reap()).toBeUndefined()
  expect(pool.shouldRecruit(false)).toBe(true)
})

test("clean exits back off up to the maximum spawn delay", async () => {
  const pool = contenderPool({ ...defaultEnsureTiming, spawnDelay: 200, maxSpawnDelay: 300 })
  const exiting = clean()
  setSystemTime(start)
  pool.add(exiting)
  await finished(exiting)
  expect(pool.reap()).toBeUndefined()

  // The base delay (200 ms) has passed, but the backed-off delay (300 ms) has not.
  setSystemTime(start + 299)
  expect(pool.shouldRecruit(false)).toBe(false)
  // Doubling would give 400 ms; the cap allows an attempt at 300 ms.
  setSystemTime(start + 300)
  expect(pool.shouldRecruit(false)).toBe(true)
})

test("an answering service resets the backoff to the base spawn delay", async () => {
  const pool = contenderPool({ ...defaultEnsureTiming, spawnDelay: 200, maxSpawnDelay: 1_000 })
  const exiting = clean()
  setSystemTime(start)
  pool.add(exiting)
  await finished(exiting)
  expect(pool.reap()).toBeUndefined()

  pool.serviceAnswered()
  // Backed off, the next attempt would wait 400 ms; after the reset it waits the base 200 ms.
  setSystemTime(start + 199)
  expect(pool.shouldRecruit(false)).toBe(false)
  setSystemTime(start + 200)
  expect(pool.shouldRecruit(false)).toBe(true)
})

function spawn(code: string) {
  const contender = spawnServiceContender(process.execPath, ["-e", code])
  spawned.push(contender)
  return contender
}

function running() {
  return spawn("setTimeout(() => {}, 60_000)")
}

function failing(message: string) {
  return spawn(`console.error(${JSON.stringify(message)}); process.exit(1)`)
}

function clean() {
  return spawn("process.exit(0)")
}

// The contender marks itself finished from its own "close" listener, which runs before this one.
async function finished(contender: ServiceContender) {
  if (contenderFinished(contender)) return
  await new Promise((resolve) => contender.child.once("close", resolve))
}
