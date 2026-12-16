import { describe, expect, test } from "bun:test"
import { mkdtemp, rm } from "node:fs/promises"
import { tmpdir } from "node:os"
import { join } from "node:path"

const node = Bun.which("node")

// Skipped on Windows for the same Bun.build panic as sqlite-bundle.test.ts.
describe.skipIf(process.platform === "win32" || !node)("node AI HTTP client", () => {
  test("lets provider routes' timeouts decide quiet headers and bodies, through the embedder's dispatcher", async () => {
    const dir = await mkdtemp(join(tmpdir(), "ai-http-node-"))
    try {
      const build = await Bun.build({
        entrypoints: [join(import.meta.dir, "fixture/ai-http-node-client.ts")],
        target: "node",
        conditions: ["node"],
        outdir: dir,
        throw: false,
      })
      expect(build.logs).toEqual([])
      expect(build.success).toBe(true)

      const child = Bun.spawn([node!, build.outputs[0].path], { stdout: "pipe", stderr: "pipe" })
      const [stdout, stderr, code] = await Promise.all([
        new Response(child.stdout).text(),
        new Response(child.stderr).text(),
        child.exited,
      ])
      expect({ code, stderr: code === 0 ? "" : stderr }).toEqual({ code: 0, stderr: "" })
      expect(JSON.parse(stdout.trim().split("\n").at(-1)!)).toEqual({
        headers: "headers",
        body: "chunk-body",
        carried: 2,
      })
    } finally {
      await rm(dir, { recursive: true, force: true })
    }
  })
})
