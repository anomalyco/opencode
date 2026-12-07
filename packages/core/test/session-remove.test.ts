import { describe, expect } from "bun:test"
import { sql } from "drizzle-orm"
import { Context, Effect, Layer, Scope } from "effect"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Database } from "@opencode/core/database/database"
import { Bus } from "@opencode/core/bus"
import { Form } from "@opencode/core/form"
import { Instance } from "@opencode/core/instance/service"
import { Location } from "@opencode/core/location"
import { Project } from "@opencode/core/project"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionExecution } from "@opencode/core/session/execution"
import { SessionModelTransport } from "@opencode/core/session/model-transport"
import { SessionProjector } from "@opencode/core/session/projector"
import { SessionStore } from "@opencode/core/session/store"
import { SessionEnvironment } from "@opencode/core/session/environment"
import { LocationServiceMap } from "@opencode/core/location-services"
import { testEffect } from "./lib/effect"
import { globalProjectNode } from "./lib/project"
import { offlineModels } from "./fixture/models"
import { tmpdirScoped } from "./fixture/tmpdir"

const closed: Session.ID[] = []
const transportScopes = new Set<Scope.Scope>()
const transport = Layer.effect(
  SessionModelTransport.Service,
  Effect.gen(function* () {
    const scope = yield* Scope.Scope
    transportScopes.add(scope)
    yield* Effect.addFinalizer(() => Effect.sync(() => transportScopes.delete(scope)))
    return SessionModelTransport.Service.of({
      bind: () => ({ execute: () => Effect.die("Unexpected WebSocket execution") }),
      close: (sessionID) => Effect.sync(() => closed.push(sessionID)),
      closeAll: Effect.void,
    })
  }),
)
const it = testEffect(
  AppNodeBuilder.build(
    LayerNode.group([
      Database.node,
      Bus.node,
      SessionProjector.node,
      SessionStore.node,
      SessionEnvironment.node,
      Session.node,
      Instance.node,
      LocationServiceMap.node,
    ]),
    [
      Project.node.replace(globalProjectNode),
      SessionExecution.node.replace(SessionExecution.noopLayer),
      SessionModelTransport.node.replace(transport),
      offlineModels,
    ],
  ),
)

