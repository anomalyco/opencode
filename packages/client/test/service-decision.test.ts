import { expect, test } from "bun:test"
import { decide, probeResult, type LocalService } from "../src/service-probe"

const protocolError =
  "Background service uses an incompatible health protocol. Update this client or explicitly restart the service."

function service(input: Pick<LocalService, "state" | "compatible" | "version"> & { bootstrap?: boolean }) {
  return {
    info: { url: "http://127.0.0.1:4096", pid: 4242, version: input.version },
    endpoint: { url: "http://127.0.0.1:4096" },
    bootstrap: true,
    ...input,
  } satisfies LocalService
}

test("a missing health endpoint fails unless the caller requires a different version", () => {
  const missing = service({ version: "2.0.0", state: "ready", compatible: false })
  expect(decide(missing, {})).toEqual({ _tag: "fail", error: new Error(protocolError) })
  expect(decide(missing, { version: "2.0.0" })).toEqual({ _tag: "fail", error: new Error(protocolError) })
  expect(decide(missing, { version: (version) => version.startsWith("2.") })).toEqual({
    _tag: "fail",
    error: new Error(protocolError),
  })
  expect(decide(missing, { version: "3.0.0" })).toEqual({ _tag: "replace", pty: "handoff" })
  expect(decide(service({ state: "ready", compatible: false }), { version: "3.0.0" })).toEqual({
    _tag: "replace",
    pty: "handoff",
  })
})

test("a compatible service is reused when ready, awaited while starting, and fails when it failed", () => {
  expect(decide(service({ version: "2.0.0", state: "ready", compatible: true }), {})).toEqual({ _tag: "reuse" })
  expect(decide(service({ version: "2.0.0", state: "waiting", compatible: true }), { version: "2.0.0" })).toEqual({
    _tag: "wait",
  })
  expect(decide(service({ version: "2.0.0", state: "failed", compatible: true }), {})).toEqual({
    _tag: "fail",
    error: new Error("Background service failed to start"),
  })
})

test("a version mismatch replaces the service, handing off terminals only when it is ready", () => {
  expect(decide(service({ version: "1.0.0", state: "ready", compatible: true }), { version: "2.0.0" })).toEqual({
    _tag: "replace",
    pty: "handoff",
  })
  expect(decide(service({ version: "1.0.0", state: "waiting", compatible: true }), { version: "2.0.0" })).toEqual({
    _tag: "replace",
    pty: "clear",
  })
  expect(decide(service({ version: "1.0.0", state: "failed", compatible: true }), { version: "2.0.0" })).toEqual({
    _tag: "replace",
    pty: "clear",
  })
})

test("a service outside the login session is replaced without handing off its terminals", () => {
  // Handing off terminals from a stale server would carry the dead Mach bootstrap
  // into the replacement, so every replacement clears them.
  for (const state of ["ready", "waiting", "failed"] as const) {
    expect(decide(service({ version: "2.0.0", state, compatible: true, bootstrap: false }), {})).toEqual({
      _tag: "replace",
      pty: "clear",
    })
  }
  expect(
    decide(service({ version: "1.0.0", state: "ready", compatible: true, bootstrap: false }), { version: "2.0.0" }),
  ).toEqual({ _tag: "replace", pty: "clear" })
  expect(decide(service({ version: "2.0.0", state: "ready", compatible: false, bootstrap: false }), {})).toEqual({
    _tag: "replace",
    pty: "clear",
  })
})

test("the health endpoint decides whether a registered service can be reused", async () => {
  const start = (body: Record<string, unknown>) => {
    const server = Bun.serve({ port: 0, fetch: () => Response.json({ version: "2.0.0", pid: process.pid, ...body }) })
    return { server, info: { url: server.url.toString(), pid: process.pid, version: "2.0.0" } }
  }
  const healthy = start({ bootstrap: true })
  const stale = start({ bootstrap: false })
  // A server that predates the field cannot report a dead bootstrap; it stays reusable.
  const legacy = start({})
  try {
    expect((await probeResult(healthy.info)).service).toMatchObject({ bootstrap: true, compatible: true })
    expect((await probeResult(legacy.info)).service).toMatchObject({ bootstrap: true, compatible: true })
    const detected = (await probeResult(stale.info)).service
    expect(detected).toMatchObject({ bootstrap: false, compatible: true })
    expect(decide(detected!, {})).toEqual({ _tag: "replace", pty: "clear" })
  } finally {
    healthy.server.stop(true)
    stale.server.stop(true)
    legacy.server.stop(true)
  }
})
