import { expect } from "bun:test"
import fs from "fs/promises"
import { Integration } from "@opencode/core/integration"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { Location } from "@opencode/schema/location"
import { AbsolutePath } from "@opencode/schema/schema"
import { Context, Effect, Scope } from "effect"
import { tmpdirScoped } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { ServerFetch } from "../src/fetch"
import { serveRoutes } from "./fixture/routes"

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

it.live("keeps secret form values out of replies, responses and stored form state", () =>
  Effect.gen(function* () {
    const handler = yield* ServerFetch.make({
      app: { version: "test" },
      database: { path: ":memory:" },
      fs: { filewatcher: false },
      models: { fetch: false },
    })
    const request = (path: string, method = "GET", body?: unknown) =>
      Effect.promise(async () => {
        const response = await handler(
          new Request(`http://opencode.local${path}`, {
            method,
            headers: { "content-type": "application/json" },
            body: body === undefined ? undefined : JSON.stringify(body),
          }),
        )
        const text = await response.text()
        return { status: response.status, text, json: text ? JSON.parse(text) : undefined }
      })
    const directory = yield* tmpdirScoped()
    const session = yield* request("/api/session", "POST", { location: { directory: directory.path } }).pipe(
      Effect.map((response) => (response.json as { data: { id: string } }).data.id),
    )
    const secret = "sk-server-test-never-echo-this"

    const form = yield* request(`/api/session/${session}/form`, "POST", {
      title: "API key",
      fields: [{ key: "secret", type: "secret", store: { integrationID: "acme" } }],
    })
    expect(form.status).toBe(200)
    const formID = (form.json as { data: { id: string } }).data.id

    const viaReply = yield* request(`/api/session/${session}/form/${formID}/reply`, "POST", {
      answer: { secret },
    })
    expect(viaReply.status).not.toBe(204)
    expect(viaReply.text).not.toContain(secret)

    const viaSecret = yield* request(`/api/session/${session}/form/${formID}/secret`, "POST", { value: secret })
    expect(viaSecret.status).not.toBe(200)
    expect(viaSecret.text).not.toContain(secret)

    const pending = yield* request(`/api/session/${session}/form`)
    expect(pending.status).toBe(200)
    expect(pending.text).toContain(formID)
    expect(pending.text).not.toContain(secret)
  }).pipe(Effect.scoped),
)

it.live("stores a secret through the write-only endpoint and returns only a credential reference", () =>
  Effect.gen(function* () {
    const directory = yield* tmpdirScoped("opencode-secret-form-")
    const server = yield* serveRoutes({
      password: "secret",
      database: { path: ":memory:" },
      models: { fetch: false },
      fs: { filewatcher: false },
      config: { directory: directory.path, project: false },
    })
    const location = Context.get(server.context, LocationServiceMap.Service).get(
      Location.Ref.make({ directory: AbsolutePath.make(directory.path) }),
    )
    const integrationID = Integration.ID.make("acme")
    const registration = yield* Scope.make()
    yield* Effect.gen(function* () {
      const integrations = yield* Integration.Service
      yield* integrations.transform((editor) => editor.update(integrationID, (integration) => {
        integration.name = "Acme"
      }))
    }).pipe(Effect.provide(location), Scope.provide(registration))

    const request = (method: "GET" | "POST", route: string, body?: unknown) =>
      Effect.promise(async () => {
        const response = await server.fetch(new Request(`http://opencode.local${route}`, {
          method,
          headers: {
            authorization: `Basic ${btoa("opencode:secret")}`,
            ...(body === undefined ? {} : { "content-type": "application/json" }),
          },
          body: body === undefined ? undefined : JSON.stringify(body),
        }))
        const text = await response.text()
        return { status: response.status, text, json: text ? JSON.parse(text) : undefined }
      })

    const session = yield* request("POST", "/api/session", { location: { directory: directory.path } }).pipe(
      Effect.map((response) => (response.json as { data: { id: string } }).data.id),
    )
    const form = yield* request("POST", `/api/session/${session}/form`, {
      title: "API key",
      fields: [{ key: "secret", type: "secret", store: { integrationID } }],
    })
    expect(form.status).toBe(200)
    const formID = (form.json as { data: { id: string } }).data.id
    const secret = "sk-write-only-server-secret"

    const submitted = yield* request("POST", `/api/session/${session}/form/${formID}/secret`, { value: secret })
    expect(submitted.status).toBe(200)
    const data = (submitted.json as { data: Record<string, string> }).data
    expect(data).toMatchObject({ type: "credential", label: "Acme", integrationID })
    expect(data.id).toMatch(/^cred_/)
    expect(submitted.text).not.toContain(secret)

    const detail = yield* request("GET", `/api/session/${session}/form/${formID}`)
    expect(detail.status).toBe(200)
    expect(detail.text).not.toContain(secret)
    expect(detail.json).toMatchObject({ data: { state: { status: "answered", answer: { secret: data } } } })

    const again = yield* request("POST", `/api/session/${session}/form/${formID}/secret`, { value: secret })
    expect(again.status).not.toBe(200)
    expect(again.text).not.toContain(secret)
  }).pipe(Effect.scoped),
)
