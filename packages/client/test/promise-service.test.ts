import { expect, test } from "bun:test"
import { writeFile } from "node:fs/promises"
import { Service, type EnsureReason } from "../src/promise/service"
import {
  expectNotListening,
  serviceFixture,
  stopSignal,
} from "./fixture/service-fixture"
import { accelerate } from "./fixture/service-timing"

const ensure = accelerate(Service.ensure)
const stop = accelerate(Service.stop)
const serviceStatus = accelerate(Service.status)

test("discovers a registered service", async () => {
  await using fixture = await serviceFixture()
  const registration = fixture.registration
  fixture.spawn("graceful")
  await fixture.waitForFile()

  expect(await Service.discover({ file: registration, version: "test" })).toEqual(
    expect.objectContaining({ url: expect.stringMatching(/^http:\/\//) }),
  )
  expect(await Service.discover({ file: registration, version: "other" })).toBeUndefined()
})

test("discovers a compatible registered service", async () => {
  await using fixture = await serviceFixture()
  const registration = fixture.registration
  fixture.spawn("compatible")
  await fixture.waitForFile()

  expect(await Service.discover({ file: registration, version: "2.1.0" })).toBeUndefined()
  expect(await Service.discover({ file: registration, version: "2.1.0-next.1" })).toEqual(
    expect.objectContaining({ url: expect.stringMatching(/^http:\/\//) }),
  )
  expect(await Service.discover({ file: registration, version: (version) => version.startsWith("2.") })).toEqual(
    expect.objectContaining({ url: expect.stringMatching(/^http:\/\//) }),
  )
  expect(await Service.discover({ file: registration, version: (version) => version.startsWith("3.") })).toBeUndefined()
})

test("ensures a missing service with native promises", async () => {
  await using fixture = await serviceFixture()
  const registration = fixture.registration
  const starts: EnsureReason[] = []

  const endpoint = await ensure(
    {
      file: registration,
      version: "test",
      command: fixture.command("coordinated"),
      onStart: (reason) => starts.push(reason),
    },
    { spawnDelay: 50 },
  )
  const info = await Bun.file(registration).json()
  fixture.track(info.pid)

  expect(endpoint.url).toBe(info.url)
  expect(starts).toEqual(["missing"])
})

test("adds configured environment variables with native promises", async () => {
  await using fixture = await serviceFixture()
  const registration = fixture.registration
  const endpoint = await ensure({
    file: registration,
    version: "test",
    command: fixture.command("environment"),
    env: { OPENCODE_SERVICE_ENV_TEST: "configured" },
  })
  const info = await Bun.file(registration).json()
  fixture.track(info.pid)

  expect(endpoint.url).toBe(info.url)
  expect(await Bun.file(registration + ".environment").text()).toBe("configured")
})

test("passes the prepared handoff to the replacement server", async () => {
  await using fixture = await serviceFixture()
  const registration = fixture.registration
  fixture.spawn("handoff")
  await fixture.waitForFile()
  await ensure({
    file: registration,
    version: "test",
    command: fixture.command("environment"),
    env: { OPENCODE_PTY_HANDOFF: "must-not-inherit" },
  })
  const replacement = await Bun.file(registration).json()
  fixture.track(replacement.pid)

  expect(await Bun.file(registration + ".handoff").json()).toEqual(await Bun.file(registration + ".prepared").json())
  expect(await Bun.file(registration + ".pty-handoff").exists()).toBe(false)
})

test("reports a failed registered service", async () => {
  await using fixture = await serviceFixture()
  const registration = fixture.registration
  fixture.spawn("failed-owner")
  await fixture.waitForFile()

  await expect(ensure({ file: registration, version: "test", command: [] })).rejects.toThrow(
    "Background service failed to start",
  )
})

test("retains a contender failure until the deadline while its survivor stalls", async () => {
  await using fixture = await serviceFixture()
  const deadline = 500
  const started = Date.now()
  const pending = ensure(
    { file: fixture.registration, version: "test", command: fixture.command("controlled") },
    { spawnDelay: 50, promiseTimeout: deadline },
  ).catch((error: unknown) => error)
  const [first, second] = await fixture.waitForStarts(2)
  await fixture.release(first, "fail")
  const error = await pending

  expect(Date.now() - started).toBeGreaterThanOrEqual(deadline)
  expect(error).toBeInstanceOf(Error)
  if (!(error instanceof Error)) throw error
  expect(error.message).toContain("Server process exited with code 23")
  expect(error.message).toContain("storage initialization denied")
  expect(await fixture.starts()).toHaveLength(2)
  expect(() => process.kill(second, 0)).not.toThrow()
})

test("recovers when an unresponsive contender is evicted after a prior failure", async () => {
  await using fixture = await serviceFixture()
  const pending = ensure(
    { file: fixture.registration, version: "test", command: fixture.command("controlled") },
    { spawnDelay: 50 },
  )
  const [first, second] = await fixture.waitForStarts(2)
  await fixture.release(second, "hang")
  await fixture.waitForFile()
  await fixture.release(first, "fail")
  const [, , third] = await fixture.waitForStarts(3)
  await fixture.release(third, "ready")
  const endpoint = await pending
  fixture.track(third)

  expect((await Service.discover({ file: fixture.registration, version: "test" }))?.url).toBe(endpoint.url)
  expect((await Bun.file(fixture.registration).json()).pid).toBe(third)
})

test("reports a bounded contender stderr tail with native promises", async () => {
  await using fixture = await serviceFixture()
  const registration = fixture.registration
  const error = await Service.ensure({
    file: registration,
    version: "test",
    command: fixture.command("stderr-failed"),
  }).catch((error: unknown) => error)

  expect(error).toBeInstanceOf(Error)
  if (!(error instanceof Error)) throw error
  expect(error.message).toContain("actionable startup failure")
  expect(error.message.length).toBeLessThan(9_000)
}, 10_000)

test("status reports live states with native promises", async () => {
  await using fixture = await serviceFixture()
  const registration = fixture.registration
  const state = { mode: "ready" as "ready" | "waiting" | "failed" | "incompatible" | "hang" }
  using server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    fetch(request) {
      if (new URL(request.url).pathname !== "/api/info") return new Response(null, { status: 404 })
      if (state.mode === "incompatible") return new Response(null, { status: 404 })
      if (state.mode === "hang") return new Promise<Response>(() => {})
      const status = state.mode === "ready" ? 200 : state.mode === "waiting" ? 503 : 500
      return Response.json({ version: "test", pid: process.pid }, { status })
    },
  })
  const url = server.url.origin
  await writeFile(registration, JSON.stringify({ version: "test", url, pid: process.pid }))

  expect(await serviceStatus({ file: registration })).toMatchObject({ state: "running", endpoint: { url } })
  state.mode = "waiting"
  expect(await serviceStatus({ file: registration })).toEqual({ state: "starting", pid: process.pid })
  state.mode = "failed"
  expect(await serviceStatus({ file: registration })).toEqual({ state: "failed", pid: process.pid })
  state.mode = "incompatible"
  expect(await serviceStatus({ file: registration })).toEqual({ state: "failed", pid: process.pid })
  state.mode = "hang"
  expect(await serviceStatus({ file: registration })).toEqual({ state: "unresponsive", pid: process.pid })
  await writeFile(registration, JSON.stringify({ version: "test", url, pid: 2_147_483_647 }))
  expect(await serviceStatus({ file: registration })).toEqual({ state: "stopped" })
  await writeFile(registration, "{")
  expect(await serviceStatus({ file: registration })).toEqual({ state: "stopped" })
})

test("stops the registered service even when terminal handoff fails", async () => {
  await using fixture = await serviceFixture()
  const registration = fixture.registration
  fixture.spawn("handoff-broken")
  await fixture.waitForFile()

  await Service.stop({ file: registration, pty: "handoff" })

  expect(await fixture.signal()).toBe(stopSignal)
  expect(await Bun.file(registration).exists()).toBe(false)
  expect((await Bun.file(registration + ".pty-handoff").json()).handoff).toBeNull()
})

test("stop escalates when the registration disappears before the process exits", async () => {
  await using fixture = await serviceFixture()
  const registration = fixture.registration
  const existing = fixture.spawn("lingering", "5000")
  await fixture.waitForFile()
  const original = await Bun.file(registration).json()

  await stop({ file: registration })

  expect(await fixture.signal()).toBe(stopSignal)
  expect(() => process.kill(original.pid, 0)).toThrow()
  await expectNotListening(original.url)
  expect(await Bun.file(registration).exists()).toBe(false)
  await existing.exited
})

