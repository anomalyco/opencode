import { describe, expect } from "bun:test"
import Sqlite from "bun:sqlite"
import { join } from "node:path"
import { and, eq, gte, sql } from "drizzle-orm"
import { Cause, Effect, Exit, Layer } from "effect"
import { Database } from "@opencode/core/database/database"
import { sqliteLayer } from "@opencode/core/database/sqlite.workerd"
import { ProjectTable } from "@opencode/core/project/sql"
import { MessageDecodeError } from "@opencode/core/session/error"
import { Instructions } from "@opencode/core/instructions/index"
import { SessionHistory } from "@opencode/core/session/history"
import {
  InstructionStateTable,
  LegacyBlobTable,
  SessionMessageTable,
  SessionPartTable,
  SessionTable,
} from "@opencode/core/session/sql"
import { Agent } from "@opencode/schema/agent"
import { Model } from "@opencode/schema/model"
import { Project } from "@opencode/schema/project"
import { Provider } from "@opencode/schema/provider"
import { AbsolutePath } from "@opencode/schema/schema"
import { Session } from "@opencode/schema/session"
import { SessionMessage } from "@opencode/schema/session-message"
import { makeDurableObjectStorage } from "./fixture/durable-object-storage"
import { tempGlobalLayer } from "./fixture/global"
import { withTempDir } from "./fixture/tmpdir"
import { TestDatabase } from "./lib/database"
import { it, testEffect } from "./lib/effect"

type Db = Database.Interface["db"]

const dbIt = testEffect(TestDatabase.layer)
const model = { providerID: Provider.ID.make("anthropic"), id: Model.ID.make("claude-sonnet-4-5") }
const agent = Agent.ID.make("build")
const directory = AbsolutePath.make("/project")
const baseTime = 1_700_000_000_000

const seedSession = (db: Db, rawID = "ses_hist_1") =>
  Effect.gen(function* () {
    const id = Session.ID.make(rawID)
    yield* db
      .insert(ProjectTable)
      .values({ id: Project.ID.global, worktree: directory, sandboxes: [] })
      .onConflictDoNothing()
      .run()
    yield* db
      .insert(SessionTable)
      .values({
        id,
        project_id: Project.ID.global,
        slug: "history-test",
        directory,
        version: "test",
        time_created: baseTime,
        time_updated: baseTime,
      })
      .run()
    return id
  })

const addUser = (db: Db, sessionID: Session.ID, seq: number, text: string, rawID = `msg_${sessionID}_${seq}`) => {
  const id = SessionMessage.ID.make(rawID)
  return db
    .insert(SessionMessageTable)
    .values({
      id,
      session_id: sessionID,
      type: "user",
      seq,
      time_created: baseTime + seq,
      data: { text, time: { created: baseTime + seq } },
    })
    .run()
    .pipe(Effect.as(id))
}

const addAssistant = (db: Db, sessionID: Session.ID, seq: number, text: string, rawID = `msg_${sessionID}_${seq}`) =>
  Effect.gen(function* () {
    const id = SessionMessage.ID.make(rawID)
    const created = baseTime + seq
    yield* db
      .insert(SessionMessageTable)
      .values({
        id,
        session_id: sessionID,
        type: "assistant",
        seq,
        time_created: created,
        data: { agent, model, content: [], finish: "stop", time: { created, completed: created + 1 } },
      })
      .run()
    yield* db
      .insert(SessionPartTable)
      .values({
        message_id: id,
        session_id: sessionID,
        ordinal: 0,
        type: "text",
        call_id: null,
        time_created: created,
        time_updated: created,
        data: { type: "text", text },
      })
      .run()
    return id
  })

const loadCached = (db: Db, sessionID: Session.ID, boundary: SessionHistory.Boundary = "local") =>
  SessionHistory.entriesForRunner(db, sessionID, undefined, boundary).pipe(
    Effect.map((result) => result.entries.map((entry) => entry.message)),
  )

