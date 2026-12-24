import { expect, test } from "bun:test"
import { mkdtemp, rm, writeFile } from "node:fs/promises"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { PtyHandoff } from "../src/pty-handoff"
import { decide, localURL, probeResult, type LocalService } from "../src/service-probe"

const protocolError =
  "Background service uses an incompatible health protocol. Update this client or explicitly restart the service."

function service(input: Pick<LocalService, "state" | "compatible" | "version">) {
  return {
    info: { url: "http://127.0.0.1:4096", pid: 4242, version: input.version },
    endpoint: { url: "http://127.0.0.1:4096" },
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

test("localURL rewrites wildcard bind hosts to loopback", () => {
  expect(localURL("http://0.0.0.0:4096")).toBe("http://127.0.0.1:4096")
  expect(localURL("http://0.0.0.0:4096/")).toBe("http://127.0.0.1:4096/")
  expect(localURL("http://0.0.0.0:4096/prefix")).toBe("http://127.0.0.1:4096/prefix")
  expect(localURL("http://[::]:4096")).toBe("http://[::1]:4096")
  expect(localURL("http://[0:0:0:0:0:0:0:0]:4096")).toBe("http://[::1]:4096")
  expect(localURL("http://127.0.0.1:4096")).toBe("http://127.0.0.1:4096")
  expect(localURL("http://[::1]:4096")).toBe("http://[::1]:4096")
  expect(localURL("http://localhost:4096")).toBe("http://localhost:4096")
  expect(localURL("http://192.168.1.5:4096")).toBe("http://192.168.1.5:4096")
  expect(localURL("not a url")).toBe("not a url")
})

test("probeResult dials loopback for a wildcard registration while keeping raw info.url", async () => {
  const hosts: string[] = []
  using server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    fetch(request) {
      hosts.push(request.headers.get("host") ?? "")
      return Response.json({ version: "2.0.0", pid: 7 })
    },
  })
  const raw = `http://0.0.0.0:${server.port}`
  const result = await probeResult({ url: raw, pid: 7, version: "2.0.0" })
  expect(hosts).toEqual([`127.0.0.1:${server.port}`])
  expect(result.service?.endpoint.url).toBe(`http://127.0.0.1:${server.port}`)
  expect(result.service?.info.url).toBe(raw)
})

test("PtyHandoff.prepare dials loopback for a wildcard registration while keeping raw source.url", async () => {
  const hosts: string[] = []
  const expiresAt = Date.now() + 60_000
  using server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    fetch(request) {
      hosts.push(request.headers.get("host") ?? "")
      return Response.json({ handoff: { directory: "/d", instanceID: "i", ticket: "t", expiresAt } })
    },
  })
  const root = await mkdtemp(join(tmpdir(), "opencode-pty-handoff-wildcard-"))
  const file = join(root, "service.json")
  const info = { id: "a", version: "test", url: `http://0.0.0.0:${server.port}`, pid: 9, password: "private" }
  try {
    await writeFile(file, JSON.stringify(info))
    await PtyHandoff.prepare(file, info, 1_000)
    expect(hosts).toEqual([`127.0.0.1:${server.port}`])
    expect((await Bun.file(file + ".pty-handoff").json()).source.url).toBe(info.url)
    const env = await PtyHandoff.environment(file)
    expect(env.OPENCODE_PTY_HANDOFF).toBeDefined()
  } finally {
    await rm(root, { recursive: true, force: true })
  }
})
