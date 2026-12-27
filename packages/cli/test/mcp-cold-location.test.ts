import { expect, test } from "bun:test"
import { EOL } from "node:os"
import path from "node:path"
import { OPENCODE_VERSION } from "../src/version"
import { isolatedEnv } from "./fixture/environment"
import { tmpdir } from "./fixture/tmpdir"

const connection = { type: "credential", id: "cred_docs", label: "default" }

// Answers like a server that has not loaded the directory yet: no plugins on the first read, and no MCP servers until
// the plugin that registers them is listed.
async function run(args: string[]) {
  await using root = await tmpdir()
  let reads = 0
  const removed: string[] = []
  await using server = Bun.serve({
    port: 0,
    fetch(request) {
      const url = new URL(request.url)
      const location = { directory: url.searchParams.get("location[directory]") }
      if (url.pathname === "/api/info") return Response.json({ version: OPENCODE_VERSION, pid: process.pid, urls: [] })
      if (url.pathname === "/api/plugin") {
        const data = [{ id: "opencode.config.mcp", source: { type: "builtin" }, state: { status: "active" } }]
        return Response.json({ location, data: reads++ === 0 ? [] : data })
      }
      if (url.pathname === "/api/mcp") {
        const data = [{ name: "docs", status: { status: "connected" }, integrationID: "mcp-docs" }]
        return Response.json({ location, data: reads < 2 ? [] : data })
      }
      if (url.pathname === "/api/integration/mcp-docs")
        return Response.json({
          location,
          data: { id: "mcp-docs", name: "docs", methods: [], connections: [connection] },
        })
      if (url.pathname.startsWith("/api/credential/") && request.method === "DELETE") {
        removed.push(url.pathname)
        return new Response(null, { status: 204 })
      }
      return new Response("Not found", { status: 404 })
    },
  })
  const child = Bun.spawn(
    [process.execPath, "run", "src/index.ts", "mcp", ...args, "--server", server.url.toString()],
    {
      cwd: path.join(import.meta.dir, ".."),
      env: isolatedEnv(root.path),
      stdout: "pipe",
      stderr: "pipe",
    },
  )
  const [stdout, stderr, exitCode] = await Promise.all([
    new Response(child.stdout).text(),
    new Response(child.stderr).text(),
    child.exited,
  ])
  return { stdout, stderr, exitCode, removed }
}

test.concurrent("mcp list waits for a cold directory to load its servers", async () => {
  expect(await run(["list"])).toEqual({ stdout: `✓ docs  connected${EOL}`, stderr: "", exitCode: 0, removed: [] })
})

test.concurrent("mcp logout finds a server in a cold directory", async () => {
  expect(await run(["logout", "docs"])).toEqual({
    stdout: `Removed OAuth credentials for docs${EOL}`,
    stderr: "",
    exitCode: 0,
    removed: [`/api/credential/${connection.id}`],
  })
})
