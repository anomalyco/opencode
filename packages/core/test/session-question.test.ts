import { expect } from "bun:test"
import { eq, sql } from "drizzle-orm"
import { Context, Effect, Exit, Fiber, Layer } from "effect"
import { TestClock } from "effect/testing"
import path from "node:path"
import { Database } from "@opencode/core/database/database"
import { ProjectTable } from "@opencode/core/project/sql"
import { SessionQuestion } from "@opencode/core/session/question"
import { SessionTable } from "@opencode/core/session/sql"
import { Form } from "@opencode/core/form"
import { Location } from "@opencode/core/location"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Bus } from "@opencode/core/bus"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Project } from "@opencode/schema/project"
import { AbsolutePath } from "@opencode/schema/schema"
import { SessionID } from "@opencode/schema/session-id"
import { WorkspaceID } from "@opencode/schema/workspace-id"
import { Global } from "@opencode/util/global"
import { location } from "./fixture/location"
import { tmpdirScoped } from "./fixture/tmpdir"
import { TestDatabase } from "./lib/database"
import { it } from "./lib/effect"

const sessionID = SessionID.make("ses_question")
const directory = AbsolutePath.make("/project")
const form: Form.Info = {
  id: Form.ID.create(),
  sessionID,
  title: "Questions",
  fields: [{ key: "q0", type: "string", required: true }],
  metadata: { kind: "question", tool: { messageID: "msg_1", id: "call_1" } },
}
const answered = { status: "answered", answer: { q0: "yes" } } as const

const seed = Effect.fnUntraced(function* (db: Database.Interface["db"]) {
  yield* db.insert(ProjectTable).values({ id: Project.ID.global, worktree: directory, sandboxes: [] }).run()
  yield* db
    .insert(SessionTable)
    .values({ id: sessionID, project_id: Project.ID.global, directory, slug: "question", version: "test" })
    .run()
  yield* db.run(sql`insert into session_message (id, session_id, type, seq, data, time_created, time_updated)
    values ('msg_1', ${sessionID}, 'assistant', 1, '{}', 0, 0), ('msg_2', ${sessionID}, 'assistant', 2, '{}', 0, 0)`)
  expect(yield* SessionQuestion.create(db, form, "msg_1", "call_1")).toBe(true)
})

it.live("one answer wins across SQLite connections and session deletion removes the question", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    const open = Layer.build(Database.layer({ path: path.join(tmp.path, "questions.db") })).pipe(
      Effect.provideService(Global.Service, Global.make({ data: tmp.path })),
      Effect.map((services) => Context.get(services, Database.Service).db),
    )
    const a = yield* open
    const b = yield* open
    yield* seed(a)
    expect(SessionQuestion.owner(a)).not.toBe(SessionQuestion.owner(b))
    expect(yield* SessionQuestion.create(b, { ...form, id: Form.ID.create() }, "msg_1", "call_1")).toBe(false)
    expect(yield* SessionQuestion.list(b, sessionID)).toEqual([form])
    expect(yield* SessionQuestion.list(b, "ses_other")).toEqual([])
    expect(yield* SessionQuestion.find(b, sessionID, "msg_1", "call_1")).toMatchObject({ form, pid: process.pid })
    const results = yield* Effect.all(
      [SessionQuestion.settle(a, form.id, answered), SessionQuestion.settle(b, form.id, { status: "cancelled" })],
      { concurrency: "unbounded" },
    )
    expect(results.filter(Boolean)).toHaveLength(1)
    expect(yield* SessionQuestion.wait(a, form.id)).toEqual(results[0] ? answered : { status: "cancelled" })
    expect(yield* SessionQuestion.list(b)).toEqual([])
    expect(yield* SessionQuestion.recent(b, 0)).toMatchObject([
      { form, location: { directory }, settledBy: SessionQuestion.owner(results[0] ? a : b) },
    ])
    yield* b.delete(SessionTable).where(eq(SessionTable.id, sessionID)).run()
    expect(yield* SessionQuestion.wait(a, form.id)).toBeUndefined()
  }),
)

