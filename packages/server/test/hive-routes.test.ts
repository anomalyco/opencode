import fs from "node:fs/promises"
import path from "node:path"
import { expect } from "bun:test"
import { Flag } from "@opencode/core/flag"
import { Effect } from "effect"
import { tmpdir } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { ServerFetch } from "../src/fetch"

/** Serves the Hive routes of a fresh location with the `hive` flag on. */
const hive = Effect.fn("hive-routes.test")(function* () {
  const tmp = yield* Effect.acquireDisposable(Effect.promise(() => tmpdir("opencode-hive-endpoint-")))
  const global = path.join(tmp.path, "global")
  const project = path.join(tmp.path, "project")
  yield* Effect.promise(() => fs.mkdir(global))
  yield* Effect.promise(() => fs.mkdir(project))
  const handler = yield* ServerFetch.make({
    app: { channel: "dev", version: "test" },
    database: { path: ":memory:" },
    config: { directory: global, claude: false },
    fs: { filewatcher: false },
    models: { fetch: false },
  }).pipe(Effect.provideService(Flag.Overrides, "hive"))
  const send = (route: string, init: RequestInit & { query?: Record<string, string> } = {}) =>
    Effect.promise(async () => {
      const url = new URL(`/api/experimental/hive${route}`, "http://opencode.local")
      url.searchParams.set("location[directory]", project)
      for (const [key, value] of Object.entries(init.query ?? {})) url.searchParams.set(key, value)
      const response = await handler(new Request(url, { ...init, headers: { "content-type": "application/json" } }))
      return { status: response.status, body: await response.json(), project, global }
    })
  return { send, project, global }
})

it.live("reports the Hive status of a location", () =>
  Effect.gen(function* () {
    const { send, project } = yield* hive()
    const result = yield* send("", { method: "GET" })
    expect(result.status).toBe(200)
    expect(result.body).toEqual({
      location: expect.objectContaining({ directory: project }),
      data: expect.objectContaining({ state: { routeKind: {}, pins: {} }, stacks: [], agents: [] }),
    })
  }),
)

it.live("answers an invalid swarm file with 400 naming the path", () =>
  Effect.gen(function* () {
    const { send, project } = yield* hive()
    const missing = path.join(project, "missing.json")
    const result = yield* send("/swarm/add", {
      method: "POST",
      body: JSON.stringify({ path: missing, replace: false }),
    })
    expect(result.status).toBe(400)
    expect(result.body).toMatchObject({ path: missing })
    expect(typeof result.body.message).toBe("string")
  }),
)

it.live("lists directories and JSON files for the file picker", () =>
  Effect.gen(function* () {
    const { send, project } = yield* hive()
    yield* Effect.promise(() => fs.mkdir(path.join(project, "sub")))
    yield* Effect.promise(() => Bun.write(path.join(project, "swarm.json"), "{}"))
    const result = yield* send("/files", { method: "GET", query: { directory: project } })
    expect(result.status).toBe(200)
    expect(result.body.data).toMatchObject({ directory: project })
    expect(result.body.data.entries).toEqual(
      expect.arrayContaining([
        expect.objectContaining({ name: "sub", type: "directory" }),
        expect.objectContaining({ name: "swarm.json", type: "file" }),
      ]),
    )
  }),
)
