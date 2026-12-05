import { expect } from "bun:test"
import fs from "fs/promises"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { Context, Effect } from "effect"
import { tmpdirScoped } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { ServerFetch } from "../src/fetch"

it.live("reads pending permissions and forms without booting a Session's idle Location", () =>
  Effect.gen(function* () {
    const server = yield* ServerFetch.makeWithContext({
      app: { version: "test" },
      database: { path: ":memory:" },
      fs: { filewatcher: false },
      models: { fetch: false },
    })
    const locations = Context.getUnsafe(server.context, LocationServiceMap.Service)
    const request = (path: string, body?: unknown) =>
      Effect.promise(async () => {
        const response = await server.handler(
          new Request(`http://opencode.local${path}`, {
            method: body === undefined ? "GET" : "POST",
            headers: { "content-type": "application/json" },
            body: body === undefined ? undefined : JSON.stringify(body),
          }),
        )
        return { status: response.status, body: await response.json() }
      })
    const create = (directory: string) =>
      request("/api/session", {
        location: { directory },
        permissions: [{ action: "deploy", resource: "*", effect: "ask" }],
      }).pipe(Effect.map((response) => (response.body as { data: { id: string } }).data.id))
    const missing = (session: string) =>
      Effect.all([
        request(`/api/session/${session}/permission/per_missing`),
        request(`/api/session/${session}/form/frm_missing`),
      ])

    // A subagent whose worktree was deleted must not boot or 404 with LocationNotFoundError.
    const deleted = yield* tmpdirScoped()
    const orphan = yield* create(deleted.path)
    yield* Effect.promise(() => fs.rm(deleted.path, { recursive: true, force: true }))
    expect(yield* request(`/api/session/${orphan}/permission`)).toEqual({ status: 200, body: { data: [] } })
    const cold = yield* missing(orphan)
    expect(cold).toEqual([
      {
        status: 404,
        body: {
          _tag: "PermissionNotFoundError",
          requestID: "per_missing",
          message: "Permission request not found: per_missing",
        },
      },
      { status: 404, body: { _tag: "FormNotFoundError", id: "frm_missing", message: "Form not found: frm_missing" } },
    ])
    expect(yield* locations.keys).toEqual([])

    const directory = yield* tmpdirScoped()
    const live = yield* create(directory.path)
    const asked = yield* request(`/api/session/${live}/permission`, {
      id: "per_pending",
      action: "deploy",
      resources: ["src/*"],
    })
    expect(asked).toEqual({ status: 200, body: { data: { id: "per_pending", effect: "ask" } } })
    const created = yield* request(`/api/session/${live}/form`, {
      title: "Pick one",
      fields: [{ key: "answer", type: "string" }],
    })
    expect(created.status).toBe(200)
    const form = (created.body as { data: { id: string } }).data

    const pending = yield* request(`/api/session/${live}/permission`)
    expect(pending).toMatchObject({ status: 200, body: { data: [{ id: "per_pending", action: "deploy" }] } })
    expect(yield* request(`/api/session/${live}/permission/per_pending`)).toEqual({
      status: 200,
      body: { data: (pending.body as { data: unknown[] }).data[0] },
    })
    expect(yield* request(`/api/session/${live}/form/${form.id}`)).toEqual({
      status: 200,
      body: { data: { ...form, state: { status: "pending" } } },
    })
    // The warm Location answers unknown requests exactly as the idle one did.
    expect(yield* missing(live)).toEqual(cold)
  }).pipe(Effect.scoped),
)
