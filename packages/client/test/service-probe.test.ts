import { afterEach, expect, test } from "bun:test"
import { mkdtemp, rm } from "node:fs/promises"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { PtyHandoff } from "../src/pty-handoff"
import { localUrl, probeResult } from "../src/service-probe"

const ENV_KEYS = ["http_proxy", "HTTP_PROXY", "no_proxy", "NO_PROXY"] as const
const saved = Object.fromEntries(ENV_KEYS.map((key) => [key, process.env[key]]))

afterEach(() => {
  ENV_KEYS.forEach((key) => {
    const value = saved[key]
    if (value === undefined) {
      delete process.env[key]
      return
    }
    process.env[key] = value
  })
})

function setProxy(proxyUrl: string) {
  process.env["http_proxy"] = proxyUrl
  process.env["HTTP_PROXY"] = proxyUrl
  // Bun matches bracketed IPv6 hostnames (`[::1]`) literally against no_proxy.
  const loopback = "127.0.0.1,localhost,::1,[::1]"
  process.env["no_proxy"] = loopback
  process.env["NO_PROXY"] = loopback
}

test.each([
  ["http://0.0.0.0:49374", "http://127.0.0.1:49374"],
  ["http://0.0.0.0:49374/", "http://127.0.0.1:49374/"],
  ["http://0.0.0.0:49374/base", "http://127.0.0.1:49374/base"],
  ["http://[::]:49374", "http://[::1]:49374"],
  ["http://[0:0:0:0:0:0:0:0]:49374", "http://[::1]:49374"],
  ["http://127.0.0.1:49374", "http://127.0.0.1:49374"],
  ["http://[::1]:49374", "http://[::1]:49374"],
  ["http://192.168.1.5:49374", "http://192.168.1.5:49374"],
  ["not-a-url", "not-a-url"],
])("localUrl(%s) -> %s", (input, expected) => {
  expect(localUrl(input)).toBe(expected)
})

test("probes a 0.0.0.0 registration over loopback when an HTTP proxy is set", async () => {
  const proxyHits: string[] = []
  using proxy = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    fetch(request) {
      proxyHits.push(request.url)
      return new Response("bad gateway", { status: 502 })
    },
  })
  using server = Bun.serve({
    hostname: "0.0.0.0",
    port: 0,
    fetch(request) {
      if (new URL(request.url).pathname !== "/api/info") return new Response(null, { status: 404 })
      return Response.json({ version: "test", pid: process.pid })
    },
  })

  setProxy(`http://127.0.0.1:${proxy.port}`)
  const info = { id: "srv-v4", version: "test", url: `http://0.0.0.0:${server.port}`, pid: process.pid }
  const result = await probeResult(info)

  expect(proxyHits).toEqual([])
  expect(result.timedOut).toBe(false)
  expect(result.service?.state).toBe("ready")
  expect(result.service?.endpoint.url).toBe(`http://127.0.0.1:${server.port}`)
  expect(result.service?.info.url).toBe(info.url)
})

test("probes a [::] registration over IPv6 loopback when an HTTP proxy is set", async () => {
  const proxyHits: string[] = []
  using proxy = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    fetch(request) {
      proxyHits.push(request.url)
      return new Response("bad gateway", { status: 502 })
    },
  })
  using server = Bun.serve({
    hostname: "::",
    port: 0,
    fetch(request) {
      if (new URL(request.url).pathname !== "/api/info") return new Response(null, { status: 404 })
      return Response.json({ version: "test", pid: process.pid })
    },
  })

  setProxy(`http://127.0.0.1:${proxy.port}`)
  const info = { id: "srv-v6", version: "test", url: `http://[::]:${server.port}`, pid: process.pid }
  const result = await probeResult(info)

  expect(proxyHits).toEqual([])
  expect(result.timedOut).toBe(false)
  expect(result.service?.state).toBe("ready")
  expect(result.service?.endpoint.url).toBe(`http://[::1]:${server.port}`)
  expect(result.service?.info.url).toBe(info.url)
})

test("prepares persistent PTY handoff over loopback for a wildcard registration while preserving source URL", async () => {
  const proxyHits: string[] = []
  using proxy = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    fetch(request) {
      proxyHits.push(request.url)
      return new Response("bad gateway", { status: 502 })
    },
  })
  const handoff = {
    directory: "/tmp/opencode-pty-handoff",
    instanceID: "inst-1",
    ticket: "ticket-1",
    expiresAt: Date.now() + 30_000,
  }
  using server = Bun.serve({
    hostname: "0.0.0.0",
    port: 0,
    fetch(request) {
      if (new URL(request.url).pathname === "/api/experimental/persistent-pty/handoff")
        return Response.json({ handoff })
      return new Response(null, { status: 404 })
    },
  })

  const dir = await mkdtemp(join(tmpdir(), "opencode-probe-"))
  const file = join(dir, "service.json")
  setProxy(`http://127.0.0.1:${proxy.port}`)

  const info = { id: "srv-handoff", version: "test", url: `http://0.0.0.0:${server.port}`, pid: process.pid }
  const sidecar = await PtyHandoff.prepare(file, info, 2_000)
    .then(() => Bun.file(file + ".pty-handoff").json())
    .finally(() => rm(dir, { recursive: true, force: true }))

  expect(proxyHits).toEqual([])
  expect(sidecar.handoff).toEqual(handoff)
  expect(sidecar.source.url).toBe(info.url)
})
