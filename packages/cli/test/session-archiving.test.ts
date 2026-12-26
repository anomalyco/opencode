import { expect, test } from "bun:test"
import path from "node:path"
import { OPENCODE_VERSION } from "../src/version"
import { isolatedEnv } from "./fixture/environment"
import { tmpdir } from "./fixture/tmpdir"

test("session archive, unarchive and list filter use the archive state", async () => {
  await using directory = await tmpdir()
  const updates: unknown[] = []
  const filters: (string | null)[] = []
  using server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    async fetch(request) {
      const url = new URL(request.url)
      if (url.pathname === "/api/info")
        return Response.json({ version: OPENCODE_VERSION, pid: 0, urls: [], paths: { tmp: directory.path } })
      if (url.pathname === "/api/location")
        return Response.json({
          directory: directory.path,
          project: { id: "project", directory: directory.path, canonical: directory.path },
        })
      if (request.method === "PATCH" && url.pathname === "/api/session/ses_test") {
        updates.push(await request.json())
        return new Response(null, { status: 204 })
      }
      if (request.method === "PATCH" && url.pathname === "/api/session/ses_missing")
        return Response.json(
          { _tag: "SessionNotFoundError", sessionID: "ses_missing", message: "Session not found: ses_missing" },
          { status: 404 },
        )
      if (url.pathname === "/api/session") {
        filters.push(url.searchParams.get("archived"))
        return Response.json({ data: [], cursor: {} })
      }
      return new Response(null, { status: 404 })
    },
  })
  const run = (...args: string[]) => cli(directory.path, server.url, args)

  const [archived, unarchived, missing, ...lists] = await Promise.all([
    run("archive", "ses_test"),
    run("unarchive", "ses_test"),
    run("archive", "ses_missing"),
    run("list", "--format", "json"),
    run("list", "--format", "json", "--archived"),
    run("list", "--format", "json", "--no-archived"),
  ])

  expect(archived).toMatchObject({ code: 0, stdout: "Session ses_test archived" })
  expect(unarchived).toMatchObject({ code: 0, stdout: "Session ses_test unarchived" })
  expect(updates).toContainEqual({ archived: true })
  expect(updates).toContainEqual({ archived: false })
  expect(missing.code).toBe(1)
  expect(missing.stderr).toContain("Session not found: ses_missing")
  expect(missing.stdout).toBe("")
  for (const list of lists) expect(list).toMatchObject({ code: 0, stdout: "[]" })
  expect(filters.map(String).sort()).toEqual(["false", "null", "true"])
})

async function cli(directory: string, url: URL, args: string[]) {
  const child = Bun.spawn([process.execPath, "run", "src/index.ts", "session", ...args, "--server", url.toString()], {
    cwd: path.join(import.meta.dir, ".."),
    env: isolatedEnv(directory, { PWD: directory }),
    signal: AbortSignal.timeout(25_000),
    stdin: "ignore",
    stdout: "pipe",
    stderr: "pipe",
  })
  const [stdout, stderr, code] = await Promise.all([
    new Response(child.stdout).text(),
    new Response(child.stderr).text(),
    child.exited,
  ])
  return { stdout: stdout.trim(), stderr, code }
}
