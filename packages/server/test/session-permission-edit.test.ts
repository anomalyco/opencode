import { expect } from "bun:test"
import { Bus } from "@opencode/core/bus"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { Permission } from "@opencode/core/permission"
import { Session } from "@opencode/schema/session"
import { Context, Deferred, Effect, Fiber, Schema } from "effect"
import { tmpdirScoped } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { ServerFetch } from "../src/fetch"

it.live("invalid permission edits return 400 and leave the same request available for retry", () =>
  Effect.gen(function* () {
    const directory = yield* tmpdirScoped()
    const server = yield* ServerFetch.makeWithContext({
      app: { version: "test", channel: "dev" },
      database: { path: ":memory:" },
      fs: { filewatcher: false },
      models: { fetch: false },
    })
    const request = (path: string, body?: unknown) =>
      Effect.promise(async () => {
        const response = await server.handler(
          new Request("http://opencode.local/api/session" + path, {
            method: body === undefined ? "GET" : "POST",
            headers: { "content-type": "application/json" },
            body: JSON.stringify(body),
          }),
        )
        return { status: response.status, body: response.status === 204 ? undefined : await response.json() }
      })
    const created = yield* request("", {
      location: { directory: directory.path },
      permissions: [{ action: "deploy", resource: "*", effect: "ask" }],
    })
    const session = Schema.decodeUnknownSync(Schema.Struct({ data: Session.Info }))(created.body).data
    const locations = Context.get(server.context, LocationServiceMap.Service)
    const permission = yield* Permission.Service.pipe(Effect.provide(locations.get(session.location)))
    const bus = Context.get(server.context, Bus.Service)
    const asked = yield* Deferred.make<void>()
    const id = Permission.ID.create()
    const unsubscribe = yield* bus.listen((event) =>
      event.type === Permission.Event.Asked.type && Schema.is(Permission.Request)(event.data) && event.data.id === id
        ? Deferred.succeed(asked, undefined).pipe(Effect.asVoid)
        : Effect.void,
    )
    yield* Effect.addFinalizer(() => unsubscribe)
    const fields = [{ key: "count", type: "integer", required: true, default: 3 }] as const
    const input = { id, sessionID: session.id, action: "deploy", resources: ["*"] }
    const fiber = yield* permission.assertEditable({ ...input, fields }).pipe(Effect.forkScoped)
    yield* Deferred.await(asked)
    const path = "/" + session.id + "/permission/" + id
    const experimental = { answer: { count: 1 } }
    for (const payload of [
      { decision: "always", experimental },
      { decision: "reject", experimental },
      { decision: "once", experimental: { answer: {} } },
    ]) {
      const response = yield* request(path + "/reply", payload)
      expect(response.status).toBe(400)
      expect(response.body).toMatchObject({ _tag: "InvalidRequestError" })
      expect((yield* request(path)).body).toMatchObject({ data: { id, experimental: { edit: { fields } } } })
    }
    expect((yield* request(path + "/reply", { decision: "once", experimental })).status).toBe(204)
    expect(yield* Fiber.join(fiber)).toEqual(experimental.answer)
    yield* permission.ask(input)
    expect((yield* request(path + "/reply", { decision: "once", experimental })).status).toBe(400)
    expect((yield* request(path + "/reply", { decision: "once" })).status).toBe(204)
  }).pipe(Effect.scoped),
)