const watchedIDs = (db: Db) =>
  db
    .all<{ session_id: string }>(sql`SELECT session_id FROM session_history_watch ORDER BY session_id`)
    .pipe(Effect.map((rows) => rows.map((row) => row.session_id)))

describe("SessionHistory cache", () => {
  dbIt.effect("reuses decoded messages across appends without touching sqlite_master", () =>
    Effect.gen(function* () {
      const { db } = yield* Database.Service
      const sessionID = yield* seedSession(db)
      yield* addUser(db, sessionID, 0, "first")
      yield* addAssistant(db, sessionID, 1, "reply 1")

      const schemaBefore = yield* db.all(sql`SELECT type, name FROM sqlite_master ORDER BY type, name`)
      const first = yield* SessionHistory.entriesForRunner(db, sessionID, undefined, { ref: model })
      const schemaAfter = yield* db.all(sql`SELECT type, name FROM sqlite_master ORDER BY type, name`)
      expect(schemaAfter).toEqual(schemaBefore)

      // Append a new assistant row and edit its part above the cached watermark.
      const thirdID = yield* addAssistant(db, sessionID, 2, "draft")
      yield* db
        .update(SessionPartTable)
        .set({ data: { type: "text", text: "reply 2" } })
        .where(and(eq(SessionPartTable.message_id, thirdID), eq(SessionPartTable.ordinal, 0)))
        .run()

      const second = yield* SessionHistory.entriesForRunner(db, sessionID, undefined, { ref: model })
      expect(second.entries).not.toBe(first.entries)
      expect(second.entries).toHaveLength(3)
      expect(second.entries[0]?.message).toBe(first.entries[0]?.message)
      expect(second.entries[1]?.message).toBe(first.entries[1]?.message)
      expect(second.entries[2]?.message).toMatchObject({
        type: "assistant",
        content: [{ type: "text", text: "reply 2" }],
      })

      // `preview` shares the same cached entries, while `load` returns fresh objects for external callers.
      const viaPreview = yield* SessionHistory.preview(db, sessionID, Instructions.combine([]), "latest")
      expect(viaPreview.messages[0]).toBe(first.entries[0]?.message)
      expect(viaPreview.messages[2]).toBe(second.entries[2]?.message)
      const viaLoad = yield* SessionHistory.load(db, sessionID, "latest")
      expect(viaLoad[0]).not.toBe(first.entries[0]?.message)
      expect(viaLoad[0]).toEqual(first.entries[0]?.message)
    }),
  )

  dbIt.effect("invalidates only from the modified message sequence on update, delete, and earlier insert", () =>
    Effect.gen(function* () {
      const { db } = yield* Database.Service
      const sessionID = yield* seedSession(db)
      yield* addUser(db, sessionID, 5, "zero")
      const mid = yield* addUser(db, sessionID, 6, "one")
      yield* addUser(db, sessionID, 7, "two")

      const initial = yield* loadCached(db, sessionID)

      yield* db
        .update(SessionMessageTable)
        .set({ data: { text: "one-edited", time: { created: baseTime + 6 } } })
        .where(eq(SessionMessageTable.id, mid))
        .run()
      const afterUpdate = yield* loadCached(db, sessionID)
      expect(afterUpdate[0]).toBe(initial[0])
      expect(afterUpdate[1]).toMatchObject({ type: "user", text: "one-edited" })
      expect(afterUpdate[2]).toMatchObject({ type: "user", text: "two" })

      // Revert-style delete keeps earlier rows cached.
      yield* db
        .delete(SessionMessageTable)
        .where(and(eq(SessionMessageTable.session_id, sessionID), gte(SessionMessageTable.seq, 7)))
        .run()
      const afterDelete = yield* loadCached(db, sessionID)
      expect(afterDelete).toHaveLength(2)
      expect(afterDelete[0]).toBe(initial[0])
      expect(afterDelete[1]).toBe(afterUpdate[1])

      // Inserting before the first cached seq reloads from the start.
      yield* addUser(db, sessionID, 2, "earlier")
      const afterInsert = yield* loadCached(db, sessionID)
      expect(afterInsert.map((m) => (m.type === "user" ? m.text : ""))).toEqual(["earlier", "zero", "one-edited"])
    }),
  )

  dbIt.effect("invalidates when a session is cascade-deleted or a message moves between sessions", () =>
    Effect.gen(function* () {
      const { db } = yield* Database.Service
      const a = yield* seedSession(db, "ses_hist_a")
      const b = yield* seedSession(db, "ses_hist_b")
      const moved = yield* addUser(db, a, 0, "from-a")
      yield* addUser(db, b, 1, "in-b")

      expect(yield* loadCached(db, a)).toHaveLength(1)
      expect(yield* loadCached(db, b)).toHaveLength(1)

      yield* db.update(SessionMessageTable).set({ session_id: b }).where(eq(SessionMessageTable.id, moved)).run()
      expect(yield* loadCached(db, a)).toEqual([])
      expect((yield* loadCached(db, b)).map((m) => (m.type === "user" ? m.text : ""))).toEqual(["from-a", "in-b"])

      yield* db.delete(SessionTable).where(eq(SessionTable.id, b)).run()
      expect(yield* loadCached(db, b)).toEqual([])
      expect(yield* watchedIDs(db)).toEqual([])
    }),
  )

  dbIt.effect("invalidates when parts of a cached assistant message are inserted, updated, or deleted", () =>
    Effect.gen(function* () {
      const { db } = yield* Database.Service
      const sessionID = yield* seedSession(db)
      yield* addUser(db, sessionID, 0, "prompt")
      const assistantID = yield* addAssistant(db, sessionID, 1, "v1")

      const initial = yield* loadCached(db, sessionID)

      yield* db
        .insert(SessionPartTable)
        .values({
          message_id: assistantID,
          session_id: sessionID,
          ordinal: 1,
          type: "text",
          call_id: null,
          time_created: baseTime,
          time_updated: baseTime,
          data: { type: "text", text: "extra" },
        })
        .run()
      const afterInsert = yield* loadCached(db, sessionID)
      expect(afterInsert[0]).toBe(initial[0])
      expect(afterInsert[1]).toMatchObject({
        type: "assistant",
        content: [
          { type: "text", text: "v1" },
          { type: "text", text: "extra" },
        ],
      })

      yield* db
        .update(SessionPartTable)
        .set({ data: { type: "text", text: "v2" } })
        .where(and(eq(SessionPartTable.message_id, assistantID), eq(SessionPartTable.ordinal, 0)))
        .run()
      const afterUpdate = yield* loadCached(db, sessionID)
      expect(afterUpdate[0]).toBe(initial[0])
      expect(afterUpdate[1]).toMatchObject({
        type: "assistant",
        content: [
          { type: "text", text: "v2" },
          { type: "text", text: "extra" },
        ],
      })

      yield* db
        .delete(SessionPartTable)
        .where(and(eq(SessionPartTable.message_id, assistantID), eq(SessionPartTable.ordinal, 1)))
        .run()
      const afterDelete = yield* loadCached(db, sessionID)
      expect(afterDelete[0]).toBe(initial[0])
      expect(afterDelete[1]).toMatchObject({ type: "assistant", content: [{ type: "text", text: "v2" }] })
    }),
  )

  dbIt.effect("stays consistent across rolled-back writes and reads inside outer transactions", () =>
    Effect.gen(function* () {
      const { db } = yield* Database.Service
      const sessionID = yield* seedSession(db)
      const firstID = yield* addUser(db, sessionID, 0, "committed")
      const initial = yield* loadCached(db, sessionID)

      const rolledBack = yield* db
        .transaction(() =>
          Effect.gen(function* () {
            yield* db
              .update(SessionMessageTable)
              .set({ data: { text: "uncommitted-edit", time: { created: baseTime } } })
              .where(eq(SessionMessageTable.id, firstID))
              .run()
            yield* addUser(db, sessionID, 1, "uncommitted-new")
            const inside = yield* loadCached(db, sessionID)
            expect(inside.map((m) => (m.type === "user" ? m.text : ""))).toEqual([
              "uncommitted-edit",
              "uncommitted-new",
            ])
            return yield* Effect.fail("abort" as const)
          }),
        )
        .pipe(Effect.flip)
      expect(rolledBack).toBe("abort")

      const after = yield* loadCached(db, sessionID)
      expect(after).toHaveLength(1)
      expect(after[0]).toBe(initial[0])
    }),
  )

  dbIt.effect("recovers cleanly when the first read fails and rolls back TEMP setup", () =>
    Effect.gen(function* () {
      const { db } = yield* Database.Service
      const sessionID = yield* seedSession(db)
      const badID = yield* addUser(db, sessionID, 0, "ok")
      yield* db
        .update(SessionMessageTable)
        .set({ data: sql`json('{}')` })
        .where(eq(SessionMessageTable.id, badID))
        .run()

      const failed = yield* loadCached(db, sessionID).pipe(Effect.exit)
      expect(
        Exit.isFailure(failed) &&
          failed.cause.reasons.some((r) => Cause.isDieReason(r) && r.defect instanceof MessageDecodeError),
      ).toBe(true)

      yield* db
        .update(SessionMessageTable)
        .set({ data: { text: "fixed", time: { created: baseTime } } })
        .where(eq(SessionMessageTable.id, badID))
        .run()
      const first = yield* loadCached(db, sessionID)
      const second = yield* loadCached(db, sessionID)
      expect(first[0]).toMatchObject({ type: "user", text: "fixed" })
      expect(second[0]).toBe(first[0])
    }),
  )

  dbIt.effect("caches compaction recentText, refreshes it when kept rows change, and advances on new compaction", () =>
    Effect.gen(function* () {
      const { db } = yield* Database.Service
      const sessionID = yield* seedSession(db)
      const keptID = yield* addUser(db, sessionID, 0, "kept v1")
      yield* db
        .insert(SessionMessageTable)
        .values({
          id: SessionMessage.ID.make("msg_ckpt_1"),
          session_id: sessionID,
          type: "compaction",
          seq: 1,
          time_created: baseTime + 1,
          data: {
            status: "completed",
            reason: "auto",
            summary: "summary 1",
            metadata: { keepID: keptID },
            time: { created: baseTime + 1 },
          },
        })
        .run()
      yield* addUser(db, sessionID, 2, "after 1")

      const first = yield* loadCached(db, sessionID)
      expect(first[0]).toMatchObject({ type: "compaction", metadata: { recent: "[User]: kept v1" } })

      yield* addUser(db, sessionID, 3, "after 2")
      const second = yield* loadCached(db, sessionID)
      expect(second[0]).toMatchObject({ type: "compaction", metadata: { recent: "[User]: kept v1" } })
      expect(second[1]).toBe(first[1])

      // Editing a kept message before the compaction lowers the watermark below the compaction and rebuilds recentText.
      yield* db
        .update(SessionMessageTable)
        .set({ data: { text: "kept v2", time: { created: baseTime } } })
        .where(eq(SessionMessageTable.id, keptID))
        .run()
      const third = yield* loadCached(db, sessionID)
      expect(third[0]).toMatchObject({ type: "compaction", metadata: { recent: "[User]: kept v2" } })

      // A newer compaction advances the cached window.
      yield* db
        .insert(SessionMessageTable)
        .values({
          id: SessionMessage.ID.make("msg_ckpt_2"),
          session_id: sessionID,
          type: "compaction",
          seq: 4,
          time_created: baseTime + 4,
          data: { status: "completed", reason: "auto", summary: "summary 2", time: { created: baseTime + 4 } },
        })
        .run()
      const fourth = yield* loadCached(db, sessionID)
      expect(fourth).toHaveLength(1)
      expect(fourth[0]).toMatchObject({ type: "compaction", summary: "summary 2" })
    }),
  )

  dbIt.effect("keys cached recent text on stored attachment paths and shares them with preview", () =>
    Effect.gen(function* () {
      const { db } = yield* Database.Service
      const sessionID = yield* seedSession(db)
      const hash = "b".repeat(64)
      const keptID = SessionMessage.ID.make("msg_kept_media")
      yield* db
        .insert(SessionMessageTable)
        .values({
          id: keptID,
          session_id: sessionID,
          type: "user",
          seq: 0,
          time_created: baseTime,
          data: {
            text: "see this",
            files: [{ uri: `media:${hash}`, mime: "image/png", name: "shot.png", source: { type: "inline" } }],
            time: { created: baseTime },
          },
        })
        .run()
      yield* db
        .insert(SessionMessageTable)
        .values({
          id: SessionMessage.ID.make("msg_ckpt_media"),
          session_id: sessionID,
          type: "compaction",
          seq: 1,
          time_created: baseTime + 1,
          data: {
            status: "completed",
            reason: "auto",
            summary: "summary",
            metadata: { keepID: keptID },
            time: { created: baseTime + 1 },
          },
        })
        .run()
      yield* addUser(db, sessionID, 2, "after")

      const saved = `/blobs/${hash}`
      const storedPath = () => saved
      const named = `[User]: see this\n[Attached image/png: shot.png, saved read-only at "${saved}"]`
      const plain = "[User]: see this\n[Attached image/png: shot.png]"

      const runner = yield* SessionHistory.entriesForRunner(db, sessionID, undefined, "local", storedPath)
      expect(runner.entries[0]?.message).toMatchObject({ type: "compaction", metadata: { recent: named } })
      const viaPreview = yield* SessionHistory.preview(db, sessionID, Instructions.combine([]), "local", storedPath)
      expect(viaPreview.messages[0]).toMatchObject({ type: "compaction", metadata: { recent: named } })

      // Reads without `storedPath` rebuild the text instead of reusing the cached annotated version.
      expect(
        (yield* SessionHistory.preview(db, sessionID, Instructions.combine([]), "local")).messages[0],
      ).toMatchObject({ type: "compaction", metadata: { recent: plain } })
      const plainRunner = yield* SessionHistory.entriesForRunner(db, sessionID, undefined, "local")
      expect(plainRunner.entries[0]?.message).toMatchObject({ type: "compaction", metadata: { recent: plain } })

      // And a read without `storedPath` does not poison the cached text for one that needs it.
      const again = yield* SessionHistory.entriesForRunner(db, sessionID, undefined, "local", storedPath)
      expect(again.entries[0]?.message).toMatchObject({ type: "compaction", metadata: { recent: named } })

      // A missing stored file is left unnamed when the recent text is rebuilt.
      yield* SessionHistory.evict(db, sessionID)
      const missing = yield* SessionHistory.preview(db, sessionID, Instructions.combine([]), "local", () => undefined)
      expect(missing.messages[0]).toMatchObject({ type: "compaction", metadata: { recent: plain } })
    }),
  )

  dbIt.effect("re-evaluates instruction epoch filtering on cached reads", () =>
    Effect.gen(function* () {
      const { db } = yield* Database.Service
      const sessionID = yield* seedSession(db)
      yield* db
        .insert(InstructionStateTable)
        .values({ session_id: sessionID, epoch_start: 0, through_seq: 0, initial_values: {}, current_values: {} })
        .run()
      yield* db
        .insert(SessionMessageTable)
        .values({
          id: SessionMessage.ID.make("msg_sys_1"),
          session_id: sessionID,
          type: "system",
          seq: 1,
          time_created: baseTime + 1,
          data: { text: "update", metadata: { notice: "instructions" }, time: { created: baseTime + 1 } },
        })
        .run()
      yield* addUser(db, sessionID, 2, "hello")

      const before = yield* loadCached(db, sessionID)
      expect(before).toHaveLength(2)

      yield* db
        .update(InstructionStateTable)
        .set({ epoch_start: 2 })
        .where(eq(InstructionStateTable.session_id, sessionID))
        .run()
      const after = yield* loadCached(db, sessionID)
      expect(after).toHaveLength(1)
      expect(after[0]).toBe(before[1])
    }),
  )

  dbIt.effect("re-hydrates media blob refs on every read while keeping sibling rows cached", () =>
    Effect.gen(function* () {
      const { db } = yield* Database.Service
      const sessionID = yield* seedSession(db)
      const hash = "a".repeat(64)
      const bytes = Buffer.from("png-bytes")
      yield* db
        .insert(LegacyBlobTable)
        .values({ hash, mime: "image/png", bytes: bytes.length, data: bytes, time_created: baseTime })
        .run()
      yield* addUser(db, sessionID, 0, "plain")
      yield* db
        .insert(SessionMessageTable)
        .values({
          id: SessionMessage.ID.make("msg_with_blob"),
          session_id: sessionID,
          type: "user",
          seq: 1,
          time_created: baseTime + 1,
          data: {
            text: "see image",
            files: [{ uri: `media:${hash}`, mime: "image/png", name: "shot.png", source: { type: "inline" } }],
            time: { created: baseTime + 1 },
          },
        })
        .run()

      const first = yield* loadCached(db, sessionID)
      expect(first[1]).toMatchObject({ type: "user", files: [{ data: bytes.toString("base64"), mime: "image/png" }] })

      yield* db.delete(LegacyBlobTable).where(eq(LegacyBlobTable.hash, hash)).run()
      const second = yield* loadCached(db, sessionID)
      expect(second[0]).toBe(first[0])
      expect(second[1]).toMatchObject({
        type: "user",
        files: [
          {
            data: Buffer.from("[media unavailable: shot.png (image/png)]").toString("base64"),
            mime: "text/plain",
          },
        ],
      })
    }),
  )

  dbIt.effect("preview reads without populating the cache, and evict drops cached entries and watch rows", () =>
    Effect.gen(function* () {
      const { db } = yield* Database.Service
      const sessionID = yield* seedSession(db)
      yield* addUser(db, sessionID, 0, "hello")

      // Evicting an uncached session before any cache setup is a no-op.
      yield* SessionHistory.evict(db, sessionID)

      // Preview on an idle session does not install the watch table or cache messages.
      const p1 = yield* SessionHistory.preview(db, sessionID, Instructions.combine([]), "local")
      const p2 = yield* SessionHistory.preview(db, sessionID, Instructions.combine([]), "local")
      expect(p2.messages[0]).not.toBe(p1.messages[0])
      expect(yield* db.all(sql`SELECT name FROM sqlite_temp_master WHERE name = 'session_history_watch'`)).toEqual([])

      // Once a runner read caches the session, preview reuses it, and evict clears it.
      const cached = yield* loadCached(db, sessionID)
      expect(yield* watchedIDs(db)).toEqual([sessionID])
      const p3 = yield* SessionHistory.preview(db, sessionID, Instructions.combine([]), "local")
      expect(p3.messages[0]).toBe(cached[0])

      // Previewing a second idle session still does not cache it.
      const other = yield* seedSession(db, "ses_hist_idle")
      yield* addUser(db, other, 0, "idle")
      yield* SessionHistory.preview(db, other, Instructions.combine([]), "local")
      expect(yield* watchedIDs(db)).toEqual([sessionID])

      yield* SessionHistory.evict(db, sessionID)
      expect(yield* watchedIDs(db)).toEqual([])
      const after = yield* loadCached(db, sessionID)
      expect(after[0]).not.toBe(cached[0])
    }),
  )

  dbIt.effect("evicts least-recently-used sessions and skips oversized sessions", () =>
    Effect.gen(function* () {
      expect(SessionHistory.CACHE_LIMIT).toBe(64 * 1024 * 1024)
      const { db } = yield* Database.Service
      const a = yield* seedSession(db, "ses_lru_a")
      const b = yield* seedSession(db, "ses_lru_b")
      const c = yield* seedSession(db, "ses_lru_c")
      const huge = yield* seedSession(db, "ses_lru_huge")
      const chunk = "x".repeat(700) // ~740 B JSON + 1,024 B overhead ≈ 1,760 B per session
      yield* addUser(db, a, 0, chunk)
      yield* addUser(db, b, 0, chunk)
      yield* addUser(db, c, 0, chunk)
      yield* addUser(db, huge, 0, "x".repeat(3000))

      const load = (id: Session.ID) => loadCached(db, id).pipe(Effect.provideService(SessionHistory.CacheLimit, 3800))

      const a1 = yield* load(a)
      const b1 = yield* load(b)
      // Touch `a` so `b` becomes least recently used.
      expect((yield* load(a))[0]).toBe(a1[0])
      const c1 = yield* load(c)
      expect(yield* watchedIDs(db)).toEqual([a, c])

      // Oversized session is returned without being cached or evicting `a` and `c`.
      const h1 = yield* load(huge)
      const h2 = yield* load(huge)
      expect(h2[0]).not.toBe(h1[0])
      expect(yield* watchedIDs(db)).toEqual([a, c])
      expect((yield* load(a))[0]).toBe(a1[0])
      expect((yield* load(c))[0]).toBe(c1[0])

      // `b` was evicted, so loading it decodes a fresh object.
      expect((yield* load(b))[0]).not.toBe(b1[0])
    }),
  )

  it.live("invalidates on writes from another SQLite connection and reads during an external write lock", () =>
    withTempDir((tmp) =>
      Effect.scoped(
        Effect.gen(function* () {
          const file = join(tmp.path, "shared.db")
          const layer = Database.layer({ path: file }).pipe(Layer.provide(tempGlobalLayer))
          const ctx = yield* Layer.build(layer)
          const { db } = yield* Database.Service.pipe(Effect.provide(ctx))
          const sessionID = yield* seedSession(db)
          const msgID = yield* addUser(db, sessionID, 0, "before")

          const first = yield* SessionHistory.entriesForRunner(db, sessionID, undefined, "local")
          expect(first.entries[0]?.message).toMatchObject({ type: "user", text: "before" })

          const other = yield* Effect.acquireRelease(
            Effect.sync(() => new Sqlite(file)),
            (conn) => Effect.sync(() => conn.close()),
          )
          other.run("UPDATE session_message SET data = ? WHERE id = ?", [
            JSON.stringify({ text: "from-other", time: { created: baseTime } }),
            msgID,
          ])

          // Hold the write lock on `main` from the other connection while reading and updating the TEMP watch table.
          other.run("BEGIN IMMEDIATE")
          const second = yield* SessionHistory.entriesForRunner(db, sessionID, undefined, "local").pipe(
            Effect.ensuring(Effect.sync(() => other.run("ROLLBACK"))),
          )
          expect(second.entries[0]?.message).toMatchObject({ type: "user", text: "from-other" })
        }),
      ),
    ),
  )

  it.live("skips TEMP DDL and PRAGMAs on native-transaction (workerd) clients", () =>
    Effect.scoped(
      Effect.gen(function* () {
        const storage = makeDurableObjectStorage()
        const queries: Array<string> = []
        const exec = storage.sql.exec.bind(storage.sql)
        storage.sql.exec = (query, ...bindings) => {
          queries.push(query)
          return exec(query, ...bindings)
        }
        const layer = Database.layerFromClient.pipe(Layer.provide([sqliteLayer({ storage }), tempGlobalLayer]))
        const ctx = yield* Layer.build(layer)
        const { db } = yield* Database.Service.pipe(Effect.provide(ctx))
        const sessionID = yield* seedSession(db)
        yield* addUser(db, sessionID, 0, "hello")
        queries.length = 0

        const loaded = yield* SessionHistory.load(db, sessionID, "local")
        const runner = yield* SessionHistory.entriesForRunner(db, sessionID, undefined, "local")
        expect(loaded).toHaveLength(1)
        expect(runner.entries).toHaveLength(1)
        expect(queries.some((q) => /data_version|session_history_watch/i.test(q))).toBe(false)
      }),
    ),
  )
})
