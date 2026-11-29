import { describe, expect, test } from "bun:test"
import fs from "node:fs/promises"
import os from "node:os"
import path from "node:path"
import { pluginWaitDirectory } from "../src/commands/handlers/api"
import { OPENCODE_VERSION } from "../src/version"

describe("api command", () => {
  test("pluginWaitDirectory targets plugin-backed endpoints and resolves location precedence", () => {
    const fallback = "/workspace/fallback"

    expect(pluginWaitDirectory("/api/model", new Headers(), fallback)).toBe(fallback)
    expect(pluginWaitDirectory("/api/provider", new Headers(), fallback)).toBe(fallback)
    expect(pluginWaitDirectory("/api/provider/auth", new Headers(), fallback)).toBe(fallback)
    expect(pluginWaitDirectory("/api/integration", new Headers(), fallback)).toBe(fallback)
    expect(pluginWaitDirectory("/api/agent", new Headers(), fallback)).toBe(fallback)
    expect(pluginWaitDirectory("/api/command", new Headers(), fallback)).toBe(fallback)
    expect(pluginWaitDirectory("/api/skill", new Headers(), fallback)).toBe(fallback)
    expect(pluginWaitDirectory("/api/mcp", new Headers(), fallback)).toBe(fallback)

    const headersWithDir = new Headers({ "x-opencode-directory": encodeURIComponent("/workspace/from header") })
    expect(pluginWaitDirectory("/api/model", headersWithDir, fallback)).toBe("/workspace/from header")
    expect(
      pluginWaitDirectory("/api/model?location[directory]=%2Fworkspace%2Ffrom-query", headersWithDir, fallback),
    ).toBe("/workspace/from-query")

    expect(pluginWaitDirectory("/api/info", headersWithDir, fallback)).toBeUndefined()
    expect(pluginWaitDirectory("/api/plugin", headersWithDir, fallback)).toBeUndefined()
    expect(pluginWaitDirectory("/api/session", headersWithDir, fallback)).toBeUndefined()
  })

  test("waits for plugin activation before requesting plugin-backed endpoints", async () => {
    const root = await fs.mkdtemp(path.join(os.tmpdir(), "opencode-api-plugin-wait-"))
    const project = path.join(import.meta.dir, "..")
    const registration = path.join(root, "state", "opencode", "service-local.json")
    const calls: string[] = []
    let pluginPolls = 0

    const server = Bun.serve({
      port: 0,
      fetch(request) {
        const url = new URL(request.url)
        if (url.pathname === "/api/info") {
          return Response.json({
            version: OPENCODE_VERSION,
            pid: process.pid,
            urls: [],
            paths: { tmp: "/tmp/opencode" },
          })
        }
        if (url.pathname === "/api/plugin") {
          pluginPolls += 1
          calls.push(`plugin:${pluginPolls}:${url.searchParams.get("location[directory]")}`)
          const data =
            pluginPolls < 2
              ? []
              : [
                  {
                    id: "builtin",
                    source: { type: "builtin" },
                    features: { server: true },
                    state: { status: "active" },
                  },
                ]
          return Response.json({ location: { directory: project }, data })
        }
        if (url.pathname === "/api/model") {
          calls.push(`model:${pluginPolls}`)
          const data = pluginPolls >= 2 ? [{ id: "demo-model", provider: "demo" }] : []
          return Response.json({ location: { directory: project }, data })
        }
        return Response.json({ error: `unexpected path ${url.pathname}` }, { status: 404 })
      },
    })

    try {
      await fs.mkdir(path.dirname(registration), { recursive: true })
      await fs.writeFile(
        registration,
        JSON.stringify({ version: OPENCODE_VERSION, url: server.url.toString(), pid: process.pid, password: "secret" }),
      )

      const result = await cli(["api", "GET", "/api/model"], project, {
        XDG_STATE_HOME: path.join(root, "state"),
      })

      expect({ exitCode: result.exitCode, stderr: result.stderr }).toEqual({ exitCode: 0, stderr: "" })
      expect(pluginPolls).toBe(2)
      expect(calls).toEqual([`plugin:1:${project}`, `plugin:2:${project}`, "model:2"])
      expect(JSON.parse(result.stdout)).toEqual({
        location: { directory: project },
        data: [{ id: "demo-model", provider: "demo" }],
      })
    } finally {
      server.stop(true)
      await fs.rm(root, { recursive: true, force: true })
    }
  })

  test("does not poll /api/plugin for non-plugin endpoints", async () => {
    const root = await fs.mkdtemp(path.join(os.tmpdir(), "opencode-api-no-wait-"))
    const project = path.join(import.meta.dir, "..")
    const registration = path.join(root, "state", "opencode", "service-local.json")
    let pluginPolls = 0

    const server = Bun.serve({
      port: 0,
      fetch(request) {
        const url = new URL(request.url)
        if (url.pathname === "/api/info") {
          return Response.json({
            version: OPENCODE_VERSION,
            pid: process.pid,
            urls: [],
            paths: { tmp: "/tmp/opencode" },
          })
        }
        if (url.pathname === "/api/plugin") {
          pluginPolls += 1
          return Response.json({ location: { directory: project }, data: [] })
        }
        return Response.json({ error: `unexpected path ${url.pathname}` }, { status: 404 })
      },
    })

    try {
      await fs.mkdir(path.dirname(registration), { recursive: true })
      await fs.writeFile(
        registration,
        JSON.stringify({ version: OPENCODE_VERSION, url: server.url.toString(), pid: process.pid, password: "secret" }),
      )

      const result = await cli(["api", "GET", "/api/info"], project, {
        XDG_STATE_HOME: path.join(root, "state"),
      })

      expect({ exitCode: result.exitCode, stderr: result.stderr }).toEqual({ exitCode: 0, stderr: "" })
      expect(pluginPolls).toBe(0)
      expect(JSON.parse(result.stdout)).toMatchObject({ version: OPENCODE_VERSION })
    } finally {
      server.stop(true)
      await fs.rm(root, { recursive: true, force: true })
    }
  })
})

async function cli(args: string[], cwd = path.join(import.meta.dir, ".."), env?: Record<string, string>) {
  const child = Bun.spawn([process.execPath, "run", path.join(import.meta.dir, "../src/index.ts"), ...args], {
    cwd,
    env: { ...process.env, ...env },
    stdout: "pipe",
    stderr: "pipe",
  })
  const [stdout, stderr, exitCode] = await Promise.all([
    new Response(child.stdout).text(),
    new Response(child.stderr).text(),
    child.exited,
  ])
  return { stdout, stderr, exitCode }
}
