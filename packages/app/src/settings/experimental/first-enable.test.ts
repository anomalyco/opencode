import { describe, expect, test } from "bun:test"
import { firstEnable, type StoreReady } from "./first-enable"

const store = () => {
  const state = { ready: false, settle: (_ok: boolean) => {} }

  const promise = new Promise<void>((resolve, reject) => {
    state.settle = (ok) => {
      state.ready = ok

      if (ok) return resolve()
      reject(new Error("load failed"))
    }
  })

  const ready: StoreReady = Object.assign(() => state.ready, { promise })

  return { ready, settle: (ok: boolean) => state.settle(ok) }
}

const setup = (stores: StoreReady[]) => {
  const log: string[] = []

  const settings = { enabled: false, seeded: false }

  const done = firstEnable({
    stores,
    enable: () => {
      log.push("enable")
      settings.enabled = true
    },
    pending: () => settings.enabled && !settings.seeded,
    migrate: () => log.push("migrate"),
    seed: () => {
      log.push("seed")
      settings.seeded = true
    },
  })

  return { done, log, settings }
}

describe("firstEnable", () => {
  test("switches on at once, and migrates and seeds only after every store has loaded", async () => {
    const tabs = store()

    const pins = store()

    const run = setup([tabs.ready, pins.ready])

    expect(run.log).toEqual(["enable"])

    tabs.settle(true)
    await Promise.resolve()

    expect(run.log).toEqual(["enable"])

    pins.settle(true)

    expect(await run.done).toBe(true)
    expect(run.log).toEqual(["enable", "migrate", "seed"])
    expect(run.settings.seeded).toBe(true)
  })

  test("stores that are already loaded migrate and seed in order", async () => {
    const loaded: StoreReady = Object.assign(() => true, { promise: undefined })

    const run = setup([loaded])

    expect(await run.done).toBe(true)
    expect(run.log).toEqual(["enable", "migrate", "seed"])
  })

  test("leaves seeded unset when a store fails to load, so the next enable tries again", async () => {
    const tabs = store()

    const run = setup([tabs.ready])

    tabs.settle(false)

    expect(await run.done).toBe(false)
    expect(run.log).toEqual(["enable"])
    expect(run.settings.seeded).toBe(false)
  })

  test("does nothing more when switched off before the stores load", async () => {
    const tabs = store()

    const run = setup([tabs.ready])

    run.settings.enabled = false
    tabs.settle(true)

    expect(await run.done).toBe(false)
    expect(run.log).toEqual(["enable"])
  })
})
