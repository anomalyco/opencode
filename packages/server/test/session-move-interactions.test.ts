import { expect } from "bun:test"
import { Effect, Schedule } from "effect"
import { tmpdirScoped } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { ServerFetch } from "../src/fetch"
import { makeRequest, options, untilEmpty, waitForAskPermission } from "./fixture/interactions"

// Forms and permission requests are in-memory per Location. A move leaves them behind in the
// source Location while every session-scoped route resolves the destination, so the session's
// own routes can neither list nor answer them again.
it.live(
  "leaves no pending form or permission in the source Location after a move",
  () =>
    Effect.gen(function* () {
      const source = yield* tmpdirScoped()
      const destination = yield* tmpdirScoped()
      const handler = yield* ServerFetch.make(options)
      const request = makeRequest(handler)
      const sourceHeaders = { "x-opencode-directory": encodeURIComponent(source.path) }
      const destinationHeaders = { "x-opencode-directory": encodeURIComponent(destination.path) }
      yield* waitForAskPermission(request, sourceHeaders)

      const created = yield* request("/api/session", { body: { location: { directory: source.path } } })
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

      // Both are pending in the source Location before the move.
      expect((yield* request("/api/form", { headers: sourceHeaders })).body).toMatchObject({
        data: [{ id: formID }],
      })
      expect((yield* request("/api/permission/request", { headers: sourceHeaders })).body).toMatchObject({
        data: [{ id: permissionID }],
      })

      expect(yield* request(`/api/session/${sessionID}/move`, { body: { directory: destination.path } })).toMatchObject(
        { status: 204 },
      )
      yield* request(`/api/session/${sessionID}`).pipe(
        Effect.repeat({
          schedule: Schedule.spaced("20 millis"),
          until: (response) =>
            (response.body as { data: { location: { directory: string } } }).data.location.directory ===
            destination.path,
        }),
        Effect.timeout("5 seconds"),
      )

      expect((yield* untilEmpty(request, "/api/form", sourceHeaders)).body).toMatchObject({ data: [] })
      expect((yield* untilEmpty(request, "/api/permission/request", sourceHeaders)).body).toMatchObject({ data: [] })

      // The destination still answers interactions the Session creates there.
      yield* waitForAskPermission(request, destinationHeaders)
      const destinationForm = yield* request(`/api/session/${sessionID}/form`, {
        body: { title: "Pick one", fields: [{ key: "answer", type: "string" }] },
        headers: destinationHeaders,
      })
      expect(destinationForm.status).toBe(200)
      const destinationFormID = (destinationForm.body as { data: { id: string } }).data.id
      expect(
        yield* request(`/api/session/${sessionID}/form/${destinationFormID}/reply`, {
          body: { answer: { answer: "done" } },
          headers: destinationHeaders,
        }),
      ).toMatchObject({ status: 204 })

      const destinationPermission = yield* request(`/api/session/${sessionID}/permission`, {
        body: { action: "shell", resources: ["pwd"] },
        headers: destinationHeaders,
      })
      expect(destinationPermission.body).toMatchObject({ data: { effect: "ask" } })
      const destinationPermissionID = (destinationPermission.body as { data: { id: string } }).data.id
      expect(
        yield* request(`/api/session/${sessionID}/permission/${destinationPermissionID}/reply`, {
          body: { decision: "reject" },
          headers: destinationHeaders,
        }),
      ).toMatchObject({ status: 204 })
    }).pipe(Effect.scoped),
  { timeout: 15_000 },
)