it.effect("keeps an answer until its original tool and turn complete", () =>
  Effect.gen(function* () {
    const db = (yield* Database.Service).db
    yield* seed(db)
    yield* TestClock.adjust("11 minutes")
    expect(yield* SessionQuestion.list(db)).toEqual([form])
    const wait = yield* SessionQuestion.wait(db, form.id).pipe(Effect.forkChild({ startImmediately: true }))
    yield* SessionQuestion.settle(db, form.id, answered)
    yield* TestClock.adjust("1 second")
    expect(yield* Fiber.join(wait)).toEqual(answered)
    yield* TestClock.adjust("11 minutes")
    expect(yield* SessionQuestion.get(db, form.id)).toMatchObject({ state: answered, pid: process.pid })
    yield* db.run(sql`insert into session_part (message_id, session_id, ordinal, call_id, type, data, time_created, time_updated)
      values ('msg_1', ${sessionID}, 0, 'call_1', 'tool', '{"state":{"status":"completed"}}', 0, 0)`)
    // A long-running follow-up still needs the ownership marker even after its answer expires.
    yield* db.update(SessionTable).set({ time_suspended: 0 }).run()
    expect(yield* SessionQuestion.list(db, sessionID)).toEqual([])
    expect(yield* SessionQuestion.get(db, form.id)).toMatchObject({ state: answered })
    expect(yield* SessionQuestion.active(db, sessionID)).toEqual({ owner: SessionQuestion.owner(db), pid: process.pid })
    yield* db.update(SessionTable).set({ time_suspended: null }).run()
    expect(yield* SessionQuestion.get(db, form.id)).toBeUndefined()
  }).pipe(Effect.provide(TestDatabase.layer)),
)

it.live("an open peer rejects a reply after the original server closes in the same process", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    const open = () =>
      Layer.build(Database.layer({ path: path.join(tmp.path, "questions.db") })).pipe(
        Effect.provideService(Global.Service, Global.make({ data: tmp.path })),
        Effect.map((services) => Context.get(services, Database.Service).db),
      )
    const peer = yield* open()
    yield* Effect.scoped(
      Effect.gen(function* () {
        const original = yield* open()
        yield* seed(original)
        yield* original.update(SessionTable).set({ time_suspended: 0 }).run()
        expect(yield* SessionQuestion.list(peer, sessionID)).toEqual([form])
        expect(yield* SessionQuestion.active(peer, sessionID)).toBeDefined()
      }),
    )
    expect(yield* SessionQuestion.settle(peer, form.id, answered)).toBe(false)
    expect(yield* SessionQuestion.active(peer, sessionID)).toBeUndefined()
    expect(yield* SessionQuestion.list(peer, sessionID)).toEqual([])
    expect((yield* SessionQuestion.get(peer, form.id))?.state.status).toBe("cancelled")
  }),
)

for (const status of ["error", "completed"]) {
  it.effect(`rejects a late reply when an older server already recorded tool ${status}`, () =>
    Effect.gen(function* () {
      const db = (yield* Database.Service).db
      yield* seed(db)
      // The form was read before another server's restart recovery closed the original call.
      expect(yield* SessionQuestion.list(db, sessionID)).toEqual([form])
      yield* db.run(sql`insert into session_part (message_id, session_id, ordinal, call_id, type, data, time_created, time_updated)
        values ('msg_1', ${sessionID}, 0, 'call_1', 'tool', ${JSON.stringify({ name: "question", executed: false, state: { status } })}, 0, 0)`)
      expect(yield* SessionQuestion.settle(db, form.id, answered)).toBe(false)
      expect(yield* SessionQuestion.recent(db, 0)).toMatchObject([
        { form, state: { status: "cancelled" }, settled: 0, settledBy: null },
      ])
      expect(yield* SessionQuestion.list(db, sessionID)).toEqual([])
      expect(yield* SessionQuestion.wait(db, form.id)).toEqual({ status: "cancelled" })
      expect((yield* SessionQuestion.get(db, form.id))?.state.status).toBe("cancelled")
      yield* TestClock.adjust("11 minutes")
      expect(yield* SessionQuestion.get(db, form.id)).toBeUndefined()
    }).pipe(Effect.provide(TestDatabase.layer)),
  )
}

it.effect("retains an unanswered call without a claim, ignoring unrelated and provider-executed tools", () =>
  Effect.gen(function* () {
    const db = (yield* Database.Service).db
    yield* seed(db)
    yield* db.run(sql`insert into session_part (message_id, session_id, ordinal, call_id, type, data, time_created, time_updated)
      values ('msg_1', ${sessionID}, 0, 'call_2', 'tool', '{"name":"question","state":{"status":"completed"}}', 0, 0),
             ('msg_2', ${sessionID}, 0, 'call_1', 'tool', '{"name":"question","state":{"status":"error"}}', 0, 0),
             ('msg_1', ${sessionID}, 1, 'call_1', 'tool', '{"name":"question","executed":true,"state":{"status":"error"}}', 0, 0)`)
    yield* TestClock.adjust("11 minutes")
    expect(yield* SessionQuestion.list(db, sessionID)).toEqual([form])
    yield* db.run(
      sql`update session_part set data = '{"name":"question","state":{"status":"running"}}' where ordinal = 1`,
    )
    expect((yield* SessionQuestion.get(db, form.id))?.state.status).toBe("pending")
    expect(yield* SessionQuestion.settle(db, form.id, answered)).toBe(true)
  }).pipe(Effect.provide(TestDatabase.layer)),
)