describe("Session.remove", () => {
  it.effect("removes a session and its children", () =>
    Effect.gen(function* () {
      const temporary = yield* tmpdirScoped()
      const location = Location.Ref.make({ directory: AbsolutePath.make(temporary.path) })
      const session = yield* Session.Service
      const parent = yield* session.create({ location })
      const child = yield* session.create({ parentID: parent.id })
      yield* session.environment({ sessionID: parent.id, variables: { SESSION_ENV: "parent" } })
      yield* session.environment({ sessionID: child.id, variables: { SESSION_ENV: "child" } })
      const locations = yield* LocationServiceMap.Service
      yield* Effect.acquireRelease(locations.contextEffect(location), () => locations.invalidate(location))
      closed.length = 0

      yield* session.remove(parent.id)

      expect((yield* session.list()).data).toEqual([])
      expect(closed).toEqual([parent.id, child.id])
      const environments = yield* SessionEnvironment.Service
      expect(yield* environments.get(parent.id)).toBeUndefined()
      expect(yield* environments.get(child.id)).toBeUndefined()
      expect(yield* Effect.result(session.get(parent.id))).toMatchObject({ _tag: "Failure" })
      expect(yield* Effect.result(session.get(child.id))).toMatchObject({ _tag: "Failure" })
    }),
  )

  it.live("removes unloaded sessions and children without initializing an instance", () =>
    Effect.gen(function* () {
      const temporary = yield* tmpdirScoped()
      const sessions = yield* Session.Service
      const locations = yield* LocationServiceMap.Service
      const parent = yield* sessions.create({
        location: Location.Ref.make({ directory: AbsolutePath.make(temporary.path) }),
      })
      const child = yield* sessions.create({ parentID: parent.id })
      closed.length = 0
      expect(yield* locations.keys).toEqual([])

      yield* sessions.remove(parent.id)

      expect(closed).toEqual([parent.id, child.id])
      expect(transportScopes.size).toBe(1)
      expect(yield* locations.keys).toEqual([])
      expect((yield* sessions.list()).data).toEqual([])
    }),
  )

  it.effect("clears the pending forms a removed session owned", () =>
    Effect.gen(function* () {
      const temporary = yield* tmpdirScoped()
      const location = Location.Ref.make({ directory: AbsolutePath.make(temporary.path) })
      const session = yield* Session.Service
      const parent = yield* session.create({ location })
      const locations = yield* LocationServiceMap.Service
      const context = yield* Effect.acquireRelease(locations.contextEffect(location), () =>
        locations.invalidate(location),
      )
      const forms = Context.get(context, Form.Service)
      const form = yield* forms.create({
        sessionID: parent.id,
        title: "Answer before deletion",
        fields: [{ key: "answer", type: "string" }],
      })
      expect((yield* forms.list({ sessionID: parent.id })).map((item) => item.id)).toEqual([form.id])

      yield* session.remove(parent.id)

      expect(yield* forms.list({ sessionID: parent.id })).toEqual([])
    }),
  )

  it.effect("fails when the session does not exist", () =>
    Effect.gen(function* () {
      const session = yield* Session.Service
      const sessionID = Session.ID.make("ses_missing")

      expect(yield* Effect.result(session.remove(sessionID))).toMatchObject({
        _tag: "Failure",
        failure: { _tag: "Session.NotFoundError", sessionID },
      })
    }),
  )

  it.effect("deletes legacy pre-V2 session rows and cascading children when removing a session", () =>
    Effect.gen(function* () {
      const temporary = yield* tmpdirScoped()
      const location = Location.Ref.make({ directory: AbsolutePath.make(temporary.path) })
      const session = yield* Session.Service
      const database = yield* Database.Service
      const db = database.db
      const parent = yield* session.create({ location })
      const child = yield* session.create({ parentID: parent.id })
      const other = yield* session.create({ location })
      const now = 1_700_000_000_000

      const seedLegacy = (info: Session.Info) =>
        Effect.gen(function* () {
          const messageID = `msg_${info.id}`
          const partID = `prt_${info.id}`
          yield* db.run(sql`
            INSERT INTO session (id, project_id, parent_id, slug, directory, title, version, time_created, time_updated)
            VALUES (${info.id}, ${info.projectID}, ${info.parentID ?? null}, ${"legacy-slug"}, ${info.location.directory}, ${info.title ?? ""}, ${"1.19.5"}, ${now}, ${now})
          `)
          yield* db.run(sql`
            INSERT INTO message (id, session_id, time_created, time_updated, data)
            VALUES (${messageID}, ${info.id}, ${now}, ${now}, ${"{}"})
          `)
          yield* db.run(sql`
            INSERT INTO part (id, message_id, session_id, time_created, time_updated, data)
            VALUES (${partID}, ${messageID}, ${info.id}, ${now}, ${now}, ${"{}"})
          `)
          yield* db.run(sql`
            INSERT INTO todo (session_id, content, status, priority, position, time_created, time_updated)
            VALUES (${info.id}, ${"legacy todo"}, ${"pending"}, ${"medium"}, ${0}, ${now}, ${now})
          `)
          yield* db.run(sql`
            INSERT INTO session_share (session_id, id, secret, url, time_created, time_updated)
            VALUES (${info.id}, ${`shr_${info.id}`}, ${"secret"}, ${"https://example.test/share"}, ${now}, ${now})
          `)
        })

      // Recreate the pre-split V1 table layout alongside `session_v2`, matching an upgraded V1 -> V2 database.
      yield* db.run(sql`DROP TABLE IF EXISTS session_share`)
      yield* db.run(sql`DROP TABLE IF EXISTS todo`)
      yield* db.run(sql`DROP TABLE IF EXISTS part`)
      yield* db.run(sql`DROP TABLE IF EXISTS message`)
      yield* db.run(sql`DROP TABLE IF EXISTS session`)
      yield* db.run(sql`
        CREATE TABLE session (
          id text PRIMARY KEY,
          project_id text NOT NULL REFERENCES project(id) ON DELETE CASCADE,
          parent_id text,
          slug text NOT NULL,
          directory text NOT NULL,
          title text NOT NULL,
          version text NOT NULL,
          time_created integer NOT NULL,
          time_updated integer NOT NULL
        )
      `)
      yield* db.run(sql`
        CREATE TABLE message (
          id text PRIMARY KEY,
          session_id text NOT NULL REFERENCES session(id) ON DELETE CASCADE,
          time_created integer NOT NULL,
          time_updated integer NOT NULL,
          data text NOT NULL
        )
      `)
      yield* db.run(sql`
        CREATE TABLE part (
          id text PRIMARY KEY,
          message_id text NOT NULL REFERENCES message(id) ON DELETE CASCADE,
          session_id text NOT NULL,
          time_created integer NOT NULL,
          time_updated integer NOT NULL,
          data text NOT NULL
        )
      `)
      yield* db.run(sql`
        CREATE TABLE todo (
          session_id text NOT NULL REFERENCES session(id) ON DELETE CASCADE,
          content text NOT NULL,
          status text NOT NULL,
          priority text NOT NULL,
          position integer NOT NULL,
          time_created integer NOT NULL,
          time_updated integer NOT NULL,
          PRIMARY KEY(session_id, position)
        )
      `)
      yield* db.run(sql`
        CREATE TABLE session_share (
          session_id text PRIMARY KEY REFERENCES session(id) ON DELETE CASCADE,
          id text NOT NULL,
          secret text NOT NULL,
          url text NOT NULL,
          time_created integer NOT NULL,
          time_updated integer NOT NULL
        )
      `)

      yield* seedLegacy(parent)
      yield* seedLegacy(child)
      yield* seedLegacy(other)

      yield* session.remove(parent.id)

      const countFor = (sessionID: Session.ID) =>
        Effect.all({
          session: db
            .get<{ count: number }>(sql`SELECT COUNT(*) AS count FROM session WHERE id = ${sessionID}`)
            .pipe(Effect.map((row) => row?.count ?? 0)),
          message: db
            .get<{ count: number }>(sql`SELECT COUNT(*) AS count FROM message WHERE session_id = ${sessionID}`)
            .pipe(Effect.map((row) => row?.count ?? 0)),
          part: db
            .get<{ count: number }>(sql`SELECT COUNT(*) AS count FROM part WHERE session_id = ${sessionID}`)
            .pipe(Effect.map((row) => row?.count ?? 0)),
          todo: db
            .get<{ count: number }>(sql`SELECT COUNT(*) AS count FROM todo WHERE session_id = ${sessionID}`)
            .pipe(Effect.map((row) => row?.count ?? 0)),
          share: db
            .get<{ count: number }>(sql`SELECT COUNT(*) AS count FROM session_share WHERE session_id = ${sessionID}`)
            .pipe(Effect.map((row) => row?.count ?? 0)),
        })

      expect(yield* countFor(parent.id)).toEqual({ session: 0, message: 0, part: 0, todo: 0, share: 0 })
      expect(yield* countFor(child.id)).toEqual({ session: 0, message: 0, part: 0, todo: 0, share: 0 })
      expect(yield* countFor(other.id)).toEqual({ session: 1, message: 1, part: 1, todo: 1, share: 1 })
    }),
  )

  it.effect("removes a session cleanly when the legacy session table does not exist", () =>
    Effect.gen(function* () {
      const temporary = yield* tmpdirScoped()
      const location = Location.Ref.make({ directory: AbsolutePath.make(temporary.path) })
      const session = yield* Session.Service
      const database = yield* Database.Service
      const db = database.db
      const target = yield* session.create({ location })

      expect(
        yield* db.get(sql`SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'session'`),
      ).toBeUndefined()

      yield* session.remove(target.id)

      expect(yield* Effect.result(session.get(target.id))).toMatchObject({
        _tag: "Failure",
        failure: { _tag: "Session.NotFoundError", sessionID: target.id },
      })
    }),
  )
})
