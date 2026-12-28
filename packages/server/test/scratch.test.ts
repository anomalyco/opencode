import fs from "node:fs/promises"
import path from "node:path"
import { expect } from "bun:test"
import { Global } from "@opencode/util/global"
import { Effect, Schedule } from "effect"
import { tmpdirScoped } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { makeRequest } from "./fixture/interactions"
import { serveRoutes } from "./fixture/routes"

const url = "http://opencode.local/api"

// The removed no_project experiment started sessions in these folders, and they must keep opening.
it.live("sessions in scratch folders keep independent roots and can move to a listed project", () =>
  Effect.gen(function* () {
    const root = yield* tmpdirScoped()
    const global = {
      data: path.join(root.path, "data"),
      cache: path.join(root.path, "cache"),
      config: path.join(root.path, "config"),
      state: path.join(root.path, "state"),
      tmp: path.join(root.path, "tmp"),
      bin: path.join(root.path, "cache", "bin"),
      log: path.join(root.path, "data", "log"),
      repos: path.join(root.path, "data", "repos"),
    }
    const api = yield* serveRoutes(
      {
        database: { path: ":memory:" },
        config: { project: false, claude: false },
        fs: { filewatcher: false },
        models: { fetch: false },
      },
      [Global.node.replace(Global.layerWith(global))],
    )
    const target = yield* tmpdirScoped()
    const create = () =>
      Effect.promise(async () => {
        const directory = path.join(global.data, "scratch", crypto.randomUUID())
        await fs.mkdir(directory, { recursive: true })
        const session = await api.fetch(`${url}/session`, {
          method: "POST",
          headers: { "content-type": "application/json" },
          body: JSON.stringify({ location: { directory } }),
        })
        const { data } = await session.json()
        expect(data.projectID).toBe(`scratch-${path.basename(directory)}`)
        return data
      })
    const first = yield* create()
    const second = yield* create()
    expect(first.location.directory).not.toBe(second.location.directory)
    expect(first.projectID).not.toBe(second.projectID)
    const request = makeRequest(api.handler)
    const projects = yield* request("/api/project?archived=true")
    expect(projects.body).not.toContainEqual(expect.objectContaining({ id: first.projectID }))
    expect(projects.body).not.toContainEqual(expect.objectContaining({ id: second.projectID }))
    const session = `/api/session/${first.id}`
    expect((yield* request(`${session}/move`, { body: { directory: target.path } })).status).toBe(204)
    const moved = yield* request(session).pipe(
      Effect.repeat({
        schedule: Schedule.spaced("20 millis"),
        until: (result) =>
          (result.body as { data: { location: { directory: string } } }).data.location.directory === target.path,
      }),
      Effect.timeout("5 seconds"),
    )
    expect(moved.body).toMatchObject({ data: { id: first.id, projectID: expect.not.stringMatching(/^scratch-/) } })
    expect((yield* request(`/api/session/${second.id}`)).body).toMatchObject({ data: { location: second.location } })
    expect((yield* request("/api/project")).body).toContainEqual(expect.objectContaining({ canonical: target.path }))
  }),
)
