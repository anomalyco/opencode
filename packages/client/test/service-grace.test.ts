import { NodeFileSystem } from "@effect/platform-node"
import { expect, test } from "bun:test"
import { Effect } from "effect"
import { writeFile } from "node:fs/promises"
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

  test(`${client.name} replaces without a handoff or failure sidecar when an unresponsive service misses its prepare window`, async () => {
    await using fixture = await serviceFixture()
    const registration = fixture.registration
    const existing = fixture.spawn("handoff-timeout")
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
    for (const pid of await fixture.starts()) fixture.track(pid)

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
    expect(await Bun.file(registration + `.handoff-${replacement.pid}`).text()).toBe("null")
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

test("tryPrepare preserves a valid ticket and ignores an expired ticket on failure", async () => {
  await using fixture = await serviceFixture()
  const registration = fixture.registration
  const sidecar = registration + ".pty-handoff"
  let requests = 0
  let publishOnRequest: unknown
  const server = Bun.serve({
    port: 0,
    async fetch() {
      requests += 1
      if (publishOnRequest !== undefined) await writeFile(sidecar, JSON.stringify(publishOnRequest))
      return new Response(null, { status: 500 })
    },
  })
  const info: Info = { id: "owner", version: "test", url: server.url.toString(), pid: process.pid }
  const ticket = (expiresAt: number) => ({
    source: { id: info.id, pid: info.pid, url: info.url },
    handoff: {
      directory: registration + ".daemon",
      instanceID: "inst",
      ticket: "ticket",
      expiresAt,
    },
    expiresAt,
  })
  try {
    await writeFile(registration, JSON.stringify(info))
    await writeFile(sidecar, JSON.stringify(ticket(Date.now() - 1_000)))
    expect(await PtyHandoff.tryPrepare(registration, info, 100)).toBe(false)
    expect((await PtyHandoff.environment(registration)).OPENCODE_PTY_HANDOFF).toBeUndefined()

    const fresh = ticket(Date.now() + 30_000)
    publishOnRequest = fresh
    expect(await PtyHandoff.tryPrepare(registration, info, 100)).toBe(true)
    expect(await Bun.file(sidecar).json()).toEqual(fresh)

    const before = requests
    expect(await PtyHandoff.tryPrepare(registration, info, 100)).toBe(true)
    expect(requests).toBe(before)
    expect(await Bun.file(sidecar).json()).toEqual(fresh)
    expect((await PtyHandoff.environment(registration)).OPENCODE_PTY_HANDOFF).toBe(JSON.stringify(fresh.handoff))
  } finally {
    server.stop(true)
  }
})
