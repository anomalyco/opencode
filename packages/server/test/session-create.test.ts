import { expect } from "bun:test"
import { Session } from "@opencode/schema/session"
import { Effect, Schema } from "effect"
import { it } from "../../core/test/lib/effect"
import { ServerFetch } from "../src/fetch"

const SessionResponse = Schema.Struct({ data: Schema.toEncoded(Session.Info) })
const SessionsResponse = Schema.Struct({ data: Schema.Array(Schema.toEncoded(Session.Info)) })

it.live("creates a child at its parent's location and lists it under the parent", () =>
  Effect.gen(function* () {
    const handler = yield* ServerFetch.make({
      app: { version: "test" },
      database: { path: ":memory:" },
      fs: { filewatcher: false },
    })
    const create = (body: unknown) =>
      Effect.promise(async () => {
        const response = await handler(
          new Request("http://opencode.local/api/session", {
            method: "POST",
            headers: { "content-type": "application/json" },
            body: JSON.stringify(body),
          }),
        )
        expect(response.status).toBe(200)
        return Schema.decodeUnknownSync(SessionResponse)(await response.json()).data
      })
    const parent = yield* create({ title: "Parent" })
    const child = yield* create({ parentID: parent.id, title: "Child", location: { directory: "/unused" } })
    const response = yield* Effect.promise(() =>
      handler(new Request(`http://opencode.local/api/session?parentID=${parent.id}`)),
    )
    expect(response.status).toBe(200)
    const children = Schema.decodeUnknownSync(SessionsResponse)(yield* Effect.promise(() => response.json()))

    expect(child).toMatchObject({ parentID: parent.id, location: parent.location })
    expect(children.data.map((session) => session.id)).toEqual([child.id])
  }).pipe(Effect.scoped),
)

it.live("returns not found when creating a child of a missing session", () =>
  Effect.gen(function* () {
    const handler = yield* ServerFetch.make({
      app: { version: "test" },
      database: { path: ":memory:" },
      fs: { filewatcher: false },
    })
    const parentID = Session.ID.create()
    const response = yield* Effect.promise(() =>
      handler(
        new Request("http://opencode.local/api/session", {
          method: "POST",
          headers: { "content-type": "application/json" },
          body: JSON.stringify({ parentID, title: "Child" }),
        }),
      ),
    )
    expect(response.status).toBe(404)
    expect(yield* Effect.promise(() => response.json())).toMatchObject({
      _tag: "SessionNotFoundError",
      sessionID: parentID,
    })
  }).pipe(Effect.scoped),
)

it.live("rejects unsafe new session IDs while preserving existing sessions", () =>
  Effect.gen(function* () {
    const handler = yield* ServerFetch.make({
      app: { version: "test" },
      database: { path: ":memory:" },
      fs: { filewatcher: false },
    })
    const request = (body: unknown, path = "/api/session") =>
      Effect.promise(() =>
        handler(
          new Request(`http://opencode.local${path}`, {
            method: "POST",
            headers: { "content-type": "application/json" },
            body: JSON.stringify(body),
          }),
        ),
      )
    for (const id of [
      "ses_abc\nses_abc",
      "ses_abc def",
      "ses_abc\tdef",
      "ses_abc\u0000def",
      "ses_abc\u007fdef",
      "ses_abc\u0085def",
      "ses_abc\u00a0def",
    ]) {
      const response = yield* request({ id })
      expect(response.status).toBe(400)
      expect(yield* Effect.promise(() => response.json())).toMatchObject({
        _tag: "InvalidRequestError",
        field: "id",
        message: "Session ID must not contain whitespace or control characters",
      })
    }
    const list = yield* Effect.promise(() => handler(new Request("http://opencode.local/api/session")))
    expect(list.status).toBe(200)
    expect(Schema.decodeUnknownSync(SessionsResponse)(yield* Effect.promise(() => list.json())).data).toEqual([])

    const id = "ses_custom-ID_123"
    const response = yield* request({ id, title: "Original" })
    expect(response.status).toBe(200)
    const created = Schema.decodeUnknownSync(SessionResponse)(yield* Effect.promise(() => response.json())).data
    expect(created.id).toBe(id)
    const retry = yield* request({ id, title: "Retry" })
    expect(retry.status).toBe(200)
    expect(Schema.decodeUnknownSync(SessionResponse)(yield* Effect.promise(() => retry.json())).data).toMatchObject({
      id,
      title: "Original",
    })

    // A transcript may contain an ID accepted before this validation was introduced.
    const legacyID = "ses_legacy\nlegacy"
    const imported = yield* request(
      { info: { ...created, id: legacyID }, messages: [] },
      "/api/experimental/session/import",
    )
    expect(imported.status).toBe(200)
    const legacyRetry = yield* request({ id: legacyID })
    expect(legacyRetry.status).toBe(200)
    expect(Schema.decodeUnknownSync(SessionResponse)(yield* Effect.promise(() => legacyRetry.json())).data.id).toBe(
      legacyID,
    )
    const legacyURL = `http://opencode.local/api/session/${encodeURIComponent(legacyID)}`
    const read = yield* Effect.promise(() => handler(new Request(legacyURL)))
    expect(read.status).toBe(200)
    expect(Schema.decodeUnknownSync(SessionResponse)(yield* Effect.promise(() => read.json())).data.id).toBe(legacyID)
    const remove = yield* Effect.promise(() => handler(new Request(legacyURL, { method: "DELETE" })))
    expect(remove.status).toBe(204)
  }).pipe(Effect.scoped),
)