const shared = Effect.fnUntraced(function* () {
  const { db } = yield* Database.Service
  yield* seed(db)
  const services = yield* Layer.build(
    AppNodeBuilder.build(LayerNode.group([Bus.node, Form.node]), [
      Database.node.replace(Layer.succeed(Database.Service, { db, file: true })),
    ]),
  )
  const bus = Context.get(services, Bus.Service)
  const forms = Context.get(services, Form.Service)
  const id = Form.ID.create()
  const ask = forms.ask({ ...form, id }, { question: { messageID: "msg_2", toolID: "call_2" } })
  return { db, bus, forms, id, ask }
})

it.effect("session form lists only include shared questions from the current location", () =>
  Effect.gen(function* () {
    const { forms } = yield* shared()
    const list = (ref: Location.Ref) =>
      forms.list({ sessionID }).pipe(Effect.provideService(Location.Service, location(ref)))
    expect(yield* list(Location.Ref.make({ directory: AbsolutePath.make("/other") }))).toEqual([])
    expect(yield* list(Location.Ref.make({ directory, workspaceID: WorkspaceID.make("wrk_other") }))).toEqual([])
    expect(yield* list(Location.Ref.make({ directory }))).toEqual([form])
  }).pipe(Effect.provide(TestDatabase.layer)),
)

it.effect("shared questions use the canonical location of an imported session", () =>
  Effect.gen(function* () {
    const { db, forms } = yield* shared()
    const workspaceID = WorkspaceID.make("wrk_import")
    yield* db
      .update(SessionTable)
      .set({ directory: `${directory}/.`, workspace_id: workspaceID })
      .run()
    const here = location(Location.Ref.make({ directory, workspaceID }))
    expect(yield* forms.get(form.id).pipe(Effect.provideService(Location.Service, here))).toEqual(form)
    expect(yield* forms.list({ sessionID }).pipe(Effect.provideService(Location.Service, here))).toEqual([form])
  }).pipe(Effect.provide(TestDatabase.layer)),
)

it.effect("a failed question creation event leaves no pending form", () =>
  Effect.gen(function* () {
    const { db, bus, id, ask } = yield* shared()
    const off = yield* bus.listen((e) => (e.type === "form.created" ? Effect.die("listener failed") : Effect.void))
    yield* Effect.addFinalizer(() => off)
    expect(Exit.isFailure(yield* Effect.exit(ask))).toBe(true)
    expect(yield* SessionQuestion.get(db, id)).toBeUndefined()
  }).pipe(Effect.provide(TestDatabase.layer)),
)

it.effect("a failed answer event keeps the original question pending for retry", () =>
  Effect.gen(function* () {
    const { db, bus, forms } = yield* shared()
    const off = yield* bus.listen((e) => (e.type === "form.replied" ? Effect.die("listener failed") : Effect.void))
    const reply = forms.reply({ id: form.id, answer: answered.answer })
    expect(Exit.isFailure(yield* Effect.exit(reply))).toBe(true)
    yield* off
    expect((yield* SessionQuestion.get(db, form.id))?.state).toEqual({ status: "pending" })
    yield* reply
    expect(yield* forms.state(form.id)).toEqual(answered)
  }).pipe(Effect.provide(TestDatabase.layer)),
)

it.effect("answering locally wakes the question without waiting for a peer poll", () =>
  Effect.gen(function* () {
    const { bus, forms, id, ask } = yield* shared()
    const created: Form.ID[] = []
    const off = yield* bus.listen((event) =>
      Effect.gen(function* () {
        if (event.type === "form.created") created.push(...(yield* forms.list()).map((item) => item.id))
      }),
    )
    yield* Effect.addFinalizer(() => off)
    const waiting = yield* ask.pipe(Effect.forkChild({ startImmediately: true }))
    yield* TestClock.adjust("1 millis")
    expect(created).toEqual([id])
    yield* forms.reply({ id, answer: answered.answer })
    yield* TestClock.adjust("1 millis")
    expect(waiting.pollUnsafe()).toBeDefined()
    expect(yield* Fiber.join(waiting)).toEqual(answered)
  }).pipe(Effect.provide(TestDatabase.layer)),
)

it.effect("when a peer deletes the session the original waiter publishes one cancellation", () =>
  Effect.gen(function* () {
    const { db, bus, id, ask } = yield* shared()
    const cancelled: unknown[] = []
    const off = yield* bus.listen((event) =>
      Effect.sync(() => {
        if (event.type === "form.cancelled") cancelled.push(event.data)
      }),
    )
    yield* Effect.addFinalizer(() => off)
    const waiting = yield* ask.pipe(Effect.forkChild({ startImmediately: true }))
    yield* TestClock.adjust("1 millis")
    yield* db.delete(SessionTable).where(eq(SessionTable.id, sessionID)).run()
    yield* TestClock.adjust("1 second")
    expect(yield* Fiber.join(waiting)).toMatchObject({ status: "cancelled" })
    expect(cancelled).toEqual([{ id, sessionID }])
  }).pipe(Effect.provide(TestDatabase.layer)),
)
