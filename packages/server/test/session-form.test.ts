import { expect } from "bun:test"
import fs from "fs/promises"
import { Effect } from "effect"
import { tmpdirScoped } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { ServerFetch } from "../src/fetch"

it.live("lists no forms for a Session whose Location is not live, and pending forms once it is", () =>
  Effect.gen(function* () {
    const handler = yield* ServerFetch.make({
      app: { version: "test" },
      database: { path: ":memory:" },
      fs: { filewatcher: false },
      models: { fetch: false },
    })
    const request = (path: string, body?: unknown) =>
      Effect.promise(async () => {
        const response = await handler(
          new Request(`http://opencode.local${path}`, {
            method: body === undefined ? "GET" : "POST",
            headers: { "content-type": "application/json" },
            body: body === undefined ? undefined : JSON.stringify(body),
          }),
        )
        return { status: response.status, body: await response.json() }
      })
    const create = (directory: string) =>
      request("/api/session", { location: { directory } }).pipe(
        Effect.map((response) => (response.body as { data: { id: string } }).data.id),
      )

    // A subagent whose worktree was deleted must not boot or 404.
    const deleted = yield* tmpdirScoped()
    const orphan = yield* create(deleted.path)
    yield* Effect.promise(() => fs.rm(deleted.path, { recursive: true, force: true }))
    expect(yield* request(`/api/session/${orphan}/form`)).toEqual({ status: 200, body: { data: [] } })

    const directory = yield* tmpdirScoped()
    const live = yield* create(directory.path)
    const created = yield* request(`/api/session/${live}/form`, {
      title: "Pick one",
      fields: [{ key: "answer", type: "string" }],
    })
    expect(created.status).toBe(200)
    expect(yield* request(`/api/session/${live}/form`)).toEqual({
      status: 200,
      body: { data: [(created.body as { data: unknown }).data] },
    })
  }).pipe(Effect.scoped),
)

it.live("answers cold directory pending form and permission lists without booting a Location and 404s missing folders", () =>
  Effect.gen(function* () {
    const handler = yield* ServerFetch.make({
      app: { version: "test" },
      database: { path: ":memory:" },
      fs: { filewatcher: false },
      models: { fetch: false },
    })
    const request = (urlPath: string, options?: { body?: unknown; headers?: Record<string, string> }) =>
      Effect.promise(async () => {
        const response = await handler(
          new Request(`http://opencode.local${urlPath}`, {
            method: options?.body === undefined ? "GET" : "POST",
            headers: {
              ...(options?.body === undefined ? {} : { "content-type": "application/json" }),
              ...options?.headers,
            },
            body: options?.body === undefined ? undefined : JSON.stringify(options.body),
          }),
        )
        return { status: response.status, body: await response.json() }
      })

    const directory = yield* tmpdirScoped()
    const missing = `${directory.path}/missing-subdir`
    const query = `location[directory]=${encodeURIComponent(directory.path)}`
    const missingQuery = `location[directory]=${encodeURIComponent(missing)}`

    expect(yield* request(`/api/form?${query}`)).toEqual({
      status: 200,
      body: { location: { directory: directory.path }, data: [] },
    })
    expect(yield* request(`/api/permission/request?${query}`)).toEqual({
      status: 200,
      body: { location: { directory: directory.path }, data: [] },
    })
    expect(
      yield* request("/api/permission/request", {
        headers: { "x-opencode-directory": encodeURIComponent(directory.path) },
      }),
    ).toEqual({
      status: 200,
      body: { location: { directory: directory.path }, data: [] },
    })

    expect(yield* request(`/api/form?${missingQuery}`)).toMatchObject({ status: 404 })
    expect(yield* request(`/api/permission/request?${missingQuery}`)).toMatchObject({ status: 404 })
    expect(yield* request("/api/debug/location")).toEqual({ status: 200, body: [] })
    expect(yield* request("/api/project")).toEqual({ status: 200, body: [] })

    const createdSession = yield* request("/api/session", {
      body: {
        location: { directory: directory.path },
        permissions: [{ action: "shell", resource: "*", effect: "ask" }],
      },
    })
    const sessionID = (createdSession.body as { data: { id: string } }).data.id
    const form = yield* request(`/api/session/${sessionID}/form`, {
      body: { title: "Confirm", fields: [{ key: "ok", type: "boolean" }] },
    })
    expect(form.status).toBe(200)
    const perm = yield* request(`/api/session/${sessionID}/permission`, {
      body: { id: "per_cold_dir_test", action: "shell", resources: ["echo hi"] },
    })
    expect(perm).toEqual({
      status: 200,
      body: { data: { id: "per_cold_dir_test", effect: "ask" } },
    })

    expect(yield* request(`/api/form?${query}`)).toEqual({
      status: 200,
      body: {
        location: { directory: directory.path },
        data: [(form.body as { data: unknown }).data],
      },
    })
    expect(yield* request(`/api/permission/request?${query}`)).toMatchObject({
      status: 200,
      body: {
        location: { directory: directory.path },
        data: [{ id: "per_cold_dir_test", sessionID, action: "shell", resources: ["echo hi"] }],
      },
    })
  }).pipe(Effect.scoped),
)
