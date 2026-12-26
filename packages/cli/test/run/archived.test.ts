import { expect, test } from "bun:test"
import path from "node:path"
import { isolatedEnv } from "../fixture/environment"
import { tmpdir } from "../fixture/tmpdir"

const cases = [
  { name: "archives a new session", args: ["--archived"], id: "ses_new", body: { archived: true } },
  {
    name: "titles the fork without archiving it",
    args: ["--session", "ses_old", "--fork", "--title", "Review"],
    id: "ses_fork",
    body: { title: "Review" },
  },
  {
    name: "titles and archives the fork in one update",
    args: ["--session", "ses_old", "--fork", "--title", "Review", "--archived"],
    id: "ses_fork",
    body: { title: "Review", archived: true },
  },
]

test.each(cases)("run $name before subscribing to its prompt", check, 30_000)

async function check(input: (typeof cases)[number]) {
  await using directory = await tmpdir()
  const requests: { method: string; path: string; body?: unknown }[] = []
  const location = {
    directory: directory.path,
    project: { id: "project", directory: directory.path, canonical: directory.path },
  }
  const session = (id: string) => ({
    id,
    projectID: "project",
    location: { directory: directory.path },
    cost: 0,
    tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
    time: { created: 1, updated: 1 },
  })
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    async fetch(request) {
      const url = new URL(request.url)
      const text = await request.text()
      requests.push({ method: request.method, path: url.pathname, body: text ? JSON.parse(text) : undefined })
      if (url.pathname === "/api/info")
        return Response.json({ version: "test", pid: 0, urls: [], paths: { tmp: directory.path } })
      if (request.method === "GET" && url.pathname === "/api/location") return Response.json(location)
      if (request.method === "POST" && url.pathname === "/api/session")
        return Response.json({ data: session("ses_new") })
      if (request.method === "GET" && url.pathname === "/api/session/ses_old")
        return Response.json({ data: session("ses_old") })
      if (request.method === "POST" && url.pathname === "/api/session/ses_old/fork")
        return Response.json({ data: session("ses_fork") })
      if (request.method === "PATCH" && url.pathname === `/api/session/${input.id}`)
        return new Response(null, { status: 204 })
      // Fail the event stream so the run stops before admitting its prompt.
      return new Response(null, { status: 503 })
    },
  })
  const child = Bun.spawn(
    [
      process.execPath,
      `--config=${path.join(import.meta.dir, "../../bunfig.toml")}`,
      "run",
      path.join(import.meta.dir, "../../src/index.ts"),
      "run",
      "--server",
      server.url.toString(),
      ...input.args,
      "--format",
      "json",
      "review this diff",
    ],
    {
      cwd: directory.path,
      env: isolatedEnv(directory.path),
      signal: AbortSignal.timeout(25_000),
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
    },
  )
  try {
    const [stdout, stderr] = await Promise.all([
      new Response(child.stdout).text(),
      new Response(child.stderr).text(),
      child.exited,
    ])
    const updates = requests.filter((item) => item.method === "PATCH")
    const subscribe = requests.findIndex((item) => item.path === "/api/event")
    expect(updates, stdout + stderr).toEqual([{ method: "PATCH", path: `/api/session/${input.id}`, body: input.body }])
    expect(subscribe).toBeGreaterThan(requests.indexOf(updates[0]))
    expect(requests.some((item) => item.path.endsWith("/prompt"))).toBe(false)
  } finally {
    child.kill()
    await child.exited
    await server.stop(true)
  }
}
