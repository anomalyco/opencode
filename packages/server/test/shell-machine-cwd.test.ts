import { expect } from "bun:test"
import { Effect } from "effect"
import path from "node:path"
import { tmpdirScoped } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { serveRoutes } from "./fixture/routes"

const authorization = `Basic ${btoa("opencode:secret")}`

const start = Effect.fnUntraced(function* () {
  const directory = (yield* tmpdirScoped("opencode-shell-machine-")).path
  const server = yield* serveRoutes(
    {
      password: "secret",
      database: { path: ":memory:" },
      models: { fetch: false },
      config: {
        directory: path.join(directory, "config"),
        project: false,
        content: JSON.stringify({ experimental: { machines: true } }),
      },
      fs: { filewatcher: false },
    },
    [],
  )
  const call = (pathname: string, body?: unknown) =>
    Effect.promise(async () => {
      const url = new URL(pathname, "http://opencode.local")
      url.searchParams.set("location[directory]", directory)
      const response = await server.fetch(url.toString(), {
        method: body === undefined ? "GET" : "POST",
        headers: { authorization, "content-type": "application/json" },
        body: body === undefined ? undefined : JSON.stringify(body),
      })
      return { status: response.status, body: await response.json() }
    })
  return { directory, call }
})

it.live("runs a command in a plain local cwd", () =>
  Effect.gen(function* () {
    const { call } = yield* start()
    const cwd = (yield* tmpdirScoped("opencode-shell-cwd-")).path
    const created = yield* call("/api/shell", { command: "echo hi", cwd })
    expect(created.status).toBe(200)
    const id = created.body.data.id
    // No route reports the exit, so poll the status each turn of the event loop until the command leaves "running".
    while ((yield* call(`/api/shell/${id}`)).body.data.status === "running")
      yield* Effect.promise(() => new Promise((resolve) => setImmediate(resolve)))
    const output = yield* call(`/api/shell/${id}/output`)
    expect(output.status).toBe(200)
    expect(JSON.stringify(output.body)).toContain("hi")
  }),
)

it.live("resolves a cwd on an unknown machine instead of spawning it locally", () =>
  Effect.gen(function* () {
    const { call } = yield* start()
    const failed = yield* call("/api/shell", { command: "echo hi", cwd: "nope:/tmp" })
    expect(failed.status).toBe(503)
    expect(failed.body).toMatchObject({ _tag: "ServiceUnavailableError", service: "shell" })
    expect(failed.body.message).not.toContain("failed to spawn")
  }),
)
