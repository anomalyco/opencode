import { NodeFileSystem } from "@effect/platform-node"
import { expect, test } from "bun:test"
import { Effect } from "effect"
import { chmod, mkdir, rename, rm, rmdir, stat, utimes, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { Service } from "../src/effect/service"
import { ensure } from "../src/promise/service"
import { PtyHandoff } from "../src/pty-handoff"
import type { EnsureOptions, Info } from "../src/service"
import { defaultEnsureTiming, type EnsureTiming } from "../src/service-timing"
import { catchesSigterm, serviceFixture, stopSignal, stoppedExitCode } from "./fixture/service-fixture"
import { accelerate } from "./fixture/service-timing"

const effect = accelerate(Service.ensure)
const clients = [
  { name: "Promise", ensure: accelerate(ensure) },
  {
    name: "Effect",
    ensure: (options: EnsureOptions, overrides?: Partial<EnsureTiming>) =>
      Effect.runPromise(effect(options, overrides).pipe(Effect.provide(NodeFileSystem.layer))),
  },
]

// Production ordering: the 9-probe grace window (720 ms) outlasts the contender spawn delay (400 ms),
// while giving the first spawned Bun contender time to register before a second is recruited.
const nineProbes: Partial<EnsureTiming> = {
  unresponsiveAttempts: 9,
  requestTimeout: 80,
  pollInterval: 5,
  spawnDelay: 400,
  handoffTimeout: 100,
}

test("tolerates a stalled service boot for the full grace window", () => {
  expect(defaultEnsureTiming.unresponsiveAttempts).toBe(9)
  expect(defaultEnsureTiming.requestTimeout).toBe(2_000)
  expect(defaultEnsureTiming.handoffTimeout).toBe(3_000)
})

for (const client of clients) {
  test(`${client.name} keeps a prepared handoff when an unresponsive service answers before eviction`, async () => {
    await using fixture = await serviceFixture()
    const registration = fixture.registration
    const existing = fixture.spawn("hanging-handoff")
    await fixture.waitForFile()

    const endpoint = await client.ensure({
      file: registration,
      version: "test",
      command: fixture.command("environment"),
    })
    const replacement = await Bun.file(registration).json()
    fixture.track(replacement.pid)
    for (const pid of await fixture.starts()) fixture.track(pid)

    expect(await existing.exited).toBe(stoppedExitCode)
    expect(await fixture.signal()).toBe(stopSignal)
    expect(await Bun.file(registration + `.handoff-${replacement.pid}`).json()).toEqual(
      await Bun.file(registration + ".prepared").json(),
    )
    expect(await Bun.file(registration + ".pty-handoff").exists()).toBe(false)
    expect(endpoint.url).toBe(replacement.url)
  })

  test(`${client.name} waits out nine unresponsive probes before spawning a contender with the handoff ticket`, async () => {
    await using fixture = await serviceFixture()
    const registration = fixture.registration
    const existing = fixture.spawn("hanging-handoff")
    await fixture.waitForFile()

    const endpoint = await client.ensure(
      {
        file: registration,
        version: "test",
        command: fixture.command("environment"),
      },
      nineProbes,
    )
    const replacement = await Bun.file(registration).json()
    fixture.track(replacement.pid)
    const starts = await fixture.starts()
    for (const pid of starts) fixture.track(pid)

    expect(await existing.exited).toBe(stoppedExitCode)
    expect(await fixture.signal()).toBe(stopSignal)
    expect((await Bun.file(registration + ".requests").text()).trim().split("\n")).toHaveLength(9)
    expect(
      await Bun.file(registration + ".sidecar-at-signal")
        .text()
        .catch(() => undefined),
    ).toBe(catchesSigterm ? "present" : undefined)
    expect(
      await Bun.file(registration + ".starts-at-signal")
        .text()
        .catch(() => undefined),
    ).toBe(catchesSigterm ? "0" : undefined)
    expect(starts).toEqual([replacement.pid])
    expect(await Bun.file(registration + `.handoff-${replacement.pid}`).json()).toEqual(
      await Bun.file(registration + ".prepared").json(),
    )
    expect(await Bun.file(registration + ".pty-handoff").exists()).toBe(false)
    expect(endpoint.url).toBe(replacement.url)
  })

  test(`${client.name} clears a stale handoff when an unresponsive service misses its prepare window`, async () => {
    await using fixture = await serviceFixture()
    const registration = fixture.registration
    const existing = fixture.spawn("handoff-timeout")
    await fixture.waitForFile()
    const original = await Bun.file(registration).json()
    await writeFile(
      registration + ".pty-handoff",
      JSON.stringify({
        source: { id: original.id, pid: original.pid, url: original.url },
        handoff: null,
        expiresAt: Date.now() - 1_000,
      }),
    )
    expect(await Bun.file(registration + ".pty-handoff").exists()).toBe(true)

    const endpoint = await client.ensure(
      {
        file: registration,
        version: "test",
        command: fixture.command("delayed", "10"),
      },
      nineProbes,
    )
    const replacement = await Bun.file(registration).json()
    fixture.track(replacement.pid)

    expect(await existing.exited).toBe(stoppedExitCode)
    expect(await fixture.signal()).toBe(stopSignal)
    expect((await Bun.file(registration + ".requests").text()).trim().split("\n")).toHaveLength(9)
    expect((await Bun.file(registration + ".pty-requests").text()).trim().split("\n")).toEqual([
      "/api/experimental/persistent-pty/handoff",
    ])
    expect(
      await Bun.file(registration + ".sidecar-at-signal")
        .text()
        .catch(() => undefined),
    ).toBe(catchesSigterm ? "absent" : undefined)
    expect(
      await Bun.file(registration + ".starts-at-signal")
        .text()
        .catch(() => undefined),
    ).toBe(catchesSigterm ? "0" : undefined)
    expect(await Bun.file(registration + ".pty-handoff").exists()).toBe(false)
    expect(endpoint.url).toBe(replacement.url)
  })

  test(`${client.name} skips the grace window and handoff when a timing-out registration PID is dead`, async () => {
    await using fixture = await serviceFixture()
    const registration = fixture.registration
    const exited = fixture.spawn("failed")
    await exited.exited
    let infoRequests = 0
    let handoffRequests = 0
    const server = Bun.serve({
      port: 0,
      fetch(request) {
        const pathname = new URL(request.url).pathname
        if (pathname === "/api/info") infoRequests += 1
        if (pathname === "/api/experimental/persistent-pty/handoff") handoffRequests += 1
        return new Promise<Response>(() => {})
      },
    })
    try {
      await writeFile(
        registration,
        JSON.stringify({ id: "dead", version: "test", url: server.url.toString(), pid: exited.pid }),
      )
      const endpoint = await client.ensure(
        {
          file: registration,
          version: "test",
          command: fixture.command("environment"),
        },
        nineProbes,
      )
      const replacement = await Bun.file(registration).json()
      fixture.track(replacement.pid)
      for (const pid of await fixture.starts()) fixture.track(pid)

      expect(infoRequests).toBeLessThan(9)
      expect(handoffRequests).toBe(0)
      expect(endpoint.url).toBe(replacement.url)
    } finally {
      server.stop(true)
    }
  })
}

test("tryPrepare and prepare preserve a ticket published concurrently under the sidecar lock", async () => {
  await using fixture = await serviceFixture()
  const registration = fixture.registration
  const sidecar = registration + ".pty-handoff"
  const lock = registration + ".pty-handoff.lock"
  let handoffSeen = Promise.withResolvers<void>()
  const server = Bun.serve({
    port: 0,
    fetch(request) {
      if (new URL(request.url).pathname === "/api/experimental/persistent-pty/handoff") handoffSeen.resolve()
      return new Response(null, { status: 500 })
    },
  })
  const info: Info = { id: "owner", version: "test", url: server.url.toString(), pid: process.pid }
  const fresh = {
    source: { id: info.id, pid: info.pid, url: info.url },
    handoff: {
      directory: registration + ".daemon",
      instanceID: "inst",
      ticket: "fresh-ticket",
      expiresAt: Date.now() + 30_000,
    },
    expiresAt: Date.now() + 30_000,
  }
  const stale = {
    source: { id: info.id, pid: info.pid, url: info.url },
    handoff: null,
    expiresAt: Date.now() - 1_000,
  }
  const holdLock = async (token: string) => {
    await mkdir(lock)
    await writeFile(join(lock, token), "")
  }
  const releaseLock = async (token: string) => {
    await rm(join(lock, token), { force: true })
    await rmdir(lock)
  }
  try {
    // While another caller holds the lock past the retry budget, tryPrepare skips unlinking.
    await writeFile(sidecar, JSON.stringify(stale))
    await holdLock("holder-1")
    expect(await PtyHandoff.tryPrepare(registration, info, 100)).toBe(false)
    expect(await Bun.file(sidecar).exists()).toBe(true)

    // When a concurrent publisher renames a fresh ticket and releases the lock, tryPrepare keeps it and returns true.
    handoffSeen = Promise.withResolvers<void>()
    const pendingRecovery = PtyHandoff.tryPrepare(registration, info, 100)
    await handoffSeen.promise
    await Bun.sleep(20)
    await writeFile(sidecar + ".tmp", JSON.stringify(fresh))
    await rename(sidecar + ".tmp", sidecar)
    await releaseLock("holder-1")
    expect(await pendingRecovery).toBe(true)
    expect(await Bun.file(sidecar).json()).toEqual(fresh)

    // A failing prepare does not overwrite a fresh ticket published while it waited for the lock.
    await writeFile(sidecar, JSON.stringify(stale))
    await holdLock("holder-2")
    handoffSeen = Promise.withResolvers<void>()
    const pendingPrepare = PtyHandoff.prepare(registration, info, 100)
    await handoffSeen.promise
    await Bun.sleep(20)
    await writeFile(sidecar + ".tmp", JSON.stringify(fresh))
    await rename(sidecar + ".tmp", sidecar)
    await releaseLock("holder-2")
    expect(await pendingPrepare).toBe(true)
    expect(await Bun.file(sidecar).json()).toEqual(fresh)

    // Reclaiming a stale token removes only that token and never steals a lock holding a fresh token.
    const oldTime = new Date(Date.now() - 10_000)
    await writeFile(sidecar, JSON.stringify(stale))
    await holdLock("fresh-token")
    await writeFile(join(lock, "stale-token"), "")
    await utimes(join(lock, "stale-token"), oldTime, oldTime)
    expect(await PtyHandoff.tryPrepare(registration, info, 100)).toBe(false)
    expect(await Bun.file(join(lock, "stale-token")).exists()).toBe(false)
    expect(await Bun.file(join(lock, "fresh-token")).exists()).toBe(true)
    expect(await Bun.file(sidecar).exists()).toBe(true)
    await releaseLock("fresh-token")

    // A lock holding only a stale token is reclaimed and the stale sidecar is cleared.
    await holdLock("only-stale")
    await utimes(join(lock, "only-stale"), oldTime, oldTime)
    expect(await PtyHandoff.tryPrepare(registration, info, 100)).toBe(false)
    expect(await Bun.file(sidecar).exists()).toBe(false)
    expect(await stat(lock).catch(() => undefined)).toBeUndefined()

    // An unreadable sidecar is neither unlinked by tryPrepare nor overwritten by a failing prepare.
    if (process.platform !== "win32" && process.getuid?.() !== 0) {
      await writeFile(sidecar, JSON.stringify(fresh))
      await chmod(sidecar, 0o000)
      try {
        expect(await PtyHandoff.tryPrepare(registration, info, 100)).toBe(false)
        expect(await PtyHandoff.prepare(registration, info, 100)).toBe(false)
      } finally {
        await chmod(sidecar, 0o600).catch(() => {})
      }
      expect(await Bun.file(sidecar).json()).toEqual(fresh)
    }

    // Missing parent directory never rejects tryPrepare.
    expect(await PtyHandoff.tryPrepare(registration + ".missing/service.json", info, 100)).toBe(false)
  } finally {
    await chmod(sidecar, 0o600).catch(() => {})
    await rm(lock, { recursive: true, force: true }).catch(() => {})
    server.stop(true)
  }
})
