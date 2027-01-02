import { expect, test } from "bun:test"
import path from "node:path"
import { tmpdir } from "../../core/test/fixture/tmpdir"
import { OPENCODE_VERSION } from "../src/version"
import { isolatedEnv } from "./fixture/environment"

test("models waits for local discovery even when built-in models are already available", async () => {
  await using root = await tmpdir("opencode-cli-models-")
  const builtin = { providerID: "opencode", id: "builtin" }
  const local = { providerID: "ollama", id: "qwen" }
  let reads = 0
  await using server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    fetch(request) {
      const location = { directory: root.path }
      switch (new URL(request.url).pathname) {
        case "/api/info":
          return Response.json({ version: OPENCODE_VERSION, pid: process.pid, urls: [] })
        case "/api/plugin":
          return Response.json({ location, data: [{ id: "opencode.provider.ollama" }] })
        case "/api/model":
          if (++reads === 1) return Response.json({ location, data: [builtin], discovering: true })
          return Response.json({ location, data: [builtin, local] })
        default:
          return new Response(null, { status: 404 })
      }
    },
  })
  const child = Bun.spawn([process.execPath, "src/index.ts", "models", "--server", server.url.origin], {
    cwd: path.join(import.meta.dir, ".."),
    env: isolatedEnv(root.path),
    stdout: "pipe",
    stderr: "pipe",
  })
  const [stdout, stderr, code] = await Promise.all([
    new Response(child.stdout).text(),
    new Response(child.stderr).text(),
    child.exited,
  ])
  expect({ code, stderr }).toEqual({ code: 0, stderr: "" })
  expect(stdout.trim().split(/\r?\n/)).toEqual(["ollama/qwen", "opencode/builtin"])
  expect(reads).toBe(2)
})
