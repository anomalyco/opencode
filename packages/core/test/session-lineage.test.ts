import { describe, expect } from "bun:test"
import { eq, sql } from "drizzle-orm"
import { DateTime, Effect, Exit, Schema } from "effect"
import { Agent } from "@opencode/core/agent"
import { Bus } from "@opencode/core/bus"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { EventSequenceTable } from "@opencode/core/event/sql"
import { Model } from "@opencode/core/model"
import { Money } from "@opencode/schema/money"
import { Project } from "@opencode/core/project"
import { ProjectTable } from "@opencode/core/project/sql"
import { Provider } from "@opencode/core/provider"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionEvent } from "@opencode/core/session/event"
import { SessionHistory } from "@opencode/core/session/history"
import { SessionLineage } from "@opencode/core/session/lineage"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionProjector } from "@opencode/core/session/projector"
import { SessionSearch } from "@opencode/core/session/search"
import { SessionSearchIndex } from "@opencode/core/session/search-index"
import { SessionHistoryBaseTable, SessionMessageTable, SessionPartTable, SessionTable } from "@opencode/core/session/sql"
import { SessionStats } from "@opencode/core/session/stats"
import { SessionStore } from "@opencode/core/session/store"
import { Shell } from "@opencode/schema/shell"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { testEffect } from "./lib/effect"

const it = testEffect(
  AppNodeBuilder.build(
    LayerNode.group([Database.node, Bus.node, SessionProjector.node, SessionStore.node, SessionSearch.node]),
  ),
)

const encode = Schema.encodeSync(SessionMessage.Info)
const model = { id: Model.ID.make("m"), providerID: Provider.ID.make("p") }
const ses = (id: string) => Session.ID.make(`ses_${id}`)
const msg = (id: string) => SessionMessage.ID.make(`msg_${id}`)
const t0 = Date.UTC(2026, 5, 1, 12)

const user = (id: string, text: string) =>
  SessionMessage.User.make({ id: msg(id), type: "user", text, time: { created: DateTime.makeUnsafe(t0) } })

const assistant = (id: string, text: string, extra?: { retry?: SessionMessage.Assistant["retry"] }) =>
  SessionMessage.Assistant.make({
    id: msg(id),
    type: "assistant",
    agent: Agent.defaultID,
    model,
    content: [SessionMessage.AssistantText.make({ type: "text", text })],
    ...(extra?.retry ? { retry: extra.retry } : {}),
    time: { created: DateTime.makeUnsafe(t0), completed: DateTime.makeUnsafe(t0) },
  })

const rowOf = (sessionID: Session.ID, seq: number, message: SessionMessage.Info) => {
  const { id: _, type, ...data } = encode(message)
  return { id: message.id, session_id: sessionID, type, seq, time_created: t0, time_updated: t0, data }
}

const seed = Effect.gen(function* () {
  const { db } = yield* Database.Service
  const bus = yield* Bus.Service
  const store = yield* SessionStore.Service
  const search = yield* SessionSearch.Service
  yield* db
    .insert(ProjectTable)
    .values({ id: Project.ID.global, worktree: AbsolutePath.make("/proj"), sandboxes: [] })
    .run()
  const addSession = (
    id: string,
    opts?: {
      title?: string
      forkOf?: string
      ownStart?: number
      base?: { id: string; seq: number; excluded?: string[] }
    },
  ) =>
    Effect.gen(function* () {
      yield* db
        .insert(SessionTable)
        .values({
          id: ses(id),
          project_id: Project.ID.global,
          fork_session_id: opts?.forkOf ? ses(opts.forkOf) : null,
          own_start_seq: opts?.ownStart ?? null,
          slug: id,
          title: opts?.title ?? id,
          directory: "/proj",
          version: "test",
          time_created: t0,
          time_updated: t0,
        })
        .run()
      if (opts?.base) {
        yield* SessionLineage.ensureGuard(db)
        yield* db
          .insert(SessionHistoryBaseTable)
          .values({
            session_id: ses(id),
            base_session_id: ses(opts.base.id),
            base_seq: opts.base.seq,
            excluded_ids: (opts.base.excluded ?? []).map(msg),
          })
          .run()
      }
    })
  const addRows = (rows: Array<typeof SessionMessageTable.$inferInsert>) =>
    db.insert(SessionMessageTable).values(rows).run()
  const texts = (id: string) =>
    store.messages({ sessionID: ses(id), order: "asc" }).pipe(
      Effect.map((list) =>
        list.map((m) =>
          m.type === "user"
            ? m.text
            : m.type === "assistant" && m.content[0]?.type === "text"
              ? m.content[0].text
              : m.type,
        ),
      ),
    )
  return { db, bus, store, search, addSession, addRows, texts }
})

