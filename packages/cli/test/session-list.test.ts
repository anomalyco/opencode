import { expect, test } from "bun:test"
import fs from "node:fs/promises"
import os from "node:os"
import path from "node:path"
import { OPENCODE_VERSION } from "../src/version"
import { isolatedEnv } from "./fixture/environment"

const current = {
  id: "ses_current",
  projectID: "proj_current",
  cost: 0,
  tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
  time: { created: 1, updated: 2 },
  title: "Fix\tparser\u001b[31m",
  location: { directory: "/srv/\u001b[31mcurrent\tone" },
}

const other = {
  ...current,
  id: "ses_other",
  projectID: "proj_other",
  title: "Other project",
  location: { directory: "/srv/other" },
}

const status = () =>
  Response.json({ version: OPENCODE_VERSION, pid: process.pid, urls: [], paths: { tmp: "/tmp/opencode" } })

function sessionPage(url: URL, data: readonly unknown[]) {
  const limit = Number(url.searchParams.get("limit") ?? data.length)
  return Response.json({ data: data.slice(0, limit), cursor: {} })
}

function run(args: string[], cwd: string, env: NodeJS.ProcessEnv) {
  const child = Bun.spawn([process.execPath, "run", path.join(import.meta.dir, "../src/index.ts"), ...args], {
    cwd,
    env,
    stdout: "pipe",
    stderr: "pipe",
  })
  return Promise.all([new Response(child.stdout).text(), new Response(child.stderr).text(), child.exited])
}

test("session list --all skips the project filter and shows the directory", async () => {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), "opencode-session-list-all-"))
  // No location route: --all must not resolve the working directory.
  const cwd = path.join(import.meta.dir, "..")
  const requests: URL[] = []
  const server = Bun.serve({
    port: 0,
    fetch(request) {
      const url = new URL(request.url)
      if (url.pathname === "/api/info") return status()
      if (url.pathname === "/api/session") {
        requests.push(url)
        return sessionPage(url, [current, other])
      }
      return new Response("Not found", { status: 404 })
    },
  })

  try {
    const [stdout, stderr, exitCode] = await run(
      ["session", "list", "--all", "-n", "1", "--server", server.url.toString()],
      cwd,
      isolatedEnv(root),
    )

    expect({ stderr, exitCode }).toEqual({ stderr: "", exitCode: 0 })
    const rows = stdout.trimEnd().split(os.EOL)
    expect(rows.map((row) => row.split("\t"))).toEqual([
      [current.id, "Fix parser", expect.any(String), "/srv/current one"],
    ])
    expect(requests).toHaveLength(1)
    expect(requests[0].searchParams.get("limit")).toBe("1")
    expect(requests[0].searchParams.has("project")).toBe(false)
  } finally {
    await server.stop(true)
    await fs.rm(root, { recursive: true, force: true })
  }
}, 30_000)

test("session list --all --format json keeps the directory", async () => {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), "opencode-session-list-all-json-"))
  const cwd = path.join(import.meta.dir, "..")
  const requests: URL[] = []
  const server = Bun.serve({
    port: 0,
    fetch(request) {
      const url = new URL(request.url)
      if (url.pathname === "/api/info") return status()
      if (url.pathname === "/api/session") {
        requests.push(url)
        return sessionPage(url, [current, other])
      }
      return new Response("Not found", { status: 404 })
    },
  })

  try {
    const [stdout, stderr, exitCode] = await run(
      ["session", "list", "--all", "--format", "json", "--server", server.url.toString()],
      cwd,
      isolatedEnv(root),
    )

    expect({ stderr, exitCode }).toEqual({ stderr: "", exitCode: 0 })
    expect(JSON.parse(stdout)).toEqual([
      {
        id: current.id,
        title: current.title,
        updated: current.time.updated,
        created: current.time.created,
        projectId: current.projectID,
        directory: current.location.directory,
      },
      {
        id: other.id,
        title: other.title,
        updated: other.time.updated,
        created: other.time.created,
        projectId: other.projectID,
        directory: other.location.directory,
      },
    ])
    expect(requests).toHaveLength(1)
    expect(requests[0].searchParams.has("project")).toBe(false)
  } finally {
    await server.stop(true)
    await fs.rm(root, { recursive: true, force: true })
  }
}, 30_000)

test("session list without --all keeps the current project and the existing columns", async () => {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), "opencode-session-list-current-"))
  const cwd = path.join(import.meta.dir, "..")
  const requests: URL[] = []
  const server = Bun.serve({
    port: 0,
    fetch(request) {
      const url = new URL(request.url)
      if (url.pathname === "/api/info") return status()
      if (url.pathname === "/api/location") {
        return Response.json({
          directory: cwd,
          project: { id: current.projectID, directory: cwd, canonical: cwd },
        })
      }
      if (url.pathname === "/api/session") {
        requests.push(url)
        return sessionPage(url, [current])
      }
      return new Response("Not found", { status: 404 })
    },
  })

  try {
    const [stdout, stderr, exitCode] = await run(
      ["session", "list", "--server", server.url.toString()],
      cwd,
      isolatedEnv(root),
    )

    expect({ stderr, exitCode }).toEqual({ stderr: "", exitCode: 0 })
    const rows = stdout.trimEnd().split(os.EOL)
    expect(rows).toHaveLength(1)
    expect(rows[0].split("\t")).toEqual([current.id, "Fix parser", expect.any(String)])
    expect(requests).toHaveLength(1)
    expect(requests[0].searchParams.get("project")).toBe(current.projectID)
  } finally {
    await server.stop(true)
    await fs.rm(root, { recursive: true, force: true })
  }
}, 30_000)
