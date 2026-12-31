import { expect } from "bun:test"
import fs from "fs/promises"
import path from "node:path"
import { Bus } from "@opencode/core/bus"
import { Agent } from "@opencode/core/agent"
import { Database } from "@opencode/core/database/database"
import { Model } from "@opencode/core/model"
import { Provider } from "@opencode/core/provider"
import { SessionDoorbell } from "@opencode/core/session/doorbell"
import { SessionEvent } from "@opencode/core/session/event"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionQuestion } from "@opencode/core/session/question"
import { Form } from "@opencode/core/form"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { Session } from "@opencode/core/session"
import { Location } from "@opencode/schema/location"
import { AbsolutePath } from "@opencode/schema/schema"
import { Context, Deferred, Effect, Fiber } from "effect"
import { serveRoutes } from "./fixture/routes"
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

const checkPeer = (renamed: boolean) =>
  Effect.gen(function* () {
    const root = yield* tmpdirScoped()
    const location = Location.Ref.make({ directory: AbsolutePath.make(path.join(root.path, "project")) })
    yield* Effect.promise(() => fs.mkdir(location.directory))
    const open = () =>
      serveRoutes({
        app: { version: "test" },
        database: { path: path.join(root.path, "questions.db") },
        config: { directory: root.path, project: false, claude: false },
        fs: { filewatcher: false, fff: false },
        models: { fetch: false },
      })
    const a = yield* open()
    const b = yield* open()
    const sessions = Context.get(a.context, Session.Service)
    const session = yield* sessions.create({ location })
    const other = yield* sessions.create({ location })
    const bus = Context.get(a.context, Bus.Service)
    const messageID = SessionMessage.ID.make("msg_question")
    yield* bus.publish(SessionEvent.Step.Started, {
      sessionID: session.id,
      assistantMessageID: messageID,
      agent: Agent.ID.make("build"),
      model: { id: Model.ID.make("model"), providerID: Provider.ID.make("provider") },
      started: 0,
    })
    const forms = yield* Form.Service.pipe(
      Effect.provide(Context.get(a.context, LocationServiceMap.Service).get(location)),
    )
    const tool = { messageID, id: "call_1" }
    const input = {
      sessionID: session.id,
      title: "Choose",
      fields: [{ type: "string", key: "q0", required: true }],
      metadata: { kind: "question", tool },
    } satisfies Form.CreateInput
    const local = yield* forms.create(input)
    const ready = yield* Deferred.make<Form.Info>()
    const off = yield* bus.listen((event) =>
      event.type === "form.created"
        ? Deferred.succeed(ready, (event.data as { form: Form.Info }).form).pipe(Effect.asVoid)
        : Effect.void,
    )
    yield* Effect.addFinalizer(() => off)
    const result = yield* forms
      .ask(input, { question: { messageID: tool.messageID, toolID: tool.id } })
      .pipe(Effect.forkScoped)
    const form = yield* Deferred.await(ready)
    // The synchronous listener runs inside the writer's transaction. Read on that
    // connection first so the independent reader observes a committed form.
    expect(yield* forms.get(form.id)).toEqual(form)
    const url = (id: string) => `http://opencode.local/api/session/${id}/form`
    const request = (route: string, body?: unknown) =>
      Effect.promise(() =>
        b.fetch(
          route,
          body === undefined
            ? {}
            : {
                method: "POST",
                headers: { "content-type": "application/json" },
                body: JSON.stringify(body),
              },
        ),
      )
    const list = url(session.id)
    expect(yield* Effect.promise(() => b.fetch(list).then((r) => r.json()))).toEqual({ data: [form] })
    expect(yield* Context.get(b.context, LocationServiceMap.Service).keys).toEqual([])
    const db = Context.get(a.context, Database.Service).db
    const reply = (id: string, answer: Form.Answer) => request(`${url(id)}/${form.id}/reply`, { answer })
    if (renamed) {
      yield* Effect.promise(() => fs.rename(location.directory, path.join(root.path, "renamed")))
      const second = {
        ...form,
        id: Form.ID.create(),
        metadata: { kind: "question", tool: { messageID, id: "call_2" } },
      }
      yield* SessionQuestion.create(db, second, messageID, "call_2")
      expect((yield* request(`${list}/${form.id}`)).status).toBe(200)
      expect((yield* Effect.promise(() => b.fetch(`${list}/${second.id}`, { method: "DELETE" }))).status).toBe(204)
      expect(yield* forms.state(second.id)).toEqual({ status: "cancelled" })
    }
    expect((yield* request(`${list}/${local.id}`)).status).toBe(404)
    // Client-supplied IDs remain local to a Location, even when a question is shared.
    const elsewhere = yield* tmpdirScoped()
    const separate = yield* sessions.create({
      location: Location.Ref.make({ directory: AbsolutePath.make(elsewhere.path) }),
    })
    const custom = { id: form.id, title: "Separate", fields: input.fields }
    expect((yield* request(url(other.id), custom)).status).toBe(renamed ? 404 : 409)
    expect((yield* request(url(separate.id), custom)).status).toBe(200)
    expect((yield* reply(separate.id, { q0: "unrelated" })).status).toBe(204)
    expect(yield* forms.state(form.id)).toEqual({ status: "pending" })
    expect((yield* reply(other.id, { q0: "yes" })).status).toBe(404)
    expect((yield* reply(session.id, { wrong: "yes" })).status).toBe(400)
    expect((yield* reply(session.id, { q0: "yes" })).status).toBe(204)
    expect((yield* reply(session.id, { q0: "no" })).status).toBe(409)
    expect(yield* Fiber.join(result)).toEqual({ status: "answered", answer: { q0: "yes" } })
    expect(yield* forms.list({ sessionID: session.id })).toEqual([local])
    if (renamed) return

    // The owner is still processing the answer. A peer may admit follow-ups without starting another drain.
    yield* SessionDoorbell.ring(db, session.id)
    yield* SessionDoorbell.claimAndTake(db, session.id, 0)
    const id = SessionMessage.ID.create()
    const prompt = `http://opencode.local/api/session/${session.id}/prompt`
    expect((yield* request(prompt, { id, text: "Follow up" })).status).toBe(200)
    expect((yield* request(prompt, { id, text: "Retry" })).status).toBe(200)
    expect(yield* sessions.inbox(session.id)).toMatchObject([{ id, payload: { text: "Follow up" } }])
    const peer = Context.get(b.context, Session.Service)
    expect((yield* peer.active).has(session.id)).toBe(false)
  }).pipe(Effect.scoped)

it.live("a cold peer sharing the database can answer a tool question but not a lookalike API form", () =>
  checkPeer(false),
)
it.live("a cold peer can answer and dismiss shared questions after the directory moves", () => checkPeer(true))