describe("SessionLineage", () => {
  it.effect("reads, pages, excludes unsettled IDs, strips inherited retry, and respects base_seq in Bus", () =>
    Effect.gen(function* () {
      const { db, store, addSession, addRows } = yield* seed
      yield* addSession("r")
      yield* addRows([
        rowOf(ses("r"), 1, user("u1", "one")),
        rowOf(ses("r"), 2, user("u_skip", "inflight-then-done")),
        rowOf(
          ses("r"),
          3,
          assistant("a3", "three", {
            retry: { attempt: 1, at: DateTime.makeUnsafe(t0 + 1000), error: { type: "unknown", message: "boom" } },
          }),
        ),
        rowOf(ses("r"), 4, user("u4", "post-fork")),
      ])
      yield* addSession("f1", { forkOf: "r", ownStart: 4, base: { id: "r", seq: 3, excluded: ["u_skip"] } })
      yield* addRows([rowOf(ses("f1"), 5, user("u5", "five"))])
      yield* addSession("f2", { forkOf: "f1", ownStart: 6, base: { id: "f1", seq: 5 } })

      // Even without an EventSequenceTable row, latestSequence never drops below base_seq.
      yield* db.delete(EventSequenceTable).where(eq(EventSequenceTable.aggregate_id, ses("f2"))).run()
      expect(yield* Bus.latestSequence(db, ses("f2"))).toBe(5)

      const all = yield* store.messages({ sessionID: ses("f2"), order: "asc" })
      expect(all.map((m) => m.id)).toEqual([msg("u1"), msg("a3"), msg("u5")])
      expect(all[1]?.type === "assistant" ? all[1].retry : "wrong").toBeUndefined()
      const parentA3 = (yield* store.message(msg("a3")))?.message
      expect(parentA3?.type === "assistant" ? parentA3.retry?.attempt : undefined).toBe(1)

      // Cursor paging across segment boundaries.
      const page1 = yield* store.messages({ sessionID: ses("f2"), order: "desc", limit: 2 })
      expect(page1.map((m) => m.id)).toEqual([msg("u5"), msg("a3")])
      const page2 = yield* store.messages({
        sessionID: ses("f2"),
        order: "desc",
        limit: 2,
        cursor: { id: msg("a3"), direction: "next" },
      })
      expect(page2.map((m) => m.id)).toEqual([msg("u1")])
      expect(yield* store.lastModel(ses("f2"))).toEqual(model)
      expect(yield* SessionHistory.firstUserMessage(db, ses("f2"))).toEqual({ id: msg("u1"), text: "one" })
      expect((yield* SessionHistory.taskInputs(db, ses("f2"), 10)).messages.map((m) => m.id)).toEqual([
        msg("u1"),
        msg("u5"),
      ])
    }),
  )

  it.effect("searches inherited messages only when scoped to the fork, without matching parent title or dupes", () =>
    Effect.gen(function* () {
      const { db, search, addSession, addRows } = yield* seed
      yield* addSession("r", { title: "platypus root" })
      yield* addRows([rowOf(ses("r"), 1, user("u1", "wombat shared")), rowOf(ses("r"), 2, user("u2", "echidna later"))])
      yield* addSession("f1", { title: "fork one", forkOf: "r", ownStart: 2, base: { id: "r", seq: 1 } })
      yield* addRows([rowOf(ses("f1"), 3, user("u3", "koala own"))])
      expect((yield* SessionSearchIndex.ensure(db)).status).toBe("ready")
      while (!(yield* SessionSearchIndex.buildChunk(db)).done) {}

      expect((yield* search.search({ query: "wombat" })).items.map((i) => i.sessionID)).toEqual([ses("r")])
      expect((yield* search.search({ query: "wombat", sessionID: ses("f1") })).items.map((i) => i.sessionID)).toEqual([
        ses("f1"),
      ])
      expect((yield* search.search({ query: "echidna", sessionID: ses("f1") })).items).toEqual([])
      expect((yield* search.search({ query: "platypus", sessionID: ses("f1") })).items).toEqual([])
      expect((yield* search.read({ sessionID: ses("f1") })).messages.map((m) => m.messageID)).toEqual([
        msg("u1"),
        msg("u3"),
      ])
    }),
  )

  it.effect("materializes on middle-fork and root delete, reparents, remaps keepID/revert, and invalidates cache", () =>
    Effect.gen(function* () {
      const { db, bus, store, addSession, addRows, texts } = yield* seed
      yield* addSession("r")
      yield* addRows([rowOf(ses("r"), 1, user("u1", "r1")), rowOf(ses("r"), 2, user("u2", "r2"))])
      yield* addSession("f1", { forkOf: "r", ownStart: 3, base: { id: "r", seq: 2 } })
      yield* addRows([rowOf(ses("f1"), 3, user("u3", "f1-kept")), rowOf(ses("f1"), 4, assistant("a4", "f1-ans"))])
      yield* addSession("f2", { forkOf: "f1", ownStart: 5, base: { id: "f1", seq: 4 } })
      const comp = SessionMessage.CompactionCompleted.make({
        id: msg("c5"),
        type: "compaction",
        status: "completed",
        reason: "manual",
        summary: "sum",
        metadata: { keepID: msg("u3") },
        time: { created: DateTime.makeUnsafe(t0) },
      })
      yield* addRows([rowOf(ses("f2"), 5, comp), rowOf(ses("f2"), 6, assistant("a6", "f2-own"))])
      yield* db
        .update(SessionTable)
        .set({ revert: { messageID: msg("u3"), files: [] } })
        .where(eq(SessionTable.id, ses("f2")))
        .run()

      // Warm the decoded-history cache for f2 before deleting f1.
      const before = yield* SessionHistory.entriesForRunner(db, ses("f2"), undefined, "latest")
      expect(before.entries[0]?.message.metadata?.keepID).toBe(msg("u3"))

      yield* bus.publish(SessionEvent.Deleted, { sessionID: ses("f1") })
      const f2Base = yield* db
        .select()
        .from(SessionHistoryBaseTable)
        .where(eq(SessionHistoryBaseTable.session_id, ses("f2")))
        .get()
      expect(f2Base).toMatchObject({ base_session_id: ses("r"), base_seq: 2 })
      expect(yield* texts("f2")).toEqual(["r1", "r2", "f1-kept", "f1-ans", "compaction", "f2-own"])

      const after = yield* SessionHistory.entriesForRunner(db, ses("f2"), undefined, "latest")
      const newKeep = after.entries[0]?.message.metadata?.keepID
      expect(newKeep).toBeDefined()
      expect(newKeep).not.toBe(msg("u3"))
      expect(after.entries[0]?.message.metadata?.recent).toContain("f1-kept")
      expect((yield* store.get(ses("f2")))?.revert?.messageID).toBe(newKeep as SessionMessage.ID)

      // Materialized rows stay below own_start_seq, so stats still count only f2's own step (a6).
      const stats = yield* SessionStats.get({ from: t0 - 1, to: t0 + 1 })
      expect(stats.steps).toBe(1)

      // Deleting root materializes r1..r2 and clears f2's base edge.
      yield* bus.publish(SessionEvent.Deleted, { sessionID: ses("r") })
      expect(
        yield* db.select().from(SessionHistoryBaseTable).where(eq(SessionHistoryBaseTable.session_id, ses("f2"))).get(),
      ).toBeUndefined()
      expect(yield* texts("f2")).toEqual(["r1", "r2", "f1-kept", "f1-ans", "compaction", "f2-own"])
    }),
  )

  it.effect("handles reverting a middle fork into inherited history and reverting root without breaking forks", () =>
    Effect.gen(function* () {
      const { db, bus, addSession, addRows, texts } = yield* seed
      yield* addSession("r")
      yield* addRows([
        rowOf(ses("r"), 1, user("u1", "r1")),
        rowOf(ses("r"), 2, user("u2", "r2")),
        rowOf(ses("r"), 3, user("u3", "r3")),
      ])
      yield* addSession("f1", { forkOf: "r", ownStart: 4, base: { id: "r", seq: 3 } })
      yield* addRows([rowOf(ses("f1"), 4, user("u4", "f1-4")), rowOf(ses("f1"), 5, user("u5", "f1-5"))])
      yield* addSession("f2", { forkOf: "f1", ownStart: 6, base: { id: "f1", seq: 5 } })
      yield* addRows([rowOf(ses("f2"), 6, user("u6", "f2-6"))])

      // Revert f1 into r's seq 2: f1 shrinks to r@1, while f2 keeps r1..r3 via reparenting + materialized f1-4..5.
      yield* bus.publish(SessionEvent.RevertEvent.Committed, { sessionID: ses("f1"), to: msg("u2") })
      expect(yield* texts("r")).toEqual(["r1", "r2", "r3"])
      expect(yield* texts("f1")).toEqual(["r1"])
      expect(yield* texts("f2")).toEqual(["r1", "r2", "r3", "f1-4", "f1-5", "f2-6"])
      expect(
        yield* db.select().from(SessionHistoryBaseTable).where(eq(SessionHistoryBaseTable.session_id, ses("f2"))).get(),
      ).toMatchObject({ base_session_id: ses("r"), base_seq: 3 })

      // Revert r to seq 2: f2 materializes r2..r3 and shrinks to r@1; f1 stays untouched.
      yield* bus.publish(SessionEvent.RevertEvent.Committed, { sessionID: ses("r"), to: msg("u2") })
      expect(yield* texts("r")).toEqual(["r1"])
      expect(yield* texts("f1")).toEqual(["r1"])
      expect(yield* texts("f2")).toEqual(["r1", "r2", "r3", "f1-4", "f1-5", "f2-6"])
    }),
  )

  it.effect("blocks direct parent delete and referenced message delete for downgraded binaries", () =>
    Effect.gen(function* () {
      const { db, addSession, addRows } = yield* seed
      yield* addSession("r")
      yield* addRows([rowOf(ses("r"), 1, user("u1", "r1")), rowOf(ses("r"), 2, user("u2", "r2"))])
      yield* addSession("f1", { forkOf: "r", ownStart: 2, base: { id: "r", seq: 1 } })

      const delParent = yield* Effect.exit(db.delete(SessionTable).where(eq(SessionTable.id, ses("r"))).run())
      expect(Exit.isFailure(delParent)).toBe(true)
      const delRefMsg = yield* Effect.exit(
        db.delete(SessionMessageTable).where(eq(SessionMessageTable.id, msg("u1"))).run(),
      )
      expect(Exit.isFailure(delRefMsg)).toBe(true)
      // Rows strictly above base_seq remain deletable.
      yield* db.delete(SessionMessageTable).where(eq(SessionMessageTable.id, msg("u2"))).run()
      expect(yield* db.get<{ c: number }>(sql`SELECT count(*) AS c FROM session_message WHERE id = ${msg("u1")}`)).toEqual(
        { c: 1 },
      )
    }),
  )

  it.effect("ignores late terminal events on already-completed assistant and shell messages", () =>
    Effect.gen(function* () {
      const { bus, store, addSession, addRows } = yield* seed
      yield* addSession("r")
      const shellID = Shell.ID.make("sh_done")
      yield* addRows([
        rowOf(ses("r"), 1, assistant("a1", "done")),
        rowOf(
          ses("r"),
          2,
          SessionMessage.Shell.make({
            id: msg("s2"),
            type: "shell",
            shellID,
            status: "exited",
            exit: 0,
            command: "echo ok",
            time: { created: DateTime.makeUnsafe(t0), completed: DateTime.makeUnsafe(t0) },
          }),
        ),
      ])
      yield* bus.publish(SessionEvent.Step.Ended, {
        sessionID: ses("r"),
        assistantMessageID: msg("a1"),
        finish: "length",
        cost: Money.USD.make(0),
        tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
      })
      yield* bus.publish(SessionEvent.Shell.Ended, {
        sessionID: ses("r"),
        shell: Shell.Info.make({
          id: shellID,
          status: "exited",
          command: "echo ok",
          cwd: "/proj",
          shell: "/bin/sh",
          file: "/tmp/sh_done.out",
          exit: 9,
          metadata: {},
          time: { started: t0, completed: t0 + 1 },
        }),
        output: { output: "late", cursor: 4, size: 4, truncated: false },
      })
      const a1 = (yield* store.message(msg("a1")))?.message
      const s2 = (yield* store.message(msg("s2")))?.message
      expect(a1?.type === "assistant" ? a1.finish : "wrong").toBeUndefined()
      expect(s2?.type === "shell" ? s2.exit : "wrong").toBe(0)
    }),
  )

  it.effect("writes zero copied rows when ForkReferenced is on, excludes in-flight rows, and collapses empty forks", () =>
    Effect.gen(function* () {
      const { db, bus, store, addSession, addRows, texts } = yield* seed
      yield* addSession("r")
      const shellID = Shell.ID.make("sh_inflight")
      const runningAssistant = SessionMessage.Assistant.make({
        id: msg("a4"),
        type: "assistant",
        agent: Agent.defaultID,
        model,
        content: [],
        time: { created: DateTime.makeUnsafe(t0) },
      })
      const splitAssistant = SessionMessage.Assistant.make({
        id: msg("a3"),
        type: "assistant",
        agent: Agent.defaultID,
        model,
        content: [],
        time: { created: DateTime.makeUnsafe(t0), completed: DateTime.makeUnsafe(t0) },
      })
      yield* addRows([
        rowOf(ses("r"), 1, user("u1", "one")),
        rowOf(
          ses("r"),
          2,
          SessionMessage.Shell.make({
            id: msg("s2"),
            type: "shell",
            shellID,
            status: "running",
            command: "sleep 1",
            time: { created: DateTime.makeUnsafe(t0) },
          }),
        ),
        rowOf(ses("r"), 3, splitAssistant),
        rowOf(ses("r"), 4, runningAssistant),
      ])
      yield* db
        .insert(SessionPartTable)
        .values({
          message_id: msg("a3"),
          session_id: ses("r"),
          ordinal: 0,
          type: "text",
          call_id: null,
          time_created: t0,
          time_updated: t0,
          data: { type: "text", text: "three" },
        })
        .run()

      yield* bus
        .publish(SessionEvent.Forked, {
          sessionID: ses("f1"),
          parentID: ses("r"),
          boundary: { type: "through", messageID: msg("a4") },
        })
        .pipe(Effect.provideService(SessionLineage.ForkReferenced, true))

      expect(yield* db.select().from(SessionMessageTable).where(eq(SessionMessageTable.session_id, ses("f1"))).all()).toEqual(
        [],
      )
      expect(
        yield* db.select().from(SessionHistoryBaseTable).where(eq(SessionHistoryBaseTable.session_id, ses("f1"))).get(),
      ).toEqual({
        session_id: ses("f1"),
        base_session_id: ses("r"),
        base_seq: 3,
        excluded_ids: [msg("s2")],
      })

      // Finishing the parent's in-flight shell later must not leak it into f1.
      yield* bus.publish(SessionEvent.Shell.Ended, {
        sessionID: ses("r"),
        shell: Shell.Info.make({
          id: shellID,
          status: "exited",
          command: "sleep 1",
          cwd: "/proj",
          shell: "/bin/sh",
          file: "/tmp/sh_inflight.out",
          exit: 0,
          metadata: {},
          time: { started: t0, completed: t0 + 1 },
        }),
        output: { output: "done", cursor: 4, size: 4, truncated: false },
      })
      expect(yield* texts("f1")).toEqual(["one", "three"])

      // Forking an empty referenced fork collapses straight to root.
      yield* bus
        .publish(SessionEvent.Forked, {
          sessionID: ses("f2"),
          parentID: ses("f1"),
          boundary: { type: "through", messageID: msg("a3") },
        })
        .pipe(Effect.provideService(SessionLineage.ForkReferenced, true))
      expect(
        yield* db.select().from(SessionHistoryBaseTable).where(eq(SessionHistoryBaseTable.session_id, ses("f2"))).get(),
      ).toMatchObject({ base_session_id: ses("r"), base_seq: 3, excluded_ids: [msg("s2")] })

      // Turning the flag back off copies the full lineage (including split ancestor parts) into a standalone fork.
      yield* bus.publish(SessionEvent.Forked, {
        sessionID: ses("copied"),
        parentID: ses("f1"),
        boundary: { type: "through", messageID: msg("a3") },
      })
      expect(
        yield* db.select().from(SessionHistoryBaseTable).where(eq(SessionHistoryBaseTable.session_id, ses("copied"))).get(),
      ).toBeUndefined()
      expect((yield* store.messages({ sessionID: ses("copied"), order: "asc" })).map((m) => m.id)).not.toContain(
        msg("a3"),
      )
      expect(yield* texts("copied")).toEqual(["one", "three"])
    }),
  )
})
