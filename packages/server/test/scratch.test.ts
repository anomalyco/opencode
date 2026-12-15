import { expect } from "bun:test"
import { Flag } from "@opencode/core/flag"
import { Global } from "@opencode/util/global"
import { Effect, Schedule } from "effect"
import { tempGlobalLayer } from "../../core/test/fixture/global"
import { tmpdirScoped } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { makeRequest } from "./fixture/interactions"
import { serveRoutes } from "./fixture/routes"

const server = (flags: string) =>
  serveRoutes(
    {
      database: { path: ":memory:" },
      config: { project: false, claude: false },
      fs: { filewatcher: false },
      models: { fetch: false },
    },
    [Global.node.replace(tempGlobalLayer)],
  ).pipe(Effect.provideService(Flag.Overrides, flags))

const url = "http://opencode.local/api"

it.live("rejects scratch creation when no_project is disabled", () =>
  Effect.gen(function* () {
    const api = yield* server("-no_project")
    const response = yield* Effect.promise(() => api.fetch(`${url}/experimental/location/scratch`, { method: "POST" }))
    expect(response.status).toBe(403)
  }),
)

it.live("projectless sessions have independent roots and can move to a listed project", () =>
  Effect.gen(function* () {
    const api = yield* server("no_project")
    const target = yield* tmpdirScoped()
    const create = () =>
      Effect.promise(async () => {
        const response = await api.fetch(`${url}/experimental/location/scratch`, { method: "POST" })
        expect(response.status).toBe(200)
        const location = await response.json()
        const session = await api.fetch(`${url}/session`, {
          method: "POST",
          headers: { "content-type": "application/json" },
          body: JSON.stringify({ location }),
        })
        const { data } = await session.json()
        expect(data.location).toEqual(location)
        expect(data.projectID).toStartWith("scratch-")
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
    const path = `/api/session/${first.id}`
    expect((yield* request(`${path}/move`, { body: { directory: target.path } })).status).toBe(204)
    const moved = yield* request(path).pipe(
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
