import { expect } from "bun:test"
import { Session } from "@opencode/schema/session"
import { Effect, Schema } from "effect"
import { it } from "../../core/test/lib/effect"
import { ServerFetch } from "../src/fetch"

const SessionResponse = Schema.Struct({ data: Schema.toEncoded(Session.Info) })
const AskResponse = Schema.Struct({ data: Schema.Struct({ id: Schema.String, effect: Schema.String }) })

it.live("answers a duplicate permission request ID with 409 instead of a defect", () =>
  Effect.gen(function* () {
    const handler = yield* ServerFetch.make({
      app: { version: "test" },
      database: { path: ":memory:" },
      fs: { filewatcher: false },
      models: { fetch: false },
    })
    const request = (path: string, method: string, body?: unknown) =>
      Effect.promise(async () => {
        const response = await handler(
          new Request(`http://opencode.local${path}`, {
            method,
            headers: { "content-type": "application/json" },
            body: body === undefined ? undefined : JSON.stringify(body),
          }),
        )
        return { status: response.status, body: response.status === 204 ? undefined : await response.json() }
      })

    const session = Schema.decodeUnknownSync(SessionResponse)(
      (yield* request("/api/session", "POST", {
        permissions: [{ action: "deploy", resource: "*", effect: "ask" }],
      })).body,
    )
    const payload = {
      id: "per_duplicate",
      action: "deploy",
      resources: ["src/*"],
    }
    const first = yield* request(`/api/session/${session.data.id}/permission`, "POST", payload)
    expect(first.status).toBe(200)
    expect(Schema.decodeUnknownSync(AskResponse)(first.body).data).toEqual({ id: "per_duplicate", effect: "ask" })

    const second = yield* request(`/api/session/${session.data.id}/permission`, "POST", payload)
    expect(second.status).toBe(409)
    expect(second.body).toMatchObject({
      _tag: "ConflictError",
      resource: "per_duplicate",
      message: "Permission request already pending: per_duplicate",
    })

    // The rejected duplicate must leave the original request pending, not drop it.
    expect((yield* request(`/api/session/${session.data.id}/permission/per_duplicate`, "GET")).status).toBe(200)
  }).pipe(Effect.scoped),
)
