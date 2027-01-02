import { NodeFileSystem } from "@effect/platform-node"
import { expect, test } from "bun:test"
import { Effect } from "effect"
import { writeFile } from "node:fs/promises"
import { Service } from "../src/effect/service"
import { ensure } from "../src/promise/service"
import type { EnsureOptions } from "../src/service"
import { isAlive } from "../src/service-probe"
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

// Production ordering: the 9-probe grace window (8 * 80 + 120 = 760 ms) outlasts the contender spawn
// delay (400 ms), while giving the first spawned Bun contender time to register before a second is recruited.
const nineProbes: Partial<EnsureTiming> = {
  unresponsiveAttempts: 9,
  requestTimeout: 80,
  finalProbeTimeout: 120,
  pollInterval: 5,
  spawnDelay: 400,
}

test("tolerates a stalled service boot for the full grace window", () => {
  expect(defaultEnsureTiming.unresponsiveAttempts).toBe(9)
  expect(defaultEnsureTiming.requestTimeout).toBe(2_000)
  expect(defaultEnsureTiming.finalProbeTimeout).toBe(3_000)
})

for (const client of clients) {
  test(`${client.name} reuses a stalled service that answers the longer final probe`, async () => {
    await using fixture = await serviceFixture()
    const registration = fixture.registration
    // Use a separate live child so a regression that sends SIGTERM cannot kill the test runner.
    const existing = Bun.spawn([process.execPath, "-e", "setInterval(() => {}, 60_000)"], {
      stdout: "ignore",
      stderr: "ignore",
    })
    fixture.track(existing.pid)
    let infoRequests = 0
    let handoffRequests = 0
    const server = Bun.serve({
      port: 0,
      async fetch(request) {
        const pathname = new URL(request.url).pathname
        if (pathname === "/api/experimental/persistent-pty/handoff") {
          handoffRequests += 1
          return new Response(null, { status: 500 })
        }
        if (pathname !== "/api/info") return new Response(null, { status: 404 })
        infoRequests += 1
        if (infoRequests < 9) return new Promise<Response>(() => {})
        // Answer slower than requestTimeout (50 ms) but well inside finalProbeTimeout (500 ms).
        await Bun.sleep(120)
        return Response.json({
          version: "test",
          pid: existing.pid,
          urls: [server.url.toString()],
          paths: { tmp: "/tmp/opencode" },
        })
      },
    })
    try {
      await writeFile(
        registration,
        JSON.stringify({ id: "recovering", version: "test", url: server.url.toString(), pid: existing.pid }),
      )
      // 8 * 50 = 400 ms exceeds spawnDelay (250 ms), verifying recruitment stays suppressed during the streak.
      const endpoint = await client.ensure(
        {
          file: registration,
          version: "test",
          command: fixture.command("environment"),
        },
        {
          unresponsiveAttempts: 9,
          requestTimeout: 50,
          finalProbeTimeout: 500,
          pollInterval: 5,
          spawnDelay: 250,
        },
      )
      const starts = await fixture.starts()
      for (const pid of starts) fixture.track(pid)

      expect(endpoint.url).toBe(server.url.toString())
      expect(existing.exitCode).toBeNull()
      expect(isAlive(existing.pid)).toBe(true)
      expect(starts).toEqual([])
      expect(handoffRequests).toBe(0)
      expect(infoRequests).toBe(9)
    } finally {
      server.stop(true)
      existing.kill("SIGKILL")
      await existing.exited
    }
  })

  test(`${client.name} waits out nine unresponsive probes before terminating and replacing`, async () => {
    await using fixture = await serviceFixture()
    const registration = fixture.registration
    const existing = fixture.spawn("hanging")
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
      await Bun.file(registration + ".starts-at-signal")
        .text()
        .catch(() => undefined),
    ).toBe(catchesSigterm ? "0" : undefined)
    expect(starts).toEqual([replacement.pid])
    expect(await Bun.file(registration + ".pty-handoff").exists()).toBe(false)
    expect(endpoint.url).toBe(replacement.url)
  })

  test(`${client.name} skips the grace window when a timing-out registration PID is dead`, async () => {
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
