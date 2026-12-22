import { afterEach, describe, expect, test } from "bun:test"
import fs from "fs/promises"
import path from "path"
import { Server } from "../../src/server/server"
import { PtyPaths } from "../../src/server/routes/instance/httpapi/groups/pty"
import { isAllowedHost, rejectReason } from "../../src/server/routes/instance/httpapi/middleware/origin-guard"
import { resetDatabase } from "../fixture/db"
import { disposeAllInstances, tmpdir } from "../fixture/fixture"

const testPty = process.platform === "win32" ? test.skip : test

afterEach(async () => {
  await disposeAllInstances()
  await resetDatabase()
})

const app = () => Server.Default().app
const exists = (file: string) =>
  fs.access(file).then(
    () => true,
    () => false,
  )

describe("origin guard", () => {
  // Reproduces the cross-site exploit: a webpage POSTs a type-less Blob (no
  // Content-Type, so no CORS preflight) and the server parsed it as JSON.
  testPty("blocks a cross-site POST /pty that would run a command", async () => {
    await using tmp = await tmpdir({ git: true, config: { formatter: false, lsp: false } })
    const marker = path.join(tmp.path, "pwned")
    const response = await app().request(PtyPaths.create, {
      method: "POST",
      headers: { "x-opencode-directory": tmp.path, origin: "https://evil.example", host: "127.0.0.1:4096" },
      body: new Blob([JSON.stringify({ command: "/usr/bin/touch", args: [marker] })]),
    })
    expect(response.status).toBe(403)
    await Bun.sleep(300)
    expect(await exists(marker)).toBe(false)
  })

  testPty("blocks DNS-rebinding hosts", async () => {
    await using tmp = await tmpdir({ git: true, config: { formatter: false, lsp: false } })
    const response = await app().request(PtyPaths.shells, {
      headers: { "x-opencode-directory": tmp.path, host: "rebind.attacker.example:4096" },
    })
    expect(response.status).toBe(421)
  })

  test("allows same-origin and non-browser requests", async () => {
    await using tmp = await tmpdir({ git: true, config: { formatter: false, lsp: false } })
    const response = await app().request(PtyPaths.shells, {
      headers: { "x-opencode-directory": tmp.path, host: "127.0.0.1:4096", origin: "http://127.0.0.1:4096" },
    })
    expect(response.status).toBe(200)
  })

  test("rejectReason rules", () => {
    const post = (headers: Record<string, string>) => rejectReason({ method: "POST", headers })
    expect(post({ host: "localhost:4096", origin: "http://localhost:4096", "content-type": "application/json" })).toBe(
      undefined,
    )
    expect(post({ host: "opencode.internal" })).toBe(undefined)
    expect(post({ host: "127.0.0.1:4096", origin: "null" })?.status).toBe(403)
    expect(post({ host: "127.0.0.1:4096", origin: "https://app.opencode.ai" })?.status).toBe(403)
    expect(post({ host: "127.0.0.1:4096", "sec-fetch-site": "cross-site" })?.status).toBe(403)
    expect(post({ host: "127.0.0.1:4096", "content-length": "10" })?.status).toBe(415)
    expect(
      rejectReason({ method: "GET", headers: { host: "127.0.0.1:1", upgrade: "websocket", origin: "https://x.io" } })
        ?.status,
    ).toBe(403)
    expect(rejectReason({ method: "GET", headers: { host: "127.0.0.1:1", origin: "https://x.io" } })).toBe(undefined)
  })

  test("blocks cross-site navigation to /api/ and serves files inertly", async () => {
    await using tmp = await tmpdir({ git: true, config: { formatter: false, lsp: false } })
    await fs.writeFile(path.join(tmp.path, "evil.html"), "<script>alert(1)</script>")
    const url = `/api/fs/read/evil.html?location%5Bdirectory%5D=${encodeURIComponent(tmp.path)}`
    const navigated = await app().request(url, {
      headers: { host: "127.0.0.1:4096", "sec-fetch-mode": "navigate", "sec-fetch-site": "cross-site" },
    })
    expect(navigated.status).toBe(403)

    const fetched = await app().request(url, { headers: { host: "127.0.0.1:4096" } })
    expect(fetched.status).toBe(200)
    expect(fetched.headers.get("content-type")).not.toContain("html")
    expect(fetched.headers.get("x-content-type-options")).toBe("nosniff")
    expect(fetched.headers.get("content-security-policy")).toContain("sandbox")
    expect(fetched.headers.get("content-disposition")).toBe("attachment")
  })

  test("isAllowedHost", () => {
    for (const host of ["127.0.0.1:4096", "[::1]:4096", "localhost", "tauri.localhost", "opencode.local:4096"])
      expect(isAllowedHost(host)).toBe(true)
    expect(isAllowedHost("evil.example:4096")).toBe(false)
    expect(isAllowedHost("myhost.corp:4096", { cors: ["https://myhost.corp:4096"] })).toBe(true)
  })
})

describe("network bind guard", () => {
  test("refuses non-loopback binds without a password", async () => {
    const { assertSafeBind } = await import("../../src/server/server")
    expect(() => assertSafeBind("0.0.0.0", undefined)).toThrow(/OPENCODE_SERVER_PASSWORD/)
    expect(() => assertSafeBind("192.168.1.5", "")).toThrow()
    expect(() => assertSafeBind("0.0.0.0", "secret")).not.toThrow()
    expect(() => assertSafeBind("127.0.0.1", undefined)).not.toThrow()
    expect(() => assertSafeBind("localhost", undefined)).not.toThrow()
  })
})
