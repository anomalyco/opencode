import { expect } from "bun:test"
import { Effect } from "effect"
import { tmpdirScoped } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { ServerFetch } from "../src/fetch"
import { makeRequest, options, untilEmpty, waitForAskPermission } from "./fixture/interactions"

// Forms and permission requests are in-memory per Location. Deleting a Session leaves the row
// gone first, so the session-scoped routes can no longer settle entries still cached in the
// Location; the location-wide lists must not keep showing them either.
it.live(
  "leaves no pending form or permission after deleting a session",
  () =>
    Effect.gen(function* () {
      const directory = yield* tmpdirScoped()
      const handler = yield* ServerFetch.make(options)
      const request = makeRequest(handler)
      const headers = { "x-opencode-directory": encodeURIComponent(directory.path) }
      yield* waitForAskPermission(request, headers)

      const created = yield* request("/api/session", { body: { location: { directory: directory.path } } })
      const sessionID = (created.body as { data: { id: string } }).data.id
      const form = yield* request(`/api/session/${sessionID}/form`, {
        body: { title: "Pick one", fields: [{ key: "answer", type: "string" }] },
      })
      expect(form.status).toBe(200)
      const formID = (form.body as { data: { id: string } }).data.id
      const permission = yield* request(`/api/session/${sessionID}/permission`, {
        body: { action: "shell", resources: ["pwd"] },
      })
      expect(permission.body).toMatchObject({ data: { effect: "ask" } })
      const permissionID = (permission.body as { data: { id: string } }).data.id
      expect((yield* request("/api/form", { headers })).body).toMatchObject({ data: [{ id: formID }] })
      expect((yield* request("/api/permission/request", { headers })).body).toMatchObject({
        data: [{ id: permissionID }],
      })

      expect(yield* request(`/api/session/${sessionID}`, { method: "DELETE" })).toMatchObject({ status: 204 })

      expect((yield* untilEmpty(request, "/api/form", headers)).body).toMatchObject({ data: [] })
      expect((yield* untilEmpty(request, "/api/permission/request", headers)).body).toMatchObject({ data: [] })
    }).pipe(Effect.scoped),
  { timeout: 15_000 },
)
