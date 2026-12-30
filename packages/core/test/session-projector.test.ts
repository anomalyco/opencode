import fs from "node:fs/promises"
import path from "node:path"
import { describe, expect } from "bun:test"
import { DateTime, Effect, Fiber, Layer, Option, Schema, Stream } from "effect"
import { TestClock } from "effect/testing"
import { and, asc, eq, sql } from "drizzle-orm"
import { Database } from "@opencode/core/database/database"
import { sqliteLayer } from "@opencode/core/database/sqlite.workerd"
import { Agent } from "@opencode/core/agent"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Bus } from "@opencode/core/bus"
import { Event } from "@opencode/schema/event"
import { EventSequenceTable, EventTable } from "@opencode/core/event/sql"
import { Model } from "@opencode/core/model"
import { Project } from "@opencode/core/project"
import { ProjectTable } from "@opencode/core/project/sql"
import { Provider } from "@opencode/core/provider"
import { AbsolutePath, RelativePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionEvent } from "@opencode/core/session/event"
import { SessionMessage } from "@opencode/core/session/message"
import { Money } from "@opencode/schema/money"
import { SessionMessageUpdater } from "@opencode/core/session/message-updater"
import { SessionProjector } from "@opencode/core/session/projector"
import { SessionExecution } from "@opencode/core/session/execution"
import { fromRow } from "@opencode/core/session/info"
import { SessionInbox } from "@opencode/core/session/inbox"
import { SessionStore } from "@opencode/core/session/store"
import { SessionStored } from "@opencode/core/session/stored"
import { SessionBlob } from "@opencode/core/session/blob"
import { Flag } from "@opencode/core/flag"
import { Document, Info } from "@opencode/schema/config"
import { ConfigExperimental } from "@opencode/schema/config/experimental"
import { SessionAffinity } from "@opencode/core/session/affinity"
import { SessionHistory } from "@opencode/core/session/history"
import { SessionLineage } from "@opencode/core/session/lineage"
import { SessionSearchIndex } from "@opencode/core/session/search-index"
import { Shell } from "@opencode/schema/shell"
import {
  InstructionStateTable,
  BlobRefTable,
  LegacyBlobRefTable,
  LegacyBlobTable,
  SessionInboxTable,
  SessionMessageTable,
  SessionPartTable,
  SessionTable,
  ToolStateTable,
} from "@opencode/core/session/sql"
import { testEffect } from "./lib/effect"
import { makeDurableObjectStorage } from "./fixture/durable-object-storage"
import { Snapshot } from "@opencode/core/snapshot"
import { BlobStore } from "@opencode/core/blob-store"
import { BlobV2Table } from "@opencode/core/blob-store/sql"
import { refRows } from "./fixture/blob-refs"
import type { FileAttachment } from "@opencode/schema/prompt"

const it = testEffect(
  AppNodeBuilder.build(
    LayerNode.group([
      Database.node,
      Bus.node,
      SessionProjector.node,
      SessionInbox.node,
      SessionStore.node,
      BlobStore.node,
    ]),
    [Bus.node.replace(Bus.configured({ persist: true }))],
  ),
)
// Durable Object SQLite, which rejects statements that bind more than 100 parameters.
const durableIt = testEffect(
  AppNodeBuilder.build(
    LayerNode.group([
      Database.node,
      Bus.node,
      SessionProjector.node,
      SessionInbox.node,
      SessionStore.node,
      BlobStore.node,
    ]),
    [
      Bus.node.replace(Bus.configured({ persist: true })),
      Database.node.replace(
        Database.configuredClient(Layer.suspend(() => sqliteLayer({ storage: makeDurableObjectStorage() }))),
      ),
    ],
  ),
)
const sessionsLayer = AppNodeBuilder.build(Session.node, [SessionExecution.node.replace(SessionExecution.noopLayer)])
const sessionID = Session.ID.make("ses_projector_test")
const created = DateTime.makeUnsafe(0)
const model = { id: Model.ID.make("model"), providerID: Provider.ID.make("provider") }
const previousModel = { ...model, variant: Model.VariantID.make("medium") }
const encodeMessage = Schema.encodeSync(SessionMessage.Info)
const experimental = (flags: ConstructorParameters<typeof ConfigExperimental.Info>[0]) =>
  Flag.testLayer([
    new Document({ type: "document", info: new Info({ experimental: new ConfigExperimental.Info(flags) }) }),
  ])
const mediaBlob = experimental({ media_blob: true })
const partRows = experimental({ part_rows: true })
const partRowsOff = experimental({ part_rows: false })
const mediaBlobPartRows = experimental({ media_blob: true, part_rows: true })
const png = Buffer.from(
  "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=",
  "base64",
)
const attachment = (name: string, bytes = png, mime = "image/png") => ({
  data: bytes.toString("base64"),
  mime,
  source: { type: "inline" as const },
  name,
})
const build = Agent.defaultID

const assistantRow = (
  id: SessionMessage.ID,
  seq: number,
  time: { created: DateTime.Utc; completed?: DateTime.Utc } = { created },
  usage?: Pick<SessionMessage.Assistant, "cost" | "tokens">,
) => {
  const {
    id: _,
    type,
    ...data
  } = encodeMessage(
    SessionMessage.Assistant.make({ id, type: "assistant", agent: build, model, content: [], time, ...usage }),
  )
  return { id, session_id: sessionID, type, seq, time_created: DateTime.toEpochMillis(time.created), data }
}

const idleRow = (
  id: SessionMessage.ID,
  seq: number,
  outcome: SessionMessage.Idle["outcome"],
  time: DateTime.Utc = created,
) => {
  const {
    id: _,
    type,
    ...data
  } = encodeMessage(SessionMessage.Idle.make({ id, type: "idle", outcome, time: { created: time } }))
  return { id, session_id: sessionID, type, seq, time_created: DateTime.toEpochMillis(time), data }
}

const seedSession = (overrides?: Partial<typeof SessionTable.$inferInsert>) =>
  Effect.gen(function* () {
    const db = (yield* Database.Service).db
    yield* db
      .insert(ProjectTable)
      .values({ id: Project.ID.global, worktree: AbsolutePath.make("/project"), sandboxes: [] })
      .run()
    yield* db
      .insert(SessionTable)
      .values({
        id: sessionID,
        project_id: Project.ID.global,
        slug: "test",
        directory: "/project",
        title: "test",
        version: "test",
        ...overrides,
      })
      .run()
    return db
  })

describe("SessionProjector", () => {
  it.effect("does not settle a pending manual compaction on an auto failure", () =>
    Effect.gen(function* () {
      const db = yield* seedSession()
      const bus = yield* Bus.Service
      const inbox = yield* SessionInbox.Service
      const inputID = SessionMessage.ID.make("msg_manual_compaction")
      yield* inbox.admitCompaction({ id: inputID, sessionID, delivery: "queue" })

      yield* bus.publish(SessionEvent.Compaction.Failed, {
        sessionID,
        reason: "auto",
        error: { type: "compaction.failed", message: "Auto compaction failed" },
      })

      expect(yield* SessionInbox.find(db, inputID)).toMatchObject({ id: inputID })
    }),
  )

  it.effect("loads legacy revert storage into canonical state", () =>
    Effect.gen(function* () {
      const db = yield* seedSession()
      const legacy = JSON.stringify({
        messageID: "msg_boundary",
        snapshot: "tree",
        diff: "legacy patch",
        files: [{ path: "src/old.ts", status: "modified", additions: 1, deletions: 0, patch: "@@" }],
      })
      yield* db.run(sql`update session_v2 set revert = ${legacy} where id = ${sessionID}`)
      const stored = yield* db.select().from(SessionTable).where(eq(SessionTable.id, sessionID)).get()
      if (!stored) return yield* Effect.die("Session row missing")
      const storedRevert = fromRow(stored).revert
      expect(String(storedRevert?.messageID)).toBe("msg_boundary")
      expect(String(storedRevert?.snapshot)).toBe("tree")
      expect(storedRevert?.files).toEqual([
        { file: "src/old.ts", status: "modified", additions: 1, deletions: 0, patch: "@@" },
      ])
    }),
  )

  it.effect("projects staged, cleared, and committed reverts", () =>
    Effect.gen(function* () {
      const db = yield* seedSession({
        cost: 1.25,
        tokens_input: 10,
        tokens_output: 4,
        tokens_reasoning: 2,
        tokens_cache_read: 3,
        tokens_cache_write: 1,
      })
      const boundary = SessionMessage.ID.make("msg_boundary")
      const earlier = SessionMessage.ID.make("msg_earlier")
      yield* db
        .insert(SessionMessageTable)
        .values([
          assistantRow(earlier, 0),
          assistantRow(
            boundary,
            1,
            { created },
            {
              cost: Money.USD.make(0.5),
              tokens: { input: 4, output: 1, reasoning: 1, cache: { read: 1, write: 0 } },
            },
          ),
          assistantRow(
            SessionMessage.ID.make("msg_later"),
            2,
            { created },
            {
              cost: Money.USD.make(0.75),
              tokens: { input: 6, output: 3, reasoning: 1, cache: { read: 2, write: 1 } },
            },
          ),
        ])
        .run()
      yield* db
        .insert(InstructionStateTable)
        .values({
          session_id: sessionID,
          epoch_start: 0,
          through_seq: 0,
          initial_values: {},
          current_values: {},
        })
        .run()
      const bus = yield* Bus.Service
      yield* bus.publish(SessionEvent.RevertEvent.Staged, {
        sessionID,
        revert: { messageID: boundary, snapshot: Snapshot.ID.make("tree"), files: [] },
      })
      expect((yield* db.select({ revert: SessionTable.revert }).from(SessionTable).get())?.revert).toMatchObject({
        messageID: boundary,
        snapshot: "tree",
        files: [],
      })
      yield* bus.publish(SessionEvent.RevertEvent.Cleared, { sessionID })
      expect((yield* db.select({ revert: SessionTable.revert }).from(SessionTable).get())?.revert).toBeNull()
      yield* bus.publish(SessionEvent.RevertEvent.Staged, {
        sessionID,
        revert: { messageID: boundary, files: [] },
      })
      yield* bus.publish(SessionEvent.RevertEvent.Committed, {
        sessionID,
        to: boundary,
      })
      expect(
        (yield* db.select({ id: SessionMessageTable.id }).from(SessionMessageTable).all()).map((row) => row.id),
      ).toEqual([earlier])
      expect(yield* db.select().from(SessionTable).where(eq(SessionTable.id, sessionID)).get()).toMatchObject({
        cost: Money.USD.make(1.25),
        tokens_input: 10,
        tokens_output: 4,
        tokens_reasoning: 2,
        tokens_cache_read: 3,
        tokens_cache_write: 1,
      })
      // No instruction update followed the boundary, so the fold survives.
      expect(yield* db.select().from(InstructionStateTable).get().pipe(Effect.orDie)).toMatchObject({ through_seq: 0 })
    }),
  )

  it.effect("drops the summary a committed revert removed every terminal message for", () =>
    Effect.gen(function* () {
      const db = yield* seedSession({ time_busy: 15 })
      const bus = yield* Bus.Service
      const boundary = SessionMessage.ID.make("msg_boundary")
      yield* db
        .insert(SessionMessageTable)
        .values([assistantRow(boundary, 0)])
        .run()
        .pipe(Effect.orDie)
      // The projector appends the terminal message at the event's durable sequence, so the
      // boundary has to own seq 0 before the interrupt is projected.
      yield* Bus.reserveSequence(db, sessionID, 0)

      yield* TestClock.setTime(20)
      yield* bus.publish(SessionEvent.Execution.Interrupted, { sessionID, reason: "user" })
      const summary = () =>
        db.select().from(SessionTable).where(eq(SessionTable.id, sessionID)).get().pipe(Effect.orDie)
      const before = yield* summary()
      if (!before) return yield* Effect.die("Session row missing")
      expect(fromRow(before).outcome).toBe("interrupted")
      expect(fromRow(before).time.idle).toEqual(DateTime.makeUnsafe(20))

      yield* bus.publish(SessionEvent.RevertEvent.Staged, {
        sessionID,
        revert: { messageID: boundary, files: [] },
      })
      yield* bus.publish(SessionEvent.RevertEvent.Committed, { sessionID, to: boundary })

      expect(yield* db.select({ id: SessionMessageTable.id }).from(SessionMessageTable).all()).toEqual([])
      const after = yield* summary()
      if (!after) return yield* Effect.die("Session row missing")
      expect(fromRow(after).outcome).toBeUndefined()
      expect(fromRow(after).time.idle).toBeUndefined()
      // A busy time with no terminal message left would keep reporting the session as running.
      expect(fromRow(after).time.busy).toBeUndefined()
    }),
  )

  it.effect("restores the summary of the newest terminal message a committed revert keeps", () =>
    Effect.gen(function* () {
      const db = yield* seedSession({ idle_outcome: "interrupted", time_idle: 20, time_busy: 15 })
      const bus = yield* Bus.Service
      const boundary = SessionMessage.ID.make("msg_second_turn")
      yield* db
        .insert(SessionMessageTable)
        .values([
          idleRow(SessionMessage.ID.make("msg_idle_succeeded"), 0, "succeeded", DateTime.makeUnsafe(10)),
          assistantRow(boundary, 1000),
          idleRow(SessionMessage.ID.make("msg_idle_interrupted"), 1001, "interrupted", DateTime.makeUnsafe(20)),
        ])
        .run()
        .pipe(Effect.orDie)

      yield* bus.publish(SessionEvent.RevertEvent.Staged, {
        sessionID,
        revert: { messageID: boundary, files: [] },
      })
      yield* bus.publish(SessionEvent.RevertEvent.Committed, { sessionID, to: boundary })

      const after = yield* db.select().from(SessionTable).where(eq(SessionTable.id, sessionID)).get().pipe(Effect.orDie)
      if (!after) return yield* Effect.die("Session row missing")
      expect(fromRow(after).outcome).toBe("succeeded")
      expect(fromRow(after).time.idle).toEqual(DateTime.makeUnsafe(10))
      // The busy time belonged to the reverted turn and cannot outlive the terminal it followed.
      expect(fromRow(after).time.busy).toEqual(DateTime.makeUnsafe(10))
    }),
  )

  it.effect("keeps a running execution's busy time when a revert commits during it", () =>
    Effect.gen(function* () {
      // Started at 30, after the newest terminal at 20, and not ended yet.
      const db = yield* seedSession({ idle_outcome: "interrupted", time_idle: 20, time_busy: 30 })
      const bus = yield* Bus.Service
      const boundary = SessionMessage.ID.make("msg_second_turn")
      yield* db
        .insert(SessionMessageTable)
        .values([
          idleRow(SessionMessage.ID.make("msg_idle_succeeded"), 0, "succeeded", DateTime.makeUnsafe(10)),
          assistantRow(boundary, 1000),
          idleRow(SessionMessage.ID.make("msg_idle_interrupted"), 1001, "interrupted", DateTime.makeUnsafe(20)),
        ])
        .run()
        .pipe(Effect.orDie)

      yield* bus.publish(SessionEvent.RevertEvent.Staged, {
        sessionID,
        revert: { messageID: boundary, files: [] },
      })
      yield* bus.publish(SessionEvent.RevertEvent.Committed, { sessionID, to: boundary })

      const after = yield* db.select().from(SessionTable).where(eq(SessionTable.id, sessionID)).get().pipe(Effect.orDie)
      if (!after) return yield* Effect.die("Session row missing")
      expect(fromRow(after).outcome).toBe("succeeded")
      expect(fromRow(after).time.idle).toEqual(DateTime.makeUnsafe(10))
      expect(fromRow(after).time.busy).toEqual(DateTime.makeUnsafe(30))
    }),
  )

  it.effect("publishes after existing messages when the session counter is missing", () =>
    Effect.gen(function* () {
      const db = yield* seedSession()
      const bus = yield* Bus.Service
      yield* db.insert(SessionMessageTable).values(assistantRow(SessionMessage.ID.create(), 9)).run()

      const event = yield* bus.publish(SessionEvent.Synthetic, { sessionID, text: "after recovery" })
      expect(event.durable?.seq).toBe(Event.Seq.make(10))
      expect(
        yield* db.select().from(EventSequenceTable).where(eq(EventSequenceTable.aggregate_id, sessionID)).get(),
      ).toMatchObject({ seq: 10 })
    }).pipe(Effect.provide(sessionsLayer)),
  )

  it.effect("respects reserved sequences and retained events without a message projection", () =>
    Effect.gen(function* () {
      const db = yield* seedSession()
      const bus = yield* Bus.Service
      yield* Bus.reserveSequence(db, sessionID, 8)
      yield* bus.publish(SessionEvent.Renamed, { sessionID, title: "renamed" })
      yield* db.update(EventSequenceTable).set({ seq: 0 }).where(eq(EventSequenceTable.aggregate_id, sessionID)).run()

      expect(yield* Bus.latestSequence(db, sessionID)).toBe(9)
      const event = yield* bus.publish(SessionEvent.Synthetic, { sessionID, text: "after rename" })
      expect(event.durable?.seq).toBe(Event.Seq.make(10))
    }),
  )

  it.effect("keeps batches above pending inputs after a session counter is rewound", () =>
    Effect.gen(function* () {
      const db = yield* seedSession()
      const bus = yield* Bus.Service
      yield* bus.publish(SessionEvent.Synthetic, { sessionID, text: "first" })
      yield* bus.publish(SessionEvent.InboxEnqueued, {
        sessionID,
        inboxID: SessionMessage.ID.create(),
        item: { type: "user", payload: { text: "pending" }, delivery: "queue" },
      })
      // Without retained events the pending inbox entry is the only record of sequence 1.
      yield* db.delete(EventTable).where(eq(EventTable.aggregate_id, sessionID)).run()
      yield* db.update(EventSequenceTable).set({ seq: 0 }).where(eq(EventSequenceTable.aggregate_id, sessionID)).run()

      const events = yield* bus.publishAll([
        [SessionEvent.Synthetic, { sessionID, text: "second" }],
        [SessionEvent.Synthetic, { sessionID, text: "third" }],
      ])
      expect(events.map((event) => event.durable.seq)).toEqual([Event.Seq.make(2), Event.Seq.make(3)])
      expect(yield* Bus.latestSequence(db, sessionID)).toBe(3)
    }).pipe(Effect.provide(sessionsLayer)),
  )

  it.effect("orders projected messages and context by durable aggregate sequence", () =>
    Effect.gen(function* () {
      yield* seedSession()
      const bus = yield* Bus.Service

      yield* bus.publish(SessionEvent.InboxEnqueued, {
        sessionID,
        inboxID: SessionMessage.ID.make("msg_first"),
        item: { type: "user", payload: { text: "first" }, delivery: "steer" },
      })
      yield* bus.publish(
        SessionEvent.InboxDelivered,
        {
          sessionID,
          inboxID: SessionMessage.ID.make("msg_first"),
        },
        { id: Event.ID.make("evt_z") },
      )
      yield* bus.publish(SessionEvent.InboxEnqueued, {
        sessionID,
        inboxID: SessionMessage.ID.make("msg_second"),
        item: { type: "user", payload: { text: "second" }, delivery: "steer" },
      })
      yield* bus.publish(
        SessionEvent.InboxDelivered,
        {
          sessionID,
          inboxID: SessionMessage.ID.make("msg_second"),
        },
        { id: Event.ID.make("evt_a") },
      )

      const sessions = yield* Session.Service
      const firstPage = yield* sessions.messages({ sessionID, limit: 1, order: "asc" })
      expect(firstPage.map((message) => (message.type === "user" ? message.text : message.type))).toEqual(["first"])
      const secondPage = yield* sessions.messages({
        sessionID,
        limit: 1,
        order: "asc",
        cursor: { id: firstPage[0]!.id, direction: "next" },
      })
      expect(secondPage.map((message) => (message.type === "user" ? message.text : message.type))).toEqual(["second"])
      expect(
        (yield* sessions.messages({
          sessionID,
          limit: 1,
          order: "asc",
          cursor: { id: secondPage[0]!.id, direction: "previous" },
        })).map((message) => (message.type === "user" ? message.text : message.type)),
      ).toEqual(["first"])
      expect(
        (yield* sessions.context(sessionID)).map((message) => (message.type === "user" ? message.text : message.type)),
      ).toEqual(["first", "second"])
    }).pipe(Effect.provide(sessionsLayer)),
  )

  it.effect("maps malformed persisted rows consistently while single-message lookup defects", () =>
    Effect.gen(function* () {
      const db = yield* seedSession()
      const messageID = SessionMessage.ID.make("msg_malformed")
      yield* db
        .insert(SessionMessageTable)
        .values({
          id: messageID,
          session_id: sessionID,
          type: "user",
          seq: 0,
          data: { text: "valid before corruption", time: { created: 0 } },
        })
        .run()
        .pipe(Effect.orDie)
      yield* db.run(sql`update session_message set data = '{"time":{"created":0}}' where id = ${messageID}`)

      const sessions = yield* Session.Service
      const store = yield* SessionStore.Service
      const expected = { _tag: "Session.MessageDecodeError", sessionID, messageID }
      expect(yield* store.messages({ sessionID }).pipe(Effect.flip)).toMatchObject(expected)
      expect(yield* sessions.messages({ sessionID }).pipe(Effect.flip)).toMatchObject(expected)
      expect(yield* sessions.context(sessionID).pipe(Effect.flip)).toMatchObject(expected)
      expect(yield* sessions.message({ sessionID, messageID }).pipe(Effect.catchDefect(Effect.succeed))).toMatchObject(
        expected,
      )
    }).pipe(Effect.provide(sessionsLayer)),
  )

  it.effect("checks session existence before resolving a missing message cursor", () =>
    Effect.gen(function* () {
      const sessions = yield* Session.Service
      const missing = Session.ID.make("ses_missing")
      expect(
        yield* sessions
          .messages({
            sessionID: missing,
            cursor: { id: SessionMessage.ID.make("msg_missing"), direction: "next" },
          })
          .pipe(Effect.flip),
      ).toEqual(new Session.NotFoundError({ sessionID: missing }))
    }).pipe(Effect.provide(sessionsLayer)),
  )

  it.effect("consumes the pending row and projects the message at promotion", () =>
    Effect.gen(function* () {
      const db = yield* seedSession()
      const bus = yield* Bus.Service
      const inbox = yield* SessionInbox.Service
      const id = SessionMessage.ID.make("msg_admitted")
      const admitted = yield* inbox.admit({
        id,
        sessionID,
        item: { type: "user", payload: { text: "promote me" }, delivery: "steer" },
      })
      if (!admitted) return yield* Effect.die("Prompt admission failed")

      const event = yield* bus.publish(SessionEvent.InboxDelivered, {
        sessionID,
        inboxID: id,
      })

      expect(
        yield* db.select().from(SessionInboxTable).where(eq(SessionInboxTable.id, id)).get().pipe(Effect.orDie),
      ).toBeUndefined()
      expect(
        yield* db.select().from(SessionMessageTable).where(eq(SessionMessageTable.id, id)).get().pipe(Effect.orDie),
      ).toMatchObject({ session_id: sessionID, type: "user", seq: event.durable?.seq })
    }),
  )

  it.effect("projects durable context messages supported by the updater", () =>
    Effect.gen(function* () {
      const db = yield* seedSession({ agent: Agent.ID.make("plan"), model: previousModel })
      const bus = yield* Bus.Service

      yield* bus.publish(SessionEvent.AgentSelected, {
        sessionID,
        agent: build,
      })
      yield* bus.publish(SessionEvent.ModelSelected, {
        sessionID,
        model,
      })
      yield* bus.publish(SessionEvent.Synthetic, {
        sessionID,
        text: "synthetic context",
        metadata: { source: "projector-test" },
      })
      // Serialized events have no transient envelope metadata to supply the background marker.
      yield* bus.replay({
        id: Event.ID.create(),
        created: 0,
        aggregateID: sessionID,
        seq: 3,
        type: Bus.versionedType(SessionEvent.Shell.Started.type, 1),
        data: {
          sessionID,
          shell: Shell.Info.make({
            id: Shell.ID.make("sh_projector"),
            status: "running",
            command: "pwd",
            cwd: "/project",
            shell: "/bin/sh",
            file: "/tmp/sh_projector.out",
            metadata: { background: true },
            time: { started: 0 },
          }),
        },
      })
      yield* bus.publish(SessionEvent.Shell.Ended, {
        sessionID,
        shell: Shell.Info.make({
          id: Shell.ID.make("sh_projector"),
          status: "exited",
          command: "pwd",
          cwd: "/project",
          shell: "/bin/sh",
          file: "/tmp/sh_projector.out",
          exit: 0,
          metadata: {},
          time: { started: 0, completed: 1 },
        }),
        output: { output: "/project", cursor: 8, size: 8, truncated: false },
      })
      yield* bus.publish(SessionEvent.Compaction.Started, {
        sessionID,
        reason: "manual",
      })
      yield* bus.publish(SessionEvent.Compaction.Delta, {
        sessionID,
        text: "partial",
      })
      expect(
        yield* db
          .select({ id: EventTable.id })
          .from(EventTable)
          .where(sql`${EventTable.type} like 'session.compaction.delta.%'`)
          .all()
          .pipe(Effect.orDie),
      ).toHaveLength(0)
      expect(
        yield* db
          .select({ data: SessionMessageTable.data })
          .from(SessionMessageTable)
          .where(eq(SessionMessageTable.type, "compaction"))
          .all()
          .pipe(Effect.orDie),
      ).toEqual([{ data: expect.objectContaining({ status: "running", summary: "" }) }])
      yield* bus.publish(SessionEvent.Compaction.Ended, {
        sessionID,
        reason: "manual",
        text: "summary",
      })

      const rows = yield* db
        .select()
        .from(SessionMessageTable)
        .where(eq(SessionMessageTable.session_id, sessionID))
        .orderBy(asc(SessionMessageTable.seq))
        .all()
        .pipe(Effect.orDie)
      const messages = rows.map((row) =>
        Schema.decodeUnknownSync(SessionMessage.Info)({ ...row.data, id: row.id, type: row.type }),
      )

      expect(messages.map((message) => message.type)).toEqual([
        "agent-switched",
        "model-switched",
        "synthetic",
        "shell",
        "compaction",
      ])
      expect(messages.find((message) => message.type === "synthetic")).toMatchObject({
        text: "synthetic context",
        metadata: { source: "projector-test" },
      })
      expect(messages.find((message) => message.type === "agent-switched")).toMatchObject({
        agent: build,
        previous: "plan",
      })
      expect(messages.find((message) => message.type === "model-switched")).toMatchObject({ previous: previousModel })
      expect(messages.find((message) => message.type === "shell")).toMatchObject({
        command: "pwd",
        status: "exited",
        exit: 0,
        metadata: { background: true },
        output: { output: "/project", truncated: false },
        time: { completed: DateTime.makeUnsafe(0) },
      })
      expect(messages.find((message) => message.type === "compaction")).toMatchObject({ summary: "summary" })
      expect(rows.find((row) => row.type === "compaction")?.data).not.toHaveProperty("recent")
      expect(
        yield* db.select().from(SessionTable).where(eq(SessionTable.id, sessionID)).get().pipe(Effect.orDie),
      ).toMatchObject({
        agent: "build",
        model,
        time_updated: DateTime.toEpochMillis(created),
      })
    }),
  )

  it.effect("rejects distinct creator events that reuse one projected message ID", () =>
    Effect.gen(function* () {
      const db = yield* seedSession()
      const bus = yield* Bus.Service
      const id = SessionMessage.ID.make("msg_creator_collision")
      const { id: _, type, ...data } = encodeMessage({ id, type: "synthetic", text: "existing", time: { created } })
      yield* db
        .insert(SessionMessageTable)
        .values({ id, session_id: sessionID, type, seq: 0, time_created: 0, data })
        .run()

      const exit = yield* bus
        .publish(SessionEvent.Step.Started, {
          sessionID,
          assistantMessageID: id,
          agent: build,
          model,
          started: 0,
        })
        .pipe(Effect.exit)

      expect(exit._tag).toBe("Failure")
      expect(
        yield* db.select().from(SessionMessageTable).where(eq(SessionMessageTable.id, id)).get().pipe(Effect.orDie),
      ).toMatchObject({ type: "synthetic" })
    }),
  )

  it.effect("projects retry state and clears it at the next step or execution terminal", () =>
    Effect.gen(function* () {
      const db = yield* seedSession()
      const bus = yield* Bus.Service
      const first = SessionMessage.ID.make("msg_retry_first")
      const second = SessionMessage.ID.make("msg_retry_second")
      yield* bus.publish(SessionEvent.Step.Started, {
        sessionID,
        assistantMessageID: first,
        agent: build,
        model,
        started: 0,
      })
      yield* bus.publish(SessionEvent.RetryScheduled, {
        sessionID,
        assistantMessageID: first,
        attempt: 2,
        at: 2_000,
        error: { type: "provider.transport", message: "Disconnected" },
      })

      const decode = (row: typeof SessionMessageTable.$inferSelect) =>
        Schema.decodeUnknownSync(SessionMessage.Info)({ ...row.data, id: row.id, type: row.type })
      const firstRow = yield* db
        .select()
        .from(SessionMessageTable)
        .where(eq(SessionMessageTable.id, first))
        .get()
        .pipe(Effect.orDie)
      const projected = firstRow ?? (yield* Effect.die(new Error("Missing retry projection")))
      expect(decode(projected)).toMatchObject({
        retry: { attempt: 2, at: DateTime.makeUnsafe(2_000), error: { type: "provider.transport" } },
      })

      yield* bus.publish(SessionEvent.Step.Started, {
        sessionID,
        assistantMessageID: second,
        agent: build,
        model,
        started: 0,
      })
      yield* bus.publish(SessionEvent.RetryScheduled, {
        sessionID,
        assistantMessageID: second,
        attempt: 3,
        at: 6_000,
        error: { type: "provider.internal", message: "Unavailable" },
      })
      yield* bus.publish(SessionEvent.Execution.Interrupted, { sessionID, reason: "shutdown" })

      const rows = yield* db
        .select()
        .from(SessionMessageTable)
        .where(eq(SessionMessageTable.session_id, sessionID))
        .orderBy(asc(SessionMessageTable.seq))
        .all()
        .pipe(Effect.orDie)
      expect(decode(rows[0])).not.toHaveProperty("retry")
      expect(decode(rows[1])).not.toHaveProperty("retry")
    }),
  )

  it.effect("settles the retry-projection assistant when a user interrupt leaves the backoff", () =>
    Effect.gen(function* () {
      const db = yield* seedSession()
      const bus = yield* Bus.Service
      const assistantID = SessionMessage.ID.make("msg_retry_interrupted")
      yield* bus.publish(SessionEvent.Step.Started, {
        sessionID,
        assistantMessageID: assistantID,
        agent: build,
        model,
        started: 0,
      })
      yield* bus.publish(SessionEvent.RetryScheduled, {
        sessionID,
        assistantMessageID: assistantID,
        attempt: 2,
        at: 2_000,
        error: { type: "provider.transport", message: "Disconnected" },
      })

      yield* bus.publish(SessionEvent.Execution.Interrupted, { sessionID, reason: "user" })

      const row = yield* db
        .select()
        .from(SessionMessageTable)
        .where(eq(SessionMessageTable.id, assistantID))
        .get()
        .pipe(Effect.orDie)
      const message = row && Schema.decodeUnknownSync(SessionMessage.Info)({ ...row.data, id: row.id, type: row.type })
      expect(message).toMatchObject({
        type: "assistant",
        finish: "error",
        error: { type: "aborted", message: "Step interrupted" },
        time: { completed: created },
      })
      expect(message).not.toHaveProperty("retry")
    }),
  )

  it.effect("clears retry from a completed assistant when a user interrupt leaves the backoff", () =>
    Effect.gen(function* () {
      const db = yield* seedSession()
      const bus = yield* Bus.Service
      const assistantID = SessionMessage.ID.make("msg_retry_after_output")
      yield* bus.publish(SessionEvent.Step.Started, {
        sessionID,
        assistantMessageID: assistantID,
        agent: build,
        model,
        started: 0,
      })
      // A failure after partial output completes the step and retries with a fresh assistant.
      yield* bus.publish(SessionEvent.Step.Failed, {
        sessionID,
        assistantMessageID: assistantID,
        error: { type: "provider.transport", message: "Disconnected" },
      })
      yield* bus.publish(SessionEvent.RetryScheduled, {
        sessionID,
        assistantMessageID: assistantID,
        attempt: 2,
        at: 2_000,
        error: { type: "provider.transport", message: "Disconnected" },
      })

      yield* bus.publish(SessionEvent.Execution.Interrupted, { sessionID, reason: "user" })

      const row = yield* db
        .select()
        .from(SessionMessageTable)
        .where(eq(SessionMessageTable.id, assistantID))
        .get()
        .pipe(Effect.orDie)
      const message = row && Schema.decodeUnknownSync(SessionMessage.Info)({ ...row.data, id: row.id, type: row.type })
      expect(message).toMatchObject({
        type: "assistant",
        finish: "error",
        error: { type: "provider.transport", message: "Disconnected" },
        time: { completed: created },
      })
      expect(message).not.toHaveProperty("retry")
    }),
  )

  it.effect("clears retry from a completed assistant when a fresh step starts", () =>
    Effect.gen(function* () {
      const db = yield* seedSession()
      const bus = yield* Bus.Service
      const retriedID = SessionMessage.ID.make("msg_retry_completed")
      const nextID = SessionMessage.ID.make("msg_retry_next")
      yield* bus.publish(SessionEvent.Step.Started, {
        sessionID,
        assistantMessageID: retriedID,
        agent: build,
        model,
        started: 0,
      })
      yield* bus.publish(SessionEvent.Step.Failed, {
        sessionID,
        assistantMessageID: retriedID,
        error: { type: "provider.transport", message: "Disconnected" },
      })
      yield* bus.publish(SessionEvent.RetryScheduled, {
        sessionID,
        assistantMessageID: retriedID,
        attempt: 2,
        at: 2_000,
        error: { type: "provider.transport", message: "Disconnected" },
      })
      yield* bus.publish(SessionEvent.Step.Started, {
        sessionID,
        assistantMessageID: nextID,
        agent: build,
        model,
        started: 1,
      })

      const rows = yield* db
        .select()
        .from(SessionMessageTable)
        .where(eq(SessionMessageTable.session_id, sessionID))
        .orderBy(asc(SessionMessageTable.seq))
        .all()
        .pipe(Effect.orDie)
      const messages = rows.map((row) =>
        Schema.decodeUnknownSync(SessionMessage.Info)({ ...row.data, id: row.id, type: row.type }),
      )
      expect(messages[0]).toMatchObject({ id: retriedID, finish: "error", time: { completed: created } })
      expect(messages[0]).not.toHaveProperty("retry")
      expect(messages[1]).toMatchObject({ id: nextID, type: "assistant" })
      expect(messages[1]).not.toHaveProperty("time.completed")
    }),
  )

  it.effect("does not infer restart continuation from lifecycle history", () =>
    Effect.gen(function* () {
      const db = yield* seedSession()
      const bus = yield* Bus.Service
      const suspended = () =>
        db
          .select({ timeSuspended: SessionTable.time_suspended })
          .from(SessionTable)
          .where(eq(SessionTable.id, sessionID))
          .get()
          .pipe(Effect.orDie)

      yield* bus.publish(SessionEvent.Execution.Interrupted, { sessionID, reason: "shutdown" })
      expect((yield* suspended())?.timeSuspended).toBeNull()

      yield* bus.publish(SessionEvent.Execution.Started, { sessionID })
      expect((yield* suspended())?.timeSuspended).toBeNull()
    }),
  )

  it.effect("records each execution's start, including a resume after shutdown", () =>
    Effect.gen(function* () {
      const db = yield* seedSession({ time_created: 0, time_updated: 0 })
      const bus = yield* Bus.Service
      const times = () =>
        db
          .select({ busy: SessionTable.time_busy, idle: SessionTable.time_idle, updated: SessionTable.time_updated })
          .from(SessionTable)
          .get()
          .pipe(Effect.orDie)

      yield* TestClock.setTime(10)
      yield* bus.publish(SessionEvent.Execution.Started, { sessionID })
      expect(yield* times()).toEqual({ busy: 10, idle: null, updated: 0 })

      yield* TestClock.setTime(20)
      yield* bus.publish(SessionEvent.Execution.Interrupted, { sessionID, reason: "shutdown" })
      yield* TestClock.setTime(30)
      yield* bus.publish(SessionEvent.Execution.Started, { sessionID })
      expect(yield* times()).toEqual({ busy: 30, idle: null, updated: 0 })

      yield* TestClock.setTime(40)
      yield* bus.publish(SessionEvent.Execution.Succeeded, { sessionID })
      expect(yield* times()).toEqual({ busy: 30, idle: 40, updated: 0 })

      yield* TestClock.setTime(50)
      yield* bus.publish(SessionEvent.Execution.Started, { sessionID })
      expect(yield* times()).toEqual({ busy: 50, idle: 40, updated: 0 })
    }),
  )

  it.effect("updates only the newest incomplete assistant projection", () =>
    Effect.gen(function* () {
      const db = yield* seedSession()
      yield* db
        .insert(SessionMessageTable)
        .values([
          assistantRow(SessionMessage.ID.make("msg_assistant_1"), 0),
          assistantRow(SessionMessage.ID.make("msg_assistant_2"), 1),
        ])
        .run()
        .pipe(Effect.orDie)

      const service = yield* Bus.Service
      const usageUpdated = yield* service
        .subscribe(SessionEvent.UsageUpdated)
        .pipe(Stream.runHead, Effect.forkScoped({ startImmediately: true }))
      yield* service.publish(SessionEvent.Step.Ended, {
        sessionID,
        assistantMessageID: SessionMessage.ID.make("msg_assistant_2"),
        finish: "stop",
        cost: Money.USD.make(1.25),
        tokens: { input: 10, output: 4, reasoning: 2, cache: { read: 3, write: 1 } },
      })

      const rows = yield* db
        .select()
        .from(SessionMessageTable)
        .where(eq(SessionMessageTable.session_id, sessionID))
        .orderBy(asc(SessionMessageTable.id))
        .all()
        .pipe(Effect.orDie)
      const messages = rows.map((row) =>
        Schema.decodeUnknownSync(SessionMessage.Info)({ ...row.data, id: row.id, type: row.type }),
      )
      expect(messages[0]).not.toHaveProperty("time.completed")
      expect(messages[1]).toMatchObject({
        type: "assistant",
        finish: "stop",
        cost: Money.USD.make(1.25),
        tokens: { input: 10, output: 4, reasoning: 2, cache: { read: 3, write: 1 } },
        time: { completed: DateTime.makeUnsafe(0) },
      })
      expect(
        yield* db.select().from(SessionTable).where(eq(SessionTable.id, sessionID)).get().pipe(Effect.orDie),
      ).toMatchObject({
        cost: 1.25,
        tokens_input: 10,
        tokens_output: 4,
        tokens_reasoning: 2,
        tokens_cache_read: 3,
        tokens_cache_write: 1,
      })
      expect(Option.getOrThrow(yield* Fiber.join(usageUpdated)).data).toEqual({
        sessionID,
        cost: Money.USD.make(1.25),
        tokens: { input: 10, output: 4, reasoning: 2, cache: { read: 3, write: 1 } },
      })
    }),
  )

  it.effect("reads and replays native data stored under its pre-v2.1 names", () =>
    Effect.gen(function* () {
      const db = yield* seedSession()
      const store = yield* SessionStore.Service
      const bus = yield* Bus.Service
      const assistantID = SessionMessage.ID.make("msg_legacy_assistant")
      const {
        id: _,
        type: __,
        ...assistant
      } = encodeMessage(
        SessionMessage.Assistant.make({
          id: assistantID,
          type: "assistant",
          agent: build,
          model,
          content: [],
          time: { created },
        }),
      )
      const legacyAssistant = {
        ...assistant,
        providerState: { step: "kept" },
        content: [
          { type: "text", text: "hi", state: { signature: "text" } },
          { type: "reasoning", text: "thinking", state: { signature: "reasoning" } },
          {
            type: "tool",
            id: "call",
            name: "search",
            executed: true,
            providerState: { call: "kept" },
            providerResultState: { result: "kept" },
            state: { status: "completed", input: {}, content: [{ type: "text", text: "done" }] },
            time: { created: 0, ran: 0, completed: 0 },
          },
        ],
      }
      const legacyCompaction = {
        status: "completed",
        reason: "manual",
        summary: "summary",
        providerState: { compaction: "kept" },
        time: { created: 0 },
      }
      yield* db.run(sql`
        INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data) VALUES
          (${assistantID}, ${sessionID}, 'assistant', 0, 0, 0, ${JSON.stringify(legacyAssistant)}),
          ('msg_legacy_compaction', ${sessionID}, 'compaction', 1, 0, 0, ${JSON.stringify(legacyCompaction)})
      `)
      const stored = [
        {
          id: Event.ID.make("evt_legacy_0"),
          type: "session.tool.called.1",
          data: { id: "call", input: {}, executed: true, state: { call: "kept" } },
        },
        {
          id: Event.ID.make("evt_legacy_1"),
          type: "session.tool.success.2",
          data: {
            id: "call",
            content: [{ type: "text", text: "done" }],
            executed: true,
            resultState: { result: "kept" },
          },
        },
      ].map((event, seq) => ({
        ...event,
        seq,
        created: 0,
        aggregateID: sessionID,
        data: { sessionID, assistantMessageID: assistantID, ...event.data },
      }))
      yield* db.run(sql`INSERT OR IGNORE INTO event_sequence (aggregate_id, seq) VALUES (${sessionID}, 1)`)
      for (const event of stored)
        yield* db.run(
          sql`INSERT INTO event (id, aggregate_id, seq, created, type, data) VALUES (${event.id}, ${sessionID}, ${event.seq}, 0, ${event.type}, ${JSON.stringify(event.data)})`,
        )

      const [readAssistant, readCompaction] = yield* store.messages({ sessionID, order: "asc" })
      expect(readAssistant).toMatchObject({
        native: { step: "kept" },
        content: [
          { type: "text", native: { signature: "text" } },
          { type: "reasoning", native: { signature: "reasoning" } },
          { type: "tool", native: { call: "kept", result: "kept" } },
        ],
      })
      expect(readCompaction).toMatchObject({ native: { compaction: "kept" } })

      expect(
        (yield* Stream.runCollect(bus.log({ aggregateID: sessionID }))).filter((item) => !Bus.isSynced(item)),
      ).toMatchObject([
        { type: "session.tool.called", data: { native: { call: "kept" } } },
        { type: "session.tool.success", data: { native: { result: "kept" } } },
      ])

      // Re-delivering an event that is already stored in its legacy shape stays idempotent.
      yield* Effect.forEach(stored, (event) => bus.replay(event), { discard: true })

      // A legacy-shaped event replayed from elsewhere is projected and stored in the current shape.
      yield* bus.replay({
        id: Event.ID.make("evt_legacy_2"),
        type: "session.step.ended.1",
        seq: 2,
        created: 0,
        aggregateID: sessionID,
        data: {
          sessionID,
          assistantMessageID: assistantID,
          finish: "stop",
          providerState: { step: "replayed" },
          cost: 0,
          tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
        },
      })
      const replayed = yield* db.get<{ data: string }>(sql`SELECT data FROM event WHERE id = 'evt_legacy_2'`)
      expect(JSON.parse(replayed?.data ?? "{}")).toMatchObject({ native: { step: "replayed" } })
      expect(JSON.parse(replayed?.data ?? "{}")).not.toHaveProperty("providerState")

      // An envelope update rewrites the legacy row in the current shape but leaves its inline parts where they are.
      const messageData = () =>
        db
          .get<{ data: string }>(sql`SELECT data FROM session_message WHERE id = ${assistantID}`)
          .pipe(Effect.map((row) => JSON.parse(row?.data ?? "{}")))
      const rewritten = yield* messageData()
      expect(rewritten).not.toHaveProperty("providerState")
      expect(rewritten).toMatchObject({ native: { step: "replayed" } })
      expect(rewritten.content).toHaveLength(3)

      // The first part write splits the legacy parts into session_part in the current shape.
      yield* bus.publish(SessionEvent.Text.Started, { sessionID, assistantMessageID: assistantID, ordinal: 3 })
      expect(yield* messageData()).toMatchObject({ native: { step: "replayed" }, content: [] })
      const partRows = yield* db
        .select({ data: SessionPartTable.data })
        .from(SessionPartTable)
        .where(eq(SessionPartTable.message_id, assistantID))
        .orderBy(asc(SessionPartTable.ordinal))
        .all()
        .pipe(Effect.orDie)
      const rewrittenParts = partRows.map((row) => row.data).slice(0, 3)
      expect(rewrittenParts).toMatchObject([
        { type: "text", native: { signature: "text" } },
        { type: "reasoning", native: { signature: "reasoning" } },
        { type: "tool", native: { call: "kept", result: "kept" } },
      ])
      expect(rewrittenParts.map((part) => Object.keys(part).toSorted())).toEqual([
        ["native", "text", "type"],
        ["native", "text", "type"],
        ["executed", "id", "name", "native", "state", "time", "type"],
      ])
    }).pipe(Effect.provide(partRows)),
  )

  it.effect("merges tool result native data into the call's native data", () =>
    Effect.gen(function* () {
      const db = yield* seedSession()
      const assistantMessageID = SessionMessage.ID.make("msg_tools")
      yield* db.insert(SessionMessageTable).values(assistantRow(assistantMessageID, 0)).run().pipe(Effect.orDie)

      const service = yield* Bus.Service
      const call = (id: string) =>
        Effect.gen(function* () {
          yield* service.publish(SessionEvent.Tool.Input.Started, { sessionID, assistantMessageID, id, name: id })
          yield* service.publish(SessionEvent.Tool.Called, {
            sessionID,
            assistantMessageID,
            id,
            input: {},
            executed: true,
            native: { call: id },
          })
        })
      yield* call("succeeded")
      yield* service.publish(SessionEvent.Tool.Success, {
        sessionID,
        assistantMessageID,
        id: "succeeded",
        content: [{ type: "text", text: "done" }],
        executed: true,
        native: { result: "succeeded" },
      })
      yield* call("failed")
      yield* service.publish(SessionEvent.Tool.Failed, {
        sessionID,
        assistantMessageID,
        id: "failed",
        error: { type: "tool.execution", message: "failed" },
        executed: true,
      })

      const row = yield* db
        .select()
        .from(SessionMessageTable)
        .where(eq(SessionMessageTable.id, assistantMessageID))
        .get()
        .pipe(Effect.orDie)
      expect(row?.data).toMatchObject({ content: [] })
      expect(yield* SessionHistory.loadMessageRow(db, row!)).toMatchObject({
        content: [
          { id: "succeeded", native: { call: "succeeded", result: "succeeded" }, state: { status: "completed" } },
          { id: "failed", native: { call: "failed" }, state: { status: "error" } },
        ],
      })
    }).pipe(Effect.provide(partRows)),
  )

  it.effect("projects ended and failed step terminal state", () =>
    Effect.gen(function* () {
      const db = yield* seedSession()
      const endedID = SessionMessage.ID.make("msg_ended")
      const failedID = SessionMessage.ID.make("msg_failed")
      yield* db
        .insert(SessionMessageTable)
        .values([assistantRow(endedID, 0), assistantRow(failedID, 1)])
        .run()
        .pipe(Effect.orDie)

      const service = yield* Bus.Service
      yield* service.publish(SessionEvent.Step.Streamed, {
        sessionID,
        assistantMessageID: endedID,
      })
      yield* service.publish(SessionEvent.Step.Ended, {
        sessionID,
        assistantMessageID: endedID,
        finish: "stop",
        rawFinish: "stop_sequence",
        native: { response: "ended" },
        cost: Money.USD.make(1),
        tokens: { input: 2, output: 3, reasoning: 4, cache: { read: 5, write: 6 } },
        snapshot: Snapshot.ID.make("snap_ended"),
        files: [RelativePath.make("src/ended.ts")],
      })
      yield* service.publish(SessionEvent.Step.Failed, {
        sessionID,
        assistantMessageID: failedID,
        finish: "content-filter",
        rawFinish: "blocked",
        native: { response: "failed" },
        error: { type: "provider.invalid-request", message: "Failed" },
        snapshot: Snapshot.ID.make("snap_failed"),
        files: [RelativePath.make("src/failed.ts")],
      })

      const rows = yield* db
        .select()
        .from(SessionMessageTable)
        .where(eq(SessionMessageTable.session_id, sessionID))
        .orderBy(asc(SessionMessageTable.seq))
        .all()
        .pipe(Effect.orDie)
      const messages = rows.map((row) =>
        Schema.decodeUnknownSync(SessionMessage.Info)({ ...row.data, id: row.id, type: row.type }),
      )
      expect(messages[0]).toMatchObject({
        type: "assistant",
        finish: "stop",
        rawFinish: "stop_sequence",
        native: { response: "ended" },
        cost: Money.USD.make(1),
        tokens: { input: 2, output: 3, reasoning: 4, cache: { read: 5, write: 6 } },
        snapshot: { end: "snap_ended", files: ["src/ended.ts"] },
        time: { streamed: created, completed: created },
      })
      expect(messages[1]).toMatchObject({
        type: "assistant",
        finish: "content-filter",
        rawFinish: "blocked",
        native: { response: "failed" },
        error: { type: "provider.invalid-request", message: "Failed" },
        snapshot: { end: "snap_failed", files: ["src/failed.ts"] },
        time: { completed: created },
      })
    }),
  )

  it.effect("does not overwrite a completed assistant with a late step failure", () =>
    Effect.gen(function* () {
      const db = yield* seedSession()
      const bus = yield* Bus.Service
      const assistantID = SessionMessage.ID.make("msg_completed_before_failure")
      yield* bus.publish(SessionEvent.Step.Started, {
        sessionID,
        assistantMessageID: assistantID,
        agent: build,
        model,
        started: 0,
      })
      yield* bus.publish(SessionEvent.Step.Ended, {
        sessionID,
        assistantMessageID: assistantID,
        finish: "stop",
        cost: Money.USD.make(0),
        tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
      })
      yield* bus.publish(SessionEvent.Step.Failed, {
        sessionID,
        assistantMessageID: assistantID,
        error: { type: "aborted", message: "The step was interrupted" },
      })

      const row = yield* db
        .select()
        .from(SessionMessageTable)
        .where(eq(SessionMessageTable.id, assistantID))
        .get()
        .pipe(Effect.orDie)
      const message = row && Schema.decodeUnknownSync(SessionMessage.Info)({ ...row.data, id: row.id, type: row.type })
      expect(message).toMatchObject({ type: "assistant", finish: "stop", time: { completed: created } })
      expect(message).not.toHaveProperty("error")
    }),
  )

  it.effect("does not revive a stale incomplete assistant projection", () =>
    Effect.gen(function* () {
      const db = yield* seedSession()
      yield* db
        .insert(SessionMessageTable)
        .values([
          assistantRow(SessionMessage.ID.make("msg_assistant_stale"), 0),
          assistantRow(SessionMessage.ID.make("msg_assistant_completed"), 1, {
            created: DateTime.makeUnsafe(1),
            completed: DateTime.makeUnsafe(2),
          }),
        ])
        .run()
        .pipe(Effect.orDie)

      const service = yield* Bus.Service
      yield* service.publish(SessionEvent.Text.Started, {
        sessionID,
        assistantMessageID: SessionMessage.ID.make("msg_assistant_completed"),
        ordinal: 0,
      })

      const rows = yield* db
        .select()
        .from(SessionMessageTable)
        .where(eq(SessionMessageTable.session_id, sessionID))
        .orderBy(asc(SessionMessageTable.id))
        .all()
        .pipe(Effect.orDie)
      const messages = yield* SessionHistory.decodeMessageRows(db, rows).pipe(Effect.orDie)
      expect(messages).toEqual([
        SessionMessage.Assistant.make({
          id: SessionMessage.ID.make("msg_assistant_completed"),
          type: "assistant",
          agent: build,
          model,
          content: [SessionMessage.AssistantText.make({ type: "text", text: "" })],
          time: { created: DateTime.makeUnsafe(1), completed: DateTime.makeUnsafe(2) },
        }),
        SessionMessage.Assistant.make({
          id: SessionMessage.ID.make("msg_assistant_stale"),
          type: "assistant",
          agent: build,
          model,
          content: [],
          time: { created },
        }),
      ])
    }),
  )

  it.effect("bumps session time_updated on step lifecycle events", () =>
    Effect.gen(function* () {
      const db = yield* seedSession({ time_created: 0, time_updated: 0 })
      const bus = yield* Bus.Service
      const updated = () =>
        db.select({ time_updated: SessionTable.time_updated }).from(SessionTable).get().pipe(Effect.orDie)
      const first = SessionMessage.ID.make("msg_touch_first")
      const second = SessionMessage.ID.make("msg_touch_second")

      yield* TestClock.setTime(5)
      yield* bus.publish(SessionEvent.Step.Started, {
        sessionID,
        assistantMessageID: first,
        agent: build,
        model,
        started: 5,
      })
      expect(yield* updated()).toEqual({ time_updated: 5 })

      yield* TestClock.setTime(9)
      yield* bus.publish(SessionEvent.Step.Ended, {
        sessionID,
        assistantMessageID: first,
        finish: "stop",
        cost: Money.USD.make(0),
        tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
      })
      expect(yield* updated()).toEqual({ time_updated: 9 })

      yield* TestClock.setTime(12)
      yield* bus.publish(SessionEvent.Step.Started, {
        sessionID,
        assistantMessageID: second,
        agent: build,
        model,
        started: 12,
      })
      yield* TestClock.setTime(15)
      yield* bus.publish(SessionEvent.Step.Failed, {
        sessionID,
        assistantMessageID: second,
        error: { type: "provider.invalid-request", message: "Failed" },
      })
      expect(yield* updated()).toEqual({ time_updated: 15 })
    }),
  )

  it.effect("leaves a settled inline assistant message untouched when a new step starts", () =>
    Effect.gen(function* () {
      const db = yield* seedSession()
      const bus = yield* Bus.Service
      const settledID = SessionMessage.ID.make("msg_settled_inline")
      const seeded = assistantRow(settledID, 0, { created, completed: created })
      yield* db
        .insert(SessionMessageTable)
        .values({ ...seeded, data: { ...seeded.data, content: [{ type: "text", text: "old answer" }] } })
        .run()
        .pipe(Effect.orDie)
      yield* Bus.reserveSequence(db, sessionID, 0)
      const settledRow = () =>
        db.select().from(SessionMessageTable).where(eq(SessionMessageTable.id, settledID)).get().pipe(Effect.orDie)
      const before = yield* settledRow()

      yield* bus.publish(SessionEvent.Step.Started, {
        sessionID,
        assistantMessageID: SessionMessage.ID.make("msg_next_step"),
        agent: build,
        model,
        started: 1,
      })
      yield* bus.publish(SessionEvent.Execution.Succeeded, { sessionID })

      expect(yield* settledRow()).toEqual(before)
      expect(
        yield* db
          .select()
          .from(SessionPartTable)
          .where(eq(SessionPartTable.message_id, settledID))
          .all()
          .pipe(Effect.orDie),
      ).toEqual([])
    }),
  )

  it.effect("hydrates media:<hash> refs on message and inbox reads", () =>
    Effect.gen(function* () {
      const db = yield* seedSession()
      const bus = yield* Bus.Service
      const inbox = yield* SessionInbox.Service
      const store = yield* SessionStore.Service

      const rawBytes = Buffer.from("externalized-media-payload")
      const base64 = rawBytes.toString("base64")
      const hash = BlobStore.Hash.make("a".repeat(64))
      const uri = `media:${hash}`
      // Only media:<hash> is a ref; a plain path that looks like a media URL is left alone.
      const pathUri = `/api/media/${hash}`

      const blobs = yield* BlobStore.Service
      yield* Effect.promise(async () => {
        await fs.mkdir(path.dirname(blobs.path(hash)), { recursive: true })
        await fs.writeFile(blobs.path(hash), rawBytes)
      })
      yield* db
        .insert(BlobV2Table)
        .values({
          id: BlobStore.ID.create(),
          session_id: sessionID,
          hash,
          mime: "application/pdf",
          bytes: rawBytes.byteLength,
          time_created: 0,
          time_updated: 0,
        })
        .run()
        .pipe(Effect.orDie)

      const userID = SessionMessage.ID.make("msg_read_user")
      const assistantID = SessionMessage.ID.make("msg_read_assistant")
      const inboxID = SessionMessage.ID.make("msg_read_inbox")

      yield* db
        .insert(SessionMessageTable)
        .values([
          {
            id: userID,
            session_id: sessionID,
            type: "user",
            seq: 1,
            time_created: 1,
            data: {
              text: "user attachment",
              files: [
                SessionStored.FileRef.make({
                  uri,
                  mime: "application/pdf",
                  source: { type: "inline" },
                  name: "spec.pdf",
                }),
              ],
              time: { created: 1 },
            },
          },
          {
            id: assistantID,
            session_id: sessionID,
            type: "assistant",
            seq: 2,
            time_created: 2,
            data: {
              agent: build,
              model,
              content: [
                {
                  type: "tool",
                  id: "call_1",
                  name: "read",
                  executed: true,
                  state: {
                    status: "completed",
                    input: { path: "spec.pdf" },
                    content: [
                      SessionStored.ToolFileRef.make({ type: "file", uri, mime: "application/pdf", name: "spec.pdf" }),
                      { type: "file", uri: pathUri, mime: "application/pdf", name: "path.pdf" },
                    ],
                  },
                  time: { created: 2, ran: 2, completed: 2 },
                },
              ],
              time: { created: 2, completed: 2 },
            },
          },
        ])
        .run()
        .pipe(Effect.orDie)

      yield* db
        .insert(SessionInboxTable)
        .values({
          id: inboxID,
          session_id: sessionID,
          type: "user",
          payload: {
            text: "queued attachment",
            files: [
              SessionStored.FileRef.make({
                uri,
                mime: "application/pdf",
                source: { type: "inline" },
                name: "queued.pdf",
              }),
            ],
          },
          delivery: "queue",
          enqueued_seq: 3,
          time_created: 3,
        })
        .run()
        .pipe(Effect.orDie)

      const messages = yield* store.messages({ sessionID, order: "asc" })
      expect(messages).toHaveLength(2)
      expect(messages[0]).toMatchObject({
        id: userID,
        type: "user",
        files: [{ data: base64, mime: "application/pdf", source: { type: "inline" }, name: "spec.pdf" }],
      })
      expect(messages[1]).toMatchObject({
        id: assistantID,
        type: "assistant",
        content: [
          {
            type: "tool",
            state: {
              status: "completed",
              content: [
                {
                  type: "file",
                  uri: `data:application/pdf;base64,${base64}`,
                  mime: "application/pdf",
                  name: "spec.pdf",
                },
                { type: "file", uri: pathUri, mime: "application/pdf", name: "path.pdf" },
              ],
            },
          },
        ],
      })

      expect((yield* store.message(userID))?.message).toEqual(messages[0]!)
      expect(yield* store.context(sessionID)).toEqual(messages)

      const listedInbox = yield* inbox.list(sessionID)
      expect(listedInbox).toHaveLength(1)
      expect(listedInbox[0]).toMatchObject({
        id: inboxID,
        type: "user",
        payload: {
          text: "queued attachment",
          files: [{ data: base64, mime: "application/pdf", source: { type: "inline" }, name: "queued.pdf" }],
        },
      })

      expect(yield* SessionHistory.firstUserMessage(db, sessionID)).toEqual({ id: userID, text: "user attachment" })
      expect(yield* SessionInbox.boundary(db, sessionID, "input")).toEqual({
        _tag: "Promote",
        items: [{ id: inboxID, type: "user", delivery: "queue" }],
      })

      yield* bus.publish(SessionEvent.InboxDelivered, { sessionID, inboxID })
      expect((yield* store.message(inboxID))?.message).toMatchObject({
        id: inboxID,
        type: "user",
        files: [{ data: base64, mime: "application/pdf", source: { type: "inline" }, name: "queued.pdf" }],
      })
      // Delivery keeps the ref in the stored row instead of writing the bytes back inline.
      const delivered = yield* db
        .select({ data: SessionMessageTable.data })
        .from(SessionMessageTable)
        .where(eq(SessionMessageTable.id, inboxID))
        .get()
        .pipe(Effect.orDie)
      expect(delivered?.data).toMatchObject({
        text: "queued attachment",
        files: [{ uri, mime: "application/pdf", source: { type: "inline" }, name: "queued.pdf" }],
      })
      expect(JSON.stringify(delivered?.data)).not.toContain(base64)
    }),
  )

  it.effect("replaces refs to missing blobs with an unavailable placeholder on read", () =>
    Effect.gen(function* () {
      const db = yield* seedSession()
      const inbox = yield* SessionInbox.Service
      const store = yield* SessionStore.Service
      const hash = "b".repeat(64)
      const userID = SessionMessage.ID.make("msg_missing_user")
      const assistantID = SessionMessage.ID.make("msg_missing_assistant")
      const inboxID = SessionMessage.ID.make("msg_missing_inbox")
      const placeholder = Buffer.from("[media unavailable: shot.png (image/png)]").toString("base64")
      const ref = SessionStored.FileRef.make({
        uri: `media:${hash}`,
        mime: "image/png",
        source: { type: "inline" },
        name: "shot.png",
      })

      yield* db
        .insert(SessionMessageTable)
        .values([
          {
            id: userID,
            session_id: sessionID,
            type: "user",
            seq: 1,
            time_created: 1,
            data: {
              text: "gone",
              files: [ref],
              time: { created: 1 },
            },
          },
          {
            id: assistantID,
            session_id: sessionID,
            type: "assistant",
            seq: 2,
            time_created: 2,
            data: {
              agent: build,
              model,
              content: [
                {
                  type: "tool",
                  id: "call_1",
                  name: "read",
                  executed: true,
                  state: {
                    status: "completed",
                    input: { path: "shot.png" },
                    content: [SessionStored.ToolFileRef.make({ type: "file", uri: ref.uri, mime: "image/png" })],
                  },
                  time: { created: 2, ran: 2, completed: 2 },
                },
              ],
              time: { created: 2, completed: 2 },
            },
          },
        ])
        .run()
        .pipe(Effect.orDie)
      yield* db
        .insert(SessionInboxTable)
        .values({
          id: inboxID,
          session_id: sessionID,
          type: "user",
          payload: { text: "queued", files: [ref] },
          delivery: "queue",
          enqueued_seq: 3,
          time_created: 3,
        })
        .run()
        .pipe(Effect.orDie)

      const messages = yield* store.messages({ sessionID, order: "asc" })
      expect(messages[0]).toMatchObject({
        files: [{ data: placeholder, mime: "text/plain", source: { type: "inline" }, name: "shot.png" }],
      })
      expect(messages[1]).toMatchObject({
        content: [{ state: { content: [{ type: "text", text: "[media unavailable: image/png]" }] } }],
      })
      expect(yield* store.context(sessionID)).toEqual(messages)
      const listed = yield* inbox.list(sessionID)
      expect(listed[0]).toMatchObject({ payload: { files: [{ data: placeholder, mime: "text/plain" }] } })
      expect(JSON.stringify([messages, listed])).not.toContain(hash)
    }),
  )

  it.effect("names ref attachments in kept text without reading their blobs", () =>
    Effect.gen(function* () {
      const db = yield* seedSession()
      const store = yield* SessionStore.Service
      const userID = SessionMessage.ID.make("msg_kept_user")
      const compactionID = SessionMessage.ID.make("msg_kept_compaction")
      const {
        id: _,
        type: __,
        ...compaction
      } = encodeMessage(
        SessionMessage.CompactionCompleted.make({
          id: compactionID,
          type: "compaction",
          status: "completed",
          reason: "manual",
          summary: "summary",
          metadata: { keepID: userID },
          time: { created },
        }),
      )
      yield* db
        .insert(SessionMessageTable)
        .values([
          {
            id: userID,
            session_id: sessionID,
            type: "user",
            seq: 1,
            time_created: 1,
            data: {
              text: "look",
              files: [
                SessionStored.FileRef.make({
                  uri: `media:${"c".repeat(64)}`,
                  mime: "image/png",
                  source: { type: "inline" },
                  name: "shot.png",
                }),
              ],
              time: { created: 1 },
            },
          },
          { id: compactionID, session_id: sessionID, type: "compaction", seq: 2, time_created: 2, data: compaction },
        ])
        .run()
        .pipe(Effect.orDie)

      // The blob is missing, so a hydrated read would name a text/plain placeholder instead.
      expect(yield* store.context(sessionID)).toMatchObject([
        { id: compactionID, metadata: { recent: "[User]: look\n[Attached image/png: shot.png]" } },
      ])
    }),
  )

  it.effect("keeps media inline unless experimental.media_blob is on", () =>
    Effect.gen(function* () {
      const db = yield* seedSession()
      const inbox = yield* SessionInbox.Service
      const id = SessionMessage.ID.make("msg_media_inline")
      yield* inbox.admit({
        id,
        sessionID,
        item: { type: "user", payload: { text: "inline", files: [attachment("shot.png")] }, delivery: "queue" },
      })

      const row = yield* db
        .select()
        .from(SessionInboxTable)
        .where(eq(SessionInboxTable.id, id))
        .get()
        .pipe(Effect.orDie)
      expect(row?.payload).toEqual({ text: "inline", files: [attachment("shot.png")] })
      expect(yield* db.select().from(BlobV2Table).all().pipe(Effect.orDie)).toEqual([])
      expect(yield* db.select().from(BlobRefTable).all().pipe(Effect.orDie)).toEqual([])
    }),
  )

  it.effect("stores media once and refs it from inbox, message, and tool rows when experimental.media_blob is on", () =>
    Effect.gen(function* () {
      const db = yield* seedSession()
      const bus = yield* Bus.Service
      const inbox = yield* SessionInbox.Service
      const store = yield* SessionStore.Service
      const hash = BlobStore.Bytes.of(png).hash
      const uri = SessionStored.ref(hash)
      const id = SessionMessage.ID.make("msg_media_user")
      const files = [attachment("shot.png"), attachment("copy.png")]
      const refs = [
        { mime: "image/png", source: { type: "inline" }, name: "shot.png", uri },
        { mime: "image/png", source: { type: "inline" }, name: "copy.png", uri },
      ]

      yield* inbox.admit({ id, sessionID, item: { type: "user", payload: { text: "look", files }, delivery: "steer" } })
      const queued = yield* db
        .select()
        .from(SessionInboxTable)
        .where(eq(SessionInboxTable.id, id))
        .get()
        .pipe(Effect.orDie)
      expect(queued?.payload).toEqual({ text: "look", files: refs })
      expect(yield* inbox.list(sessionID)).toMatchObject([{ id, payload: { text: "look", files } }])

      const delivered = yield* bus.publish(SessionEvent.InboxDelivered, { sessionID, inboxID: id })
      const message = yield* db
        .select()
        .from(SessionMessageTable)
        .where(eq(SessionMessageTable.id, id))
        .get()
        .pipe(Effect.orDie)
      expect(message?.data).toMatchObject({ text: "look", files: refs })
      expect((yield* store.message(id))?.message).toMatchObject({ type: "user", files })

      const assistantMessageID = SessionMessage.ID.make("msg_media_tool")
      yield* db.insert(SessionMessageTable).values(assistantRow(assistantMessageID, 0)).run().pipe(Effect.orDie)
      yield* bus.publish(SessionEvent.Tool.Input.Started, { sessionID, assistantMessageID, id: "shot", name: "shot" })
      yield* bus.publish(SessionEvent.Tool.Called, {
        sessionID,
        assistantMessageID,
        id: "shot",
        input: {},
        executed: true,
      })
      yield* bus.publish(SessionEvent.Tool.Success, {
        sessionID,
        assistantMessageID,
        id: "shot",
        content: [{ type: "file", uri: `data:image/png;base64,${png.toString("base64")}`, mime: "image/png" }],
        executed: true,
      })
      const tool = yield* db
        .select()
        .from(SessionPartTable)
        .where(and(eq(SessionPartTable.message_id, assistantMessageID), eq(SessionPartTable.call_id, "shot")))
        .get()
        .pipe(Effect.orDie)
      expect(tool?.data).toMatchObject({
        state: { status: "completed", content: [{ type: "file", uri, mime: "image/png" }] },
      })
      expect((yield* store.message(assistantMessageID))?.message).toMatchObject({
        content: [
          {
            state: {
              content: [{ type: "file", uri: `data:image/png;base64,${png.toString("base64")}`, mime: "image/png" }],
            },
          },
        ],
      })

      // One row for the session's copy of these bytes, shared by the prompt, its message and the tool result.
      expect(
        yield* db
          .select({
            session: BlobV2Table.session_id,
            hash: BlobV2Table.hash,
            mime: BlobV2Table.mime,
            bytes: BlobV2Table.bytes,
          })
          .from(BlobV2Table)
          .all()
          .pipe(Effect.orDie),
      ).toEqual([{ session: sessionID, hash, mime: "image/png", bytes: png.byteLength }])
      expect((yield* refRows).map((ref) => ({ message: ref.message, hash: ref.hash, seq: ref.seq }))).toEqual([
        { message: assistantMessageID, hash, seq: 0 },
        { message: id, hash, seq: delivered.durable?.seq },
      ])
    }).pipe(Effect.provide(mediaBlobPartRows)),
  )

  it.effect("deletes a cancelled inbox row's blob refs and blobs", () =>
    Effect.gen(function* () {
      const db = yield* seedSession()
      const inbox = yield* SessionInbox.Service
      const id = SessionMessage.ID.make("msg_media_cancel")
      yield* inbox.admit({
        id,
        sessionID,
        item: { type: "user", payload: { text: "later", files: [attachment("shot.png")] }, delivery: "queue" },
      })
      expect(yield* db.select().from(BlobRefTable).all().pipe(Effect.orDie)).toHaveLength(1)
      expect(yield* db.select().from(BlobV2Table).all().pipe(Effect.orDie)).toHaveLength(1)

      yield* inbox.cancel({ id, sessionID })
      expect(yield* db.select().from(BlobRefTable).all().pipe(Effect.orDie)).toEqual([])
      expect(yield* db.select().from(BlobV2Table).all().pipe(Effect.orDie)).toEqual([])
    }).pipe(Effect.provide(mediaBlob)),
  )

  it.effect(
    "never takes over or removes a blob no ref links to, such as a video with the same bytes, nor deletes one a message shows",
    () =>
      Effect.gen(function* () {
        const db = yield* seedSession()
        const inbox = yield* SessionInbox.Service
        const blobs = yield* BlobStore.Service
        const video = BlobStore.ID.create()
        yield* db
          .insert(BlobV2Table)
          .values({
            id: video,
            session_id: sessionID,
            hash: BlobStore.Bytes.of(png).hash,
            mime: "image/png",
            bytes: png.byteLength,
            time_created: 0,
            time_updated: 0,
          })
          .run()
          .pipe(Effect.orDie)
        const id = SessionMessage.ID.make("msg_media_beside_video")
        yield* inbox.admit({
          id,
          sessionID,
          item: { type: "user", payload: { text: "same bytes", files: [attachment("shot.png")] }, delivery: "queue" },
        })
        const linked = yield* db.select({ id: BlobRefTable.blob_id }).from(BlobRefTable).all().pipe(Effect.orDie)
        expect(linked).toHaveLength(1)
        expect(linked[0]!.id).not.toBe(video)
        // Deleting it through the blob API would leave the message naming bytes nothing keeps.
        expect((yield* blobs.remove(linked[0]!.id).pipe(Effect.flip))._tag).toBe("BlobStore.InUseError")
        expect(yield* db.select().from(BlobRefTable).all().pipe(Effect.orDie)).toHaveLength(1)

        yield* inbox.cancel({ id, sessionID })
        expect(yield* db.select({ id: BlobV2Table.id }).from(BlobV2Table).all().pipe(Effect.orDie)).toEqual([
          { id: video },
        ])
        expect(yield* Effect.promise(() => fs.stat(blobs.path(BlobStore.Bytes.of(png).hash)).then(() => true))).toBe(
          true,
        )
      }).pipe(Effect.provide(mediaBlob)),
  )

  it.effect("keeps reading, forking and releasing pre-blob-store media left in the legacy SQLite tables", () =>
    Effect.gen(function* () {
      const db = yield* seedSession()
      const bus = yield* Bus.Service
      const store = yield* SessionStore.Service
      const hash = BlobStore.Bytes.of(png).hash
      const legacyID = SessionMessage.ID.make("msg_legacy_media")
      yield* db
        .insert(LegacyBlobTable)
        .values({ hash, mime: "image/png", bytes: png.byteLength, width: 3, height: 2, data: png, time_created: 1 })
        .run()
        .pipe(Effect.orDie)
      yield* db
        .insert(SessionMessageTable)
        .values({
          id: legacyID,
          session_id: sessionID,
          type: "user",
          seq: 1,
          time_created: 1,
          data: {
            text: "old paste",
            files: [{ uri: SessionStored.ref(hash), mime: "image/png", source: { type: "inline" }, name: "old.png" }],
            time: { created: 1 },
          },
        })
        .run()
        .pipe(Effect.orDie)
      yield* db
        .insert(LegacyBlobRefTable)
        .values({ session_id: sessionID, message_id: legacyID, hash, seq: 1 })
        .run()
        .pipe(Effect.orDie)

      // Hydrated read, ref-preserving read, and direct media read all serve the legacy row.
      const hydrated = yield* store.messages({ sessionID, order: "asc" })
      expect(hydrated[0]?.type === "user" && hydrated[0].files?.[0]).toMatchObject({
        data: png.toString("base64"),
        name: "old.png",
      })
      const withRefs = yield* store.messagesWithRefs({ sessionID, order: "asc" })
      expect(withRefs[0]?.type === "user" && withRefs[0].files?.[0]).toMatchObject({
        uri: SessionStored.ref(hash),
        bytes: png.byteLength,
        width: 3,
        height: 2,
      })
      expect((yield* SessionBlob.read(db, hash))?.data.equals(png)).toBe(true)

      // Forking preserves a legacy ref for the child, so deleting the parent keeps the bytes until the child goes too.
      const childID = Session.ID.make("ses_legacy_fork")
      yield* bus.publish(SessionEvent.Forked, {
        sessionID: childID,
        parentID: sessionID,
        boundary: { type: "through", messageID: legacyID },
      })
      yield* bus.publish(SessionEvent.Deleted, { sessionID })
      expect((yield* SessionBlob.read(db, hash))?.data.equals(png)).toBe(true)

      yield* bus.publish(SessionEvent.Deleted, { sessionID: childID })
      expect(yield* SessionBlob.read(db, hash)).toBeUndefined()
      expect(yield* db.select().from(LegacyBlobTable).all().pipe(Effect.orDie)).toHaveLength(0)
      expect(yield* db.select().from(LegacyBlobRefTable).all().pipe(Effect.orDie)).toHaveLength(0)
    }).pipe(Effect.provide(mediaBlob)),
  )

  it.effect("names the stored, read-only file of each pasted attachment read back from the blob store", () =>
    Effect.gen(function* () {
      yield* seedSession()
      const bus = yield* Bus.Service
      const inbox = yield* SessionInbox.Service
      const store = yield* SessionStore.Service
      const blobs = yield* BlobStore.Service
      const id = SessionMessage.ID.make("msg_media_path")
      yield* inbox.admit({
        id,
        sessionID,
        item: {
          type: "user",
          payload: {
            text: "look",
            files: [attachment("shot.png"), attachment("notes.txt", Buffer.from("t"), "text/plain")],
          },
          delivery: "steer",
        },
      })
      yield* bus.publish(SessionEvent.InboxDelivered, { sessionID, inboxID: id })
      const message = (yield* store.message(id))!.message
      const paths = SessionBlob.attachmentPaths(blobs, [message])
      const [image, text] = (message.type === "user" ? message.files : undefined) as FileAttachment[]
      const stored = blobs.path(BlobStore.Bytes.of(png).hash)
      expect(paths.get(image!)).toBe(stored)
      expect(paths.has(text!)).toBe(false)
      expect((yield* Effect.promise(() => fs.stat(stored))).mode & 0o222).toBe(0)
      // Pre-flag inline attachments that were never stored as blob refs are skipped without re-hashing their bytes.
      const other = Buffer.from("never stored as ref")
      const fresh = SessionMessage.User.make({
        id,
        type: "user",
        text: "look",
        files: [attachment("other.bin", other, "application/octet-stream")],
        time: { created },
      })
      expect(SessionBlob.attachmentPaths(blobs, [fresh]).size).toBe(0)
    }).pipe(Effect.provide(mediaBlob)),
  )

  it.effect("deletes reverted messages' blob refs and the blobs only they referenced", () =>
    Effect.gen(function* () {
      const db = yield* seedSession()
      const bus = yield* Bus.Service
      const inbox = yield* SessionInbox.Service
      const text = Buffer.from("reverted attachment")
      const deliver = (id: SessionMessage.ID, files: ReturnType<typeof attachment>[]) =>
        Effect.gen(function* () {
          yield* inbox.admit({ id, sessionID, item: { type: "user", payload: { text: id, files }, delivery: "steer" } })
          yield* bus.publish(SessionEvent.InboxDelivered, { sessionID, inboxID: id })
        })
      const kept = SessionMessage.ID.make("msg_media_kept")
      const reverted = SessionMessage.ID.make("msg_media_reverted")
      const shared = SessionMessage.ID.make("msg_media_shared")
      yield* deliver(kept, [attachment("shot.png")])
      yield* deliver(reverted, [attachment("notes.bin", text, "application/octet-stream")])
      yield* deliver(shared, [attachment("again.png")])
      expect(yield* db.select().from(BlobRefTable).all().pipe(Effect.orDie)).toHaveLength(3)

      yield* bus.publish(SessionEvent.RevertEvent.Committed, { sessionID, to: reverted })
      expect((yield* refRows).map((ref) => ({ message: ref.message, hash: ref.hash }))).toEqual([
        { message: kept, hash: BlobStore.Bytes.of(png).hash },
      ])
      expect(yield* db.select({ hash: BlobV2Table.hash }).from(BlobV2Table).all().pipe(Effect.orDie)).toEqual([
        { hash: BlobStore.Bytes.of(png).hash },
      ])
    }).pipe(Effect.provide(mediaBlob)),
  )

  it.effect("keeps a blob while a fork references it and deletes it with the last session", () =>
    Effect.gen(function* () {
      const db = yield* seedSession()
      const bus = yield* Bus.Service
      const inbox = yield* SessionInbox.Service
      const id = SessionMessage.ID.make("msg_media_forked")
      const childID = Session.ID.make("ses_media_fork")
      yield* inbox.admit({
        id,
        sessionID,
        item: { type: "user", payload: { text: "fork me", files: [attachment("shot.png")] }, delivery: "steer" },
      })
      yield* bus.publish(SessionEvent.InboxDelivered, { sessionID, inboxID: id })
      yield* bus.publish(SessionEvent.Forked, {
        sessionID: childID,
        parentID: sessionID,
        boundary: { type: "through", messageID: id },
      })
      expect(
        yield* db.select({ session: BlobRefTable.session_id }).from(BlobRefTable).all().pipe(Effect.orDie),
      ).toEqual(expect.arrayContaining([{ session: sessionID }, { session: childID }]))

      yield* bus.publish(SessionEvent.Deleted, { sessionID })
      expect(
        yield* db.select({ session: BlobRefTable.session_id }).from(BlobRefTable).all().pipe(Effect.orDie),
      ).toEqual([{ session: childID }])
      expect(yield* db.select().from(BlobV2Table).all().pipe(Effect.orDie)).toHaveLength(1)

      yield* bus.publish(SessionEvent.Deleted, { sessionID: childID })
      expect(yield* db.select().from(BlobRefTable).all().pipe(Effect.orDie)).toEqual([])
      expect(yield* db.select().from(BlobV2Table).all().pipe(Effect.orDie)).toEqual([])
    }).pipe(Effect.provide(mediaBlob)),
  )

  it.effect("keeps a blob on a referenced fork without copying refs until the parent is deleted", () =>
    Effect.gen(function* () {
      const db = yield* seedSession()
      const bus = yield* Bus.Service
      const inbox = yield* SessionInbox.Service
      const store = yield* SessionStore.Service
      const id = SessionMessage.ID.make("msg_media_ref_forked")
      const childID = Session.ID.make("ses_media_ref_fork")
      yield* inbox.admit({
        id,
        sessionID,
        item: { type: "user", payload: { text: "fork me", files: [attachment("shot.png")] }, delivery: "steer" },
      })
      yield* bus.publish(SessionEvent.InboxDelivered, { sessionID, inboxID: id })
      yield* bus
        .publish(SessionEvent.Forked, {
          sessionID: childID,
          parentID: sessionID,
          boundary: { type: "through", messageID: id },
        })
        .pipe(Effect.provideService(SessionLineage.ForkReferenced, true))
      expect(
        yield* db.select({ session: BlobRefTable.session_id }).from(BlobRefTable).all().pipe(Effect.orDie),
      ).toEqual([{ session: sessionID }])

      yield* bus.publish(SessionEvent.Deleted, { sessionID })
      expect(
        yield* db.select({ session: BlobRefTable.session_id }).from(BlobRefTable).all().pipe(Effect.orDie),
      ).toEqual([{ session: childID }])
      const [hydrated] = yield* store.messages({ sessionID: childID, order: "asc" })
      expect(hydrated?.type === "user" ? hydrated.files?.[0]?.name : undefined).toBe("shot.png")

      yield* bus.publish(SessionEvent.Deleted, { sessionID: childID })
      expect(yield* db.select().from(BlobRefTable).all().pipe(Effect.orDie)).toEqual([])
      expect(yield* db.select().from(BlobV2Table).all().pipe(Effect.orDie)).toEqual([])
    }).pipe(Effect.provide(mediaBlob)),
  )

  it.effect("keeps a tool part's blob while a fork references it", () =>
    Effect.gen(function* () {
      const db = yield* seedSession()
      const bus = yield* Bus.Service
      const assistantMessageID = SessionMessage.ID.make("msg_media_tool_forked")
      const childID = Session.ID.make("ses_media_tool_fork")
      yield* bus.publish(SessionEvent.Step.Started, { sessionID, assistantMessageID, agent: build, model, started: 1 })
      yield* bus.publish(SessionEvent.Tool.Input.Started, { sessionID, assistantMessageID, id: "shot", name: "shot" })
      yield* bus.publish(SessionEvent.Tool.Called, {
        sessionID,
        assistantMessageID,
        id: "shot",
        input: {},
        executed: true,
      })
      yield* bus.publish(SessionEvent.Tool.Success, {
        sessionID,
        assistantMessageID,
        id: "shot",
        content: [{ type: "file", uri: `data:image/png;base64,${png.toString("base64")}`, mime: "image/png" }],
        executed: true,
      })
      yield* bus.publish(SessionEvent.Step.Ended, {
        sessionID,
        assistantMessageID,
        finish: "stop",
        cost: Money.USD.make(0),
        tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
      })
      yield* bus.publish(SessionEvent.Forked, {
        sessionID: childID,
        parentID: sessionID,
        boundary: { type: "through", messageID: assistantMessageID },
      })

      yield* bus.publish(SessionEvent.Deleted, { sessionID })
      expect(
        yield* db.select({ session: BlobRefTable.session_id }).from(BlobRefTable).all().pipe(Effect.orDie),
      ).toEqual([{ session: childID }])
      expect(yield* db.select().from(BlobV2Table).all().pipe(Effect.orDie)).toHaveLength(1)

      yield* bus.publish(SessionEvent.Deleted, { sessionID: childID })
      expect(yield* db.select().from(BlobV2Table).all().pipe(Effect.orDie)).toEqual([])
    }).pipe(Effect.provide(mediaBlob)),
  )

  it.effect("releases a tool's blob when a content update drops its ref", () =>
    Effect.gen(function* () {
      const db = yield* seedSession()
      const bus = yield* Bus.Service
      const assistantMessageID = SessionMessage.ID.make("msg_media_rewritten")
      yield* db.insert(SessionMessageTable).values(assistantRow(assistantMessageID, 0)).run().pipe(Effect.orDie)
      yield* bus.publish(SessionEvent.Tool.Input.Started, { sessionID, assistantMessageID, id: "shot", name: "shot" })
      yield* bus.publish(SessionEvent.Tool.Called, {
        sessionID,
        assistantMessageID,
        id: "shot",
        input: {},
        executed: true,
      })
      yield* bus.publish(SessionEvent.Tool.Success, {
        sessionID,
        assistantMessageID,
        id: "shot",
        content: [{ type: "file", uri: `data:image/png;base64,${png.toString("base64")}`, mime: "image/png" }],
        executed: true,
      })
      expect(yield* db.select().from(BlobRefTable).all().pipe(Effect.orDie)).toHaveLength(1)
      expect(yield* db.select().from(BlobV2Table).all().pipe(Effect.orDie)).toHaveLength(1)

      yield* bus.publish(SessionEvent.MessageContentUpdated, { sessionID, messageID: assistantMessageID, content: [] })
      expect(yield* db.select().from(BlobRefTable).all().pipe(Effect.orDie)).toEqual([])
      expect(yield* db.select().from(BlobV2Table).all().pipe(Effect.orDie)).toEqual([])
    }).pipe(Effect.provide(mediaBlob)),
  )

  it.effect(
    "stores interleaved assistant parts in session_part by ordinal across out-of-order tool completions and forks",
    () =>
      Effect.gen(function* () {
        const db = yield* seedSession()
        const bus = yield* Bus.Service
        const assistantMessageID = SessionMessage.ID.make("msg_interleaved")

        yield* bus.publish(SessionEvent.Step.Started, {
          sessionID,
          assistantMessageID,
          agent: build,
          model,
          started: 1,
        })
        yield* bus.publish(SessionEvent.Reasoning.Started, { sessionID, assistantMessageID, ordinal: 0 })
        yield* bus.publish(SessionEvent.Reasoning.Ended, {
          sessionID,
          assistantMessageID,
          ordinal: 0,
          text: "plan first",
        })
        yield* bus.publish(SessionEvent.Text.Started, { sessionID, assistantMessageID, ordinal: 1 })
        yield* bus.publish(SessionEvent.Text.Ended, {
          sessionID,
          assistantMessageID,
          ordinal: 1,
          text: "running two tools",
        })
        yield* bus.publish(SessionEvent.Tool.Input.Started, {
          sessionID,
          assistantMessageID,
          id: "call_first",
          name: "read",
        })
        yield* bus.publish(SessionEvent.Tool.Called, {
          sessionID,
          assistantMessageID,
          id: "call_first",
          input: { file: "a.ts" },
          executed: true,
        })
        yield* bus.publish(SessionEvent.Tool.Input.Started, {
          sessionID,
          assistantMessageID,
          id: "call_second",
          name: "read",
        })
        yield* bus.publish(SessionEvent.Tool.Called, {
          sessionID,
          assistantMessageID,
          id: "call_second",
          input: { file: "b.ts" },
          executed: true,
        })
        // Complete the second tool before the first tool
        yield* bus.publish(SessionEvent.Tool.Success, {
          sessionID,
          assistantMessageID,
          id: "call_second",
          content: [{ type: "text", text: "b contents" }],
          executed: true,
        })
        yield* bus.publish(SessionEvent.Tool.Success, {
          sessionID,
          assistantMessageID,
          id: "call_first",
          content: [{ type: "text", text: "a contents" }],
          executed: true,
        })
        yield* bus.publish(SessionEvent.Text.Started, { sessionID, assistantMessageID, ordinal: 4 })
        yield* bus.publish(SessionEvent.Text.Ended, {
          sessionID,
          assistantMessageID,
          ordinal: 4,
          text: "all done",
        })
        yield* bus.publish(SessionEvent.Step.Ended, {
          sessionID,
          assistantMessageID,
          finish: "stop",
          cost: Money.USD.make(0),
          tokens: { input: 10, output: 5, reasoning: 2, cache: { read: 0, write: 0 } },
        })

        const envelope = yield* db
          .select()
          .from(SessionMessageTable)
          .where(eq(SessionMessageTable.id, assistantMessageID))
          .get()
          .pipe(Effect.orDie)
        expect(envelope?.data).toMatchObject({ content: [] })

        const parts = yield* db
          .select()
          .from(SessionPartTable)
          .where(eq(SessionPartTable.message_id, assistantMessageID))
          .orderBy(asc(SessionPartTable.ordinal))
          .all()
          .pipe(Effect.orDie)
        expect(parts.map((row) => ({ ordinal: row.ordinal, type: row.type, callID: row.call_id }))).toEqual([
          { ordinal: 0, type: "reasoning", callID: null },
          { ordinal: 1, type: "text", callID: null },
          { ordinal: 2, type: "tool", callID: "call_first" },
          { ordinal: 3, type: "tool", callID: "call_second" },
          { ordinal: 4, type: "text", callID: null },
        ])

        const forkedSessionID = Session.ID.make("ses_projected_fork")
        yield* bus.publish(SessionEvent.Forked, {
          sessionID: forkedSessionID,
          parentID: sessionID,
          boundary: { type: "through", messageID: assistantMessageID },
        })
        const forkedMessage = yield* db
          .select()
          .from(SessionMessageTable)
          .where(eq(SessionMessageTable.session_id, forkedSessionID))
          .get()
          .pipe(Effect.orDie)
        const loadedFork = yield* SessionHistory.loadMessageRow(db, forkedMessage!).pipe(Effect.orDie)
        expect(loadedFork).toMatchObject({
          type: "assistant",
          content: [
            { type: "reasoning", text: "plan first" },
            { type: "text", text: "running two tools" },
            { type: "tool", id: "call_first", state: { status: "completed" } },
            { type: "tool", id: "call_second", state: { status: "completed" } },
            { type: "text", text: "all done" },
          ],
        })
      }).pipe(Effect.provide(partRows)),
  )

  it.effect("appends inline content after existing session_part rows when splitting an inline assistant row", () =>
    Effect.gen(function* () {
      const db = yield* seedSession()
      const bus = yield* Bus.Service
      const conflictID = SessionMessage.ID.make("msg_conflict_replace")

      // Simulate a downgrade: part rows (ordinals 0..2) exist, then an older build wrote inline content
      yield* db
        .insert(SessionMessageTable)
        .values({
          id: conflictID,
          session_id: sessionID,
          seq: 1,
          type: "assistant",
          time_created: 10,
          time_updated: 20,
          data: {
            agent: build,
            model,
            content: [
              { type: "reasoning", text: "fresh inline reasoning", time: { created: 10, completed: 12 } },
              { type: "text", text: "fresh inline text" },
            ],
            time: { created: 10 },
          },
        })
        .run()
        .pipe(Effect.orDie)
      yield* db
        .insert(SessionPartTable)
        .values([
          {
            message_id: conflictID,
            session_id: sessionID,
            ordinal: 0,
            type: "text",
            call_id: null,
            time_created: 1,
            time_updated: 1,
            data: { type: "text", text: "stale part 0" },
          },
          {
            message_id: conflictID,
            session_id: sessionID,
            ordinal: 1,
            type: "text",
            call_id: null,
            time_created: 2,
            time_updated: 2,
            data: { type: "text", text: "stale part 1" },
          },
          {
            message_id: conflictID,
            session_id: sessionID,
            ordinal: 2,
            type: "text",
            call_id: null,
            time_created: 3,
            time_updated: 3,
            data: { type: "text", text: "stale trailing part 2" },
          },
        ])
        .run()
        .pipe(Effect.orDie)

      yield* bus.publish(SessionEvent.Text.Started, {
        sessionID,
        assistantMessageID: conflictID,
        ordinal: 5,
      })
      yield* bus.publish(SessionEvent.Text.Ended, {
        sessionID,
        assistantMessageID: conflictID,
        ordinal: 5,
        text: "appended after split",
      })

      const messageRow = yield* db
        .select()
        .from(SessionMessageTable)
        .where(eq(SessionMessageTable.id, conflictID))
        .get()
        .pipe(Effect.orDie)
      expect(messageRow?.data).toMatchObject({ content: [] })

      const partRows = yield* db
        .select()
        .from(SessionPartTable)
        .where(eq(SessionPartTable.message_id, conflictID))
        .orderBy(asc(SessionPartTable.ordinal))
        .all()
        .pipe(Effect.orDie)
      expect(partRows.map((row) => ({ ordinal: row.ordinal, data: row.data }))).toMatchObject([
        { ordinal: 0, data: { type: "text", text: "stale part 0" } },
        { ordinal: 1, data: { type: "text", text: "stale part 1" } },
        { ordinal: 2, data: { type: "text", text: "stale trailing part 2" } },
        { ordinal: 3, data: { type: "reasoning", text: "fresh inline reasoning" } },
        { ordinal: 4, data: { type: "text", text: "fresh inline text" } },
        { ordinal: 5, data: { type: "text", text: "appended after split" } },
      ])
    }),
  )

  it.effect("splits inline media out of a session_part tool row for offline blob backfills", () =>
    Effect.sync(() => {
      const hash = BlobStore.Bytes.of(png).hash
      const split = SessionBlob.split({
        type: "tool",
        id: "call_shot",
        name: "shot",
        state: {
          status: "completed",
          input: {},
          content: [{ type: "file", uri: `data:image/png;base64,${png.toString("base64")}`, mime: "image/png" }],
          time: { created: 1, completed: 2 },
        },
      })
      expect(split.moved).toBe(true)
      expect(split.blobs.map((blob) => blob.hash)).toEqual([hash])
      expect(split.data).toMatchObject({
        type: "tool",
        state: {
          status: "completed",
          content: [{ type: "file", uri: SessionStored.ref(hash), mime: "image/png" }],
        },
      })
    }),
  )

  // A newer release wrote this in-progress message's parts as session_part rows, then the user rolled back.
  it.effect("keeps projecting into session_part rows a newer release wrote for an in-progress message", () =>
    Effect.gen(function* () {
      const db = yield* seedSession()
      const bus = yield* Bus.Service
      const store = yield* SessionStore.Service
      const assistantMessageID = SessionMessage.ID.make("msg_rolled_back")
      yield* db.insert(SessionMessageTable).values(assistantRow(assistantMessageID, 0)).run().pipe(Effect.orDie)
      yield* db
        .insert(SessionPartTable)
        .values([
          {
            message_id: assistantMessageID,
            session_id: sessionID,
            ordinal: 0,
            type: "text",
            call_id: null,
            time_created: 1,
            time_updated: 1,
            data: { type: "text", text: "before rollback" },
          },
          {
            message_id: assistantMessageID,
            session_id: sessionID,
            ordinal: 1,
            type: "tool",
            call_id: "call_a",
            time_created: 1,
            time_updated: 1,
            data: {
              type: "tool",
              id: "call_a",
              name: "read",
              executed: true,
              state: { status: "running", input: { path: "a.ts" }, metadata: {} },
              time: { created: 1, ran: 1 },
            },
          },
        ])
        .run()
        .pipe(Effect.orDie)

      yield* TestClock.setTime(5)
      yield* bus.publish(SessionEvent.Tool.Success, {
        sessionID,
        assistantMessageID,
        id: "call_a",
        content: [{ type: "text", text: "export {}" }],
        executed: true,
      })
      yield* bus.publish(SessionEvent.Text.Started, { sessionID, assistantMessageID, ordinal: 1 })
      yield* bus.publish(SessionEvent.Text.Ended, { sessionID, assistantMessageID, ordinal: 1, text: "after rollback" })
      yield* bus.publish(SessionEvent.Tool.Input.Started, { sessionID, assistantMessageID, id: "call_b", name: "grep" })

      expect((yield* store.message(assistantMessageID))?.message).toMatchObject({
        content: [
          { type: "text", text: "before rollback" },
          {
            type: "tool",
            id: "call_a",
            state: { status: "completed", content: [{ type: "text", text: "export {}" }] },
          },
          { type: "text", text: "after rollback" },
          { type: "tool", id: "call_b", state: { status: "streaming" } },
        ],
      })
      const row = yield* db
        .select({ data: SessionMessageTable.data })
        .from(SessionMessageTable)
        .where(eq(SessionMessageTable.id, assistantMessageID))
        .get()
        .pipe(Effect.orDie)
      expect(row?.data).toMatchObject({ content: [] })
      expect(
        yield* db
          .select({
            ordinal: SessionPartTable.ordinal,
            type: SessionPartTable.type,
            call: SessionPartTable.call_id,
            updated: SessionPartTable.time_updated,
          })
          .from(SessionPartTable)
          .where(eq(SessionPartTable.message_id, assistantMessageID))
          .orderBy(asc(SessionPartTable.ordinal))
          .all()
          .pipe(Effect.orDie),
      ).toEqual([
        { ordinal: 0, type: "text", call: null, updated: 1 },
        { ordinal: 1, type: "tool", call: "call_a", updated: 5 },
        { ordinal: 2, type: "text", call: null, updated: 5 },
        { ordinal: 3, type: "tool", call: "call_b", updated: 5 },
      ])
    }),
  )

  it.effect("forks a settled message whose parts are in session_part with its content", () =>
    Effect.gen(function* () {
      const db = yield* seedSession()
      const bus = yield* Bus.Service
      const store = yield* SessionStore.Service
      const messageID = SessionMessage.ID.make("msg_split_settled")
      const childID = Session.ID.make("ses_split_fork")
      yield* db
        .insert(SessionMessageTable)
        .values(assistantRow(messageID, 0, { created, completed: created }))
        .run()
        .pipe(Effect.orDie)
      yield* db
        .insert(SessionPartTable)
        .values({
          message_id: messageID,
          session_id: sessionID,
          ordinal: 0,
          type: "text",
          call_id: null,
          time_created: 0,
          time_updated: 0,
          data: { type: "text", text: "split answer" },
        })
        .run()
        .pipe(Effect.orDie)
      yield* bus.publish(SessionEvent.Forked, {
        sessionID: childID,
        parentID: sessionID,
        boundary: { type: "through", messageID },
      })
      expect(yield* store.messages({ sessionID: childID, order: "asc" })).toMatchObject([
        { type: "assistant", content: [{ type: "text", text: "split answer" }] },
      ])
    }),
  )

  it.effect("persists root cache affinity across nested forks, subagents, deleted parents, and legacy rows", () =>
    Effect.gen(function* () {
      const db = yield* seedSession()
      const bus = yield* Bus.Service
      const store = yield* SessionStore.Service
      const messageID = SessionMessage.ID.make("msg_affinity_root")
      yield* db
        .insert(SessionMessageTable)
        .values(assistantRow(messageID, 0, { created, completed: created }))
        .run()
        .pipe(Effect.orDie)
      const f1 = Session.ID.make("ses_affinity_f1")
      const f2 = Session.ID.make("ses_affinity_f2")
      const sub = Session.ID.make("ses_affinity_sub")
      const legacy = Session.ID.make("ses_affinity_legacy")
      yield* bus.publish(SessionEvent.Forked, {
        sessionID: f1,
        parentID: sessionID,
        boundary: { type: "through", messageID },
      })
      const [f1Msg] = yield* store.messages({ sessionID: f1, order: "asc" })
      yield* bus.publish(SessionEvent.Forked, {
        sessionID: f2,
        parentID: f1,
        boundary: { type: "through", messageID: f1Msg!.id },
      })
      yield* bus.publish(SessionEvent.Created, {
        sessionID: sub,
        slug: "sub",
        version: "1",
        projectID: Project.ID.global,
        parentID: f2,
        location: { directory: AbsolutePath.make("/project") },
        subpath: RelativePath.make(""),
      })
      // Legacy row with null cache_root_id still walks back to the root.
      yield* db
        .update(SessionTable)
        .set({ cache_root_id: null })
        .where(eq(SessionTable.id, f1))
        .run()
        .pipe(Effect.orDie)
      yield* bus.publish(SessionEvent.Forked, {
        sessionID: legacy,
        parentID: f1,
        boundary: { type: "through", messageID: f1Msg!.id },
      })
      // Deleting the intermediate fork keeps f2 pinned to the original root via persisted cache_root_id.
      yield* bus.publish(SessionEvent.Deleted, { sessionID: f1 })
      for (const id of [f2, sub, legacy]) {
        const info = yield* store.get(id)
        expect(yield* SessionAffinity.resolve(db, info!)).toBe(sessionID)
      }
    }),
  )

  it.effect("indexes a forked multi-part assistant message once instead of once per text part", () =>
    Effect.gen(function* () {
      const db = yield* seedSession()
      const bus = yield* Bus.Service
      const messageID = SessionMessage.ID.make("msg_fts_fork")
      const childID = Session.ID.make("ses_fts_fork")
      yield* db
        .insert(SessionMessageTable)
        .values({ ...assistantRow(messageID, 0, { created, completed: created }), time_updated: 42 })
        .run()
        .pipe(Effect.orDie)
      yield* db
        .insert(SessionPartTable)
        .values(
          ["alpha", "beta", "gamma"].map((text, ordinal) => ({
            message_id: messageID,
            session_id: sessionID,
            ordinal,
            type: "text" as const,
            call_id: null,
            time_created: 0,
            time_updated: 0,
            data: { type: "text" as const, text },
          })),
        )
        .run()
        .pipe(Effect.orDie)
      expect((yield* SessionSearchIndex.ensure(db)).status).toBe("ready")
      yield* db.run(sql`CREATE TEMP TABLE fts_writes (session_id TEXT NOT NULL)`).pipe(Effect.orDie)
      yield* db
        .run(
          sql`CREATE TEMP TRIGGER count_fts_writes AFTER INSERT ON main.session_search_document BEGIN INSERT INTO fts_writes VALUES (NEW.session_id); END`,
        )
        .pipe(Effect.orDie)
      yield* bus.publish(SessionEvent.Forked, {
        sessionID: childID,
        parentID: sessionID,
        boundary: { type: "through", messageID },
      })
      const writes = yield* db
        .get<{ count: number }>(sql`SELECT count(*) AS count FROM fts_writes WHERE session_id = ${childID}`)
        .pipe(Effect.orDie)
      const forked = yield* db
        .select()
        .from(SessionMessageTable)
        .where(eq(SessionMessageTable.session_id, childID))
        .get()
        .pipe(Effect.orDie)
      const hits = yield* db
        .all<{
          session_id: string
        }>(sql`SELECT d.session_id FROM session_search JOIN session_search_document d ON d.id = session_search.rowid WHERE session_search MATCH 'gamma' AND d.session_id = ${childID}`)
        .pipe(Effect.orDie)
      // One insert for the forked session title, plus one (not 1 + 3) for the assistant message.
      expect(writes?.count).toBe(2)
      expect(forked?.time_updated).toBe(42)
      expect(hits).toHaveLength(1)
    }),
  )

  it.effect("slices forked tool state at the last settled message, excluding a skipped in-flight row", () =>
    Effect.gen(function* () {
      const db = yield* seedSession()
      const bus = yield* Bus.Service
      const doneID = SessionMessage.ID.make("msg_settled_done")
      const runningID = SessionMessage.ID.make("msg_settled_running")
      const childID = Session.ID.make("ses_settled_fork")
      yield* db
        .insert(SessionMessageTable)
        .values([assistantRow(doneID, 1, { created, completed: created }), assistantRow(runningID, 2, { created })])
        .run()
        .pipe(Effect.orDie)
      yield* db
        .insert(ToolStateTable)
        .values({
          session_id: sessionID,
          model: "provider/model",
          epoch_start: 1,
          baseline: [],
          changes: [
            { after: 1, add: [["a", "ha"]], remove: [] },
            { after: 2, add: [["b", "hb"]], remove: [] },
          ],
        })
        .run()
        .pipe(Effect.orDie)
      yield* bus.publish(SessionEvent.Forked, {
        sessionID: childID,
        parentID: sessionID,
        boundary: { type: "through", messageID: runningID },
      })
      const state = yield* db
        .select()
        .from(ToolStateTable)
        .where(eq(ToolStateTable.session_id, childID))
        .get()
        .pipe(Effect.orDie)
      expect(state?.changes).toEqual([{ after: 1, add: [["a", "ha"]], remove: [] }])
    }),
  )

  it.effect("stores generic attached forks separately from /btw and hides inherited rows by own_start_seq", () =>
    Effect.gen(function* () {
      const db = yield* seedSession()
      const bus = yield* Bus.Service
      const store = yield* SessionStore.Service
      const parentMsg = SessionMessage.ID.make("msg_attached_parent")
      const reviewID = Session.ID.make("ses_attached_review")
      yield* db
        .insert(SessionMessageTable)
        .values(assistantRow(parentMsg, 2, { created, completed: created }))
        .run()
        .pipe(Effect.orDie)
      yield* bus.publish(
        SessionEvent.Forked,
        {
          sessionID: reviewID,
          parentID: sessionID,
          boundary: { type: "through", messageID: parentMsg },
        },
        { metadata: { attachedSource: "review" } },
      )
      expect((yield* store.list({})).map((item) => item.id)).not.toContain(reviewID)
      expect((yield* store.listAttached(sessionID)).map((item) => item.id)).toEqual([reviewID])
      expect((yield* store.listAttached(sessionID, "review")).map((item) => item.id)).toEqual([reviewID])
      expect(yield* store.listSides(sessionID)).toEqual([])
      expect(yield* store.attachedParent(reviewID)).toBe(sessionID)
      expect(yield* store.attachedParent(reviewID, "review")).toBe(sessionID)
      expect(yield* store.sideParent(reviewID)).toBeUndefined()
      // Before any own message arrives, transcript reads stay empty while model context keeps the inherited row.
      expect(yield* store.messages({ sessionID: reviewID, order: "asc" })).toEqual([])
      expect(yield* store.messages({ sessionID: reviewID, order: "asc", includeInherited: true })).toHaveLength(1)
      expect(yield* store.context(reviewID)).toHaveLength(1)
      yield* bus.publish(SessionEvent.Synthetic, { sessionID: reviewID, text: "review note" })
      expect(yield* store.messages({ sessionID: reviewID, order: "asc" })).toMatchObject([
        { type: "synthetic", text: "review note" },
      ])
    }),
  )

  it.effect("keeps session_part rows when an older build left inline content on the same message", () =>
    Effect.gen(function* () {
      const db = yield* seedSession()
      const bus = yield* Bus.Service
      const messageID = SessionMessage.ID.make("msg_downgraded")
      const row = assistantRow(messageID, 0)
      yield* db
        .insert(SessionMessageTable)
        .values({
          ...row,
          data: { ...row.data, content: [{ type: "text", text: "after downgrade" }] },
        })
        .run()
        .pipe(Effect.orDie)
      yield* db
        .insert(SessionPartTable)
        .values(
          ["first", "second"].map((text, ordinal) => ({
            message_id: messageID,
            session_id: sessionID,
            ordinal,
            type: "text" as const,
            call_id: null,
            time_created: 0,
            time_updated: 0,
            data: { type: "text" as const, text },
          })),
        )
        .run()
        .pipe(Effect.orDie)

      yield* bus.publish(SessionEvent.Text.Started, { sessionID, assistantMessageID: messageID, ordinal: 3 })

      const parts = yield* db
        .select({ ordinal: SessionPartTable.ordinal, data: SessionPartTable.data })
        .from(SessionPartTable)
        .where(eq(SessionPartTable.message_id, messageID))
        .orderBy(asc(SessionPartTable.ordinal))
        .all()
        .pipe(Effect.orDie)
      expect(parts.map((part) => [part.ordinal, part.data.type === "text" ? part.data.text : undefined])).toEqual([
        [0, "first"],
        [1, "second"],
        [2, "after downgrade"],
        [3, ""],
      ])
    }),
  )

  it.effect("stores a fork's copies of inline parent media as blobs and leaves the parent's rows inline", () =>
    Effect.gen(function* () {
      const db = yield* seedSession()
      const bus = yield* Bus.Service
      const store = yield* SessionStore.Service
      const childID = Session.ID.make("ses_media_inline_fork")
      const boundary = yield* seedInlineMedia(db)
      const parentRows = yield* messageRows(db, sessionID)
      const parentParts = yield* db.select().from(SessionPartTable).all().pipe(Effect.orDie)
      const parentMessages = yield* store.messages({ sessionID, order: "asc" })

      yield* bus.publish(SessionEvent.Forked, {
        sessionID: childID,
        parentID: sessionID,
        boundary: { type: "through", messageID: boundary },
      })

      const hash = BlobStore.Bytes.of(png).hash
      const uri = SessionStored.ref(hash)
      const childRows = yield* messageRows(db, childID)
      const childFull = yield* SessionHistory.withParts(db, childRows)
      expect(childFull.map((row) => row.data)).toMatchObject([
        { files: [{ uri, mime: "image/png", name: "shot.png" }] },
        { content: [{ type: "tool", state: { content: [{ type: "file", uri, mime: "image/png" }] } }] },
      ])
      expect(JSON.stringify(childFull)).not.toContain(png.toString("base64"))
      expect(yield* messageRows(db, sessionID)).toEqual(parentRows)
      expect(
        yield* db
          .select()
          .from(SessionPartTable)
          .where(eq(SessionPartTable.session_id, sessionID))
          .all()
          .pipe(Effect.orDie),
      ).toEqual(parentParts)
      expect(yield* db.select({ hash: BlobV2Table.hash }).from(BlobV2Table).all().pipe(Effect.orDie)).toEqual([
        { hash },
      ])
      expect((yield* refRows).map((ref) => ({ session: ref.session, message: ref.message, hash: ref.hash }))).toEqual(
        childRows.map((row) => ({ session: childID, message: row.id, hash })),
      )

      // The child owns its blob, so it reads the same with the parent gone.
      yield* bus.publish(SessionEvent.Deleted, { sessionID })
      expect(yield* messageRows(db, sessionID)).toEqual([])
      expect(withoutIDs(yield* store.messages({ sessionID: childID, order: "asc" }))).toEqual(
        withoutIDs(parentMessages),
      )
    }).pipe(Effect.provideService(SessionBlob.ForkMedia, true)),
  )

  it.effect("copies inline parent media inline into a fork unless the parent's location stores media as blobs", () =>
    Effect.gen(function* () {
      const db = yield* seedSession()
      const bus = yield* Bus.Service
      const store = yield* SessionStore.Service
      const childID = Session.ID.make("ses_media_inline_fork_off")
      const boundary = yield* seedInlineMedia(db)
      const parentRows = yield* messageRows(db, sessionID)

      yield* bus.publish(SessionEvent.Forked, {
        sessionID: childID,
        parentID: sessionID,
        boundary: { type: "through", messageID: boundary },
      })

      const childRows = yield* messageRows(db, childID)
      expect((yield* SessionHistory.withParts(db, childRows)).map((row) => row.data)).toEqual(
        (yield* SessionHistory.withParts(db, parentRows)).map((row) => row.data),
      )
      expect(yield* db.select().from(BlobV2Table).all().pipe(Effect.orDie)).toEqual([])
      expect(yield* db.select().from(BlobRefTable).all().pipe(Effect.orDie)).toEqual([])
      expect(withoutIDs(yield* store.messages({ sessionID: childID, order: "asc" }))).toEqual(
        withoutIDs(yield* store.messages({ sessionID, order: "asc" })),
      )
      // The caller's own config doesn't decide: Session.fork sets ForkMedia from the parent's location.
    }).pipe(Effect.provide(mediaBlob)),
  )

  it.effect("reads a split message an older build added inline content to as its parts then that content", () =>
    Effect.gen(function* () {
      const db = yield* seedSession()
      const bus = yield* Bus.Service
      const store = yield* SessionStore.Service
      const messageID = SessionMessage.ID.make("msg_hybrid_read")
      yield* db
        .insert(SessionMessageTable)
        .values(
          hybridRow(messageID, [
            { type: "text", text: "inline after" },
            {
              type: "tool",
              id: "call_inline",
              name: "read",
              executed: true,
              state: { status: "running", input: { path: "a.ts" }, metadata: {} },
              time: { created: 1, ran: 1 },
            },
          ]),
        )
        .run()
        .pipe(Effect.orDie)
      yield* db
        .insert(SessionPartTable)
        .values(textPart(messageID, 0, "split first"))
        .run()
        .pipe(Effect.orDie)

      const content = [
        { type: "text", text: "split first" },
        { type: "text", text: "inline after" },
        { type: "tool", id: "call_inline", state: { status: "running" } },
      ]
      expect((yield* store.message(messageID))?.message).toMatchObject({ content })
      // The runner settles stale tool calls from context, so an inline one on a split message must show up there.
      expect(yield* store.context(sessionID)).toMatchObject([{ id: messageID, content }])

      yield* bus.publish(SessionEvent.Tool.Failed, {
        sessionID,
        assistantMessageID: messageID,
        id: "call_inline",
        error: { type: "aborted", message: "Tool execution interrupted: read" },
        executed: true,
      })
      expect((yield* store.message(messageID))?.message).toMatchObject({
        content: [content[0], content[1], { type: "tool", id: "call_inline", state: { status: "error" } }],
      })
      expect((yield* messageRows(db, sessionID))[0]?.data).toMatchObject({ content: [] })
    }),
  )

  it.effect("forks a split message an older build added inline media to", () =>
    Effect.gen(function* () {
      const db = yield* seedSession()
      const bus = yield* Bus.Service
      const store = yield* SessionStore.Service
      const messageID = SessionMessage.ID.make("msg_hybrid_fork")
      const childID = Session.ID.make("ses_hybrid_fork")
      yield* db
        .insert(SessionMessageTable)
        .values(hybridRow(messageID, [inlineShot], { created, completed: created }))
        .run()
        .pipe(Effect.orDie)
      yield* db
        .insert(SessionPartTable)
        .values(textPart(messageID, 0, "split first"))
        .run()
        .pipe(Effect.orDie)
      const parent = yield* store.messages({ sessionID, order: "asc" })
      expect(parent).toMatchObject([
        {
          content: [
            { type: "text", text: "split first" },
            { type: "tool", id: "call_inline_shot" },
          ],
        },
      ])

      yield* bus.publish(SessionEvent.Forked, {
        sessionID: childID,
        parentID: sessionID,
        boundary: { type: "through", messageID },
      })

      const childRows = yield* messageRows(db, childID)
      expect(JSON.stringify(yield* SessionHistory.withParts(db, childRows))).not.toContain(png.toString("base64"))
      expect((yield* refRows).map((ref) => ({ session: ref.session, message: ref.message, hash: ref.hash }))).toEqual([
        { session: childID, message: childRows[0]!.id, hash: BlobStore.Bytes.of(png).hash },
      ])
      yield* bus.publish(SessionEvent.Deleted, { sessionID })
      expect(withoutIDs(yield* store.messages({ sessionID: childID, order: "asc" }))).toEqual(withoutIDs(parent))
    }).pipe(Effect.provideService(SessionBlob.ForkMedia, true)),
  )

  it.effect("deletes a reverted message's session_part rows and the blobs only they referenced", () =>
    Effect.gen(function* () {
      const db = yield* seedSession()
      const bus = yield* Bus.Service
      const assistantMessageID = SessionMessage.ID.make("msg_media_tool_reverted")
      yield* bus.publish(SessionEvent.Step.Started, { sessionID, assistantMessageID, agent: build, model, started: 1 })
      yield* bus.publish(SessionEvent.Tool.Input.Started, { sessionID, assistantMessageID, id: "shot", name: "shot" })
      yield* bus.publish(SessionEvent.Tool.Called, {
        sessionID,
        assistantMessageID,
        id: "shot",
        input: {},
        executed: true,
      })
      yield* bus.publish(SessionEvent.Tool.Success, {
        sessionID,
        assistantMessageID,
        id: "shot",
        content: [{ type: "file", uri: `data:image/png;base64,${png.toString("base64")}`, mime: "image/png" }],
        executed: true,
      })
      expect(yield* db.select().from(SessionPartTable).all().pipe(Effect.orDie)).toHaveLength(1)
      expect(yield* db.select().from(BlobV2Table).all().pipe(Effect.orDie)).toHaveLength(1)

      yield* bus.publish(SessionEvent.RevertEvent.Committed, { sessionID, to: assistantMessageID })
      expect(yield* db.select().from(SessionPartTable).all().pipe(Effect.orDie)).toEqual([])
      expect(yield* db.select().from(BlobRefTable).all().pipe(Effect.orDie)).toEqual([])
      expect(yield* db.select().from(BlobV2Table).all().pipe(Effect.orDie)).toEqual([])
    }).pipe(Effect.provide(mediaBlobPartRows)),
  )

  it.effect("moves a legacy inline media message's rewritten content to session_part with its media as a blob", () =>
    Effect.gen(function* () {
      const db = yield* seedSession()
      const bus = yield* Bus.Service
      const store = yield* SessionStore.Service
      const messageID = SessionMessage.ID.make("msg_legacy_media_rewritten")
      const hash = BlobStore.Bytes.of(png).hash
      yield* db
        .insert(SessionMessageTable)
        .values(hybridRow(messageID, [inlineShot], { created, completed: created }))
        .run()
        .pipe(Effect.orDie)

      yield* bus.publish(SessionEvent.MessageContentUpdated, {
        sessionID,
        messageID,
        content: [{ type: "text", text: "rewritten" }, inlineShot],
      })

      expect((yield* messageRows(db, sessionID))[0]?.data).toMatchObject({ content: [] })
      expect(
        yield* db
          .select({ data: SessionPartTable.data })
          .from(SessionPartTable)
          .orderBy(asc(SessionPartTable.ordinal))
          .all()
          .pipe(Effect.orDie),
      ).toMatchObject([
        { data: { type: "text", text: "rewritten" } },
        { data: { type: "tool", state: { content: [{ type: "file", uri: SessionStored.ref(hash) }] } } },
      ])
      expect(yield* db.select({ hash: BlobV2Table.hash }).from(BlobV2Table).all().pipe(Effect.orDie)).toEqual([
        { hash },
      ])
      expect((yield* refRows).map((ref) => ({ message: ref.message, hash: ref.hash }))).toEqual([
        { message: messageID, hash },
      ])
      expect((yield* store.message(messageID))?.message).toMatchObject({
        content: [
          { type: "text", text: "rewritten" },
          {
            type: "tool",
            id: "call_inline_shot",
            state: { content: [{ type: "file", uri: inlineShot.state.content[0].uri }] },
          },
        ],
      })
    }).pipe(Effect.provide(mediaBlobPartRows)),
  )

  durableIt.effect("forks and reads a long session in statements under 100 bound parameters", () =>
    Effect.gen(function* () {
      const db = yield* seedSession()
      const bus = yield* Bus.Service
      const store = yield* SessionStore.Service
      const childID = Session.ID.make("ses_long_fork")
      const ids = Array.from({ length: 120 }, (_, seq) =>
        SessionMessage.ID.make(`msg_long_${String(seq).padStart(3, "0")}`),
      )
      yield* Effect.forEach(
        ids,
        (id, seq) =>
          db
            .insert(SessionMessageTable)
            .values(assistantRow(id, seq, { created, completed: created }))
            .run()
            .pipe(Effect.orDie),
        { discard: true },
      )
      const texts = Array.from({ length: 30 }, (_, ordinal) => `part ${ordinal}`)
      yield* Effect.forEach(
        texts,
        (text, ordinal) =>
          db
            .insert(SessionPartTable)
            .values(textPart(ids[0]!, ordinal, text))
            .run()
            .pipe(Effect.orDie),
        { discard: true },
      )
      const parent = yield* store.messages({ sessionID, order: "asc" })
      expect(parent).toHaveLength(ids.length)
      expect(parent[0]).toMatchObject({ content: texts.map((text) => ({ type: "text", text })) })

      yield* bus.publish(SessionEvent.Forked, {
        sessionID: childID,
        parentID: sessionID,
        boundary: { type: "through", messageID: ids.at(-1)! },
      })
      expect(withoutIDs(yield* store.messages({ sessionID: childID, order: "asc" }))).toEqual(withoutIDs(parent))
      yield* bus.publish(SessionEvent.Deleted, { sessionID })
      expect(
        yield* db
          .select()
          .from(SessionPartTable)
          .where(eq(SessionPartTable.session_id, sessionID))
          .all()
          .pipe(Effect.orDie),
      ).toEqual([])
      expect(withoutIDs(yield* store.messages({ sessionID: childID, order: "asc" }))).toEqual(withoutIDs(parent))
    }).pipe(Effect.provideService(SessionBlob.ForkMedia, true)),
  )

  it.effect(
    "hydrates parts when envelope content is omitted or non-array, and fails to decode non-array content without parts",
    () =>
      Effect.gen(function* () {
        const db = yield* seedSession()
        const store = yield* SessionStore.Service
        const omittedID = SessionMessage.ID.make("msg_parts_omitted_content")
        const nullID = SessionMessage.ID.make("msg_parts_null_content")
        const corruptID = SessionMessage.ID.make("msg_no_parts_null_content")
        yield* db
          .insert(SessionMessageTable)
          .values([
            assistantRow(omittedID, 0, { created, completed: created }),
            assistantRow(nullID, 1, { created, completed: created }),
            assistantRow(corruptID, 2, { created, completed: created }),
          ])
          .run()
          .pipe(Effect.orDie)
        yield* db
          .insert(SessionPartTable)
          .values([textPart(omittedID, 0, "from part"), textPart(nullID, 0, "from part")])
          .run()
          .pipe(Effect.orDie)

        yield* db.run(sql`update session_message set data = json_remove(data, '$.content') where id = ${omittedID}`)
        expect((yield* store.message(omittedID))?.message).toMatchObject({
          content: [{ type: "text", text: "from part" }],
        })

        // With part rows, a non-array `content` counts as no inline parts.
        yield* db.run(
          sql`update session_message set data = json_set(data, '$.content', json('null')) where id in (${nullID}, ${corruptID})`,
        )
        expect((yield* store.message(nullID))?.message).toMatchObject({
          agent: build,
          content: [{ type: "text", text: "from part" }],
        })

        // Without part rows there is nothing to read instead, so the row fails to decode.
        expect(yield* store.messages({ sessionID }).pipe(Effect.flip)).toMatchObject({
          _tag: "Session.MessageDecodeError",
          sessionID,
          messageID: corruptID,
        })
      }),
  )

  it.effect("writes each assistant part as a session_part row when experimental.part_rows is unset", () =>
    Effect.gen(function* () {
      const db = yield* seedSession()
      const store = yield* SessionStore.Service
      yield* projectTwoSteps(sessionID, () => undefined)

      const parts = yield* db
        .select({ message: SessionPartTable.message_id, ordinal: SessionPartTable.ordinal })
        .from(SessionPartTable)
        .where(eq(SessionPartTable.session_id, sessionID))
        .orderBy(asc(SessionPartTable.message_id), asc(SessionPartTable.ordinal))
        .all()
        .pipe(Effect.orDie)
      expect(
        Object.values(Object.groupBy(parts, (part) => part.message)).map((rows) => rows?.map((row) => row.ordinal)),
      ).toEqual([[0, 1, 2], [0]])
      for (const row of yield* messageRows(db, sessionID))
        if (row.type === "assistant") expect(row.data).toMatchObject({ content: [] })
      const messages = yield* store.messages({ sessionID, order: "asc" })
      expect(messages.flatMap((message) => (message.type === "assistant" ? [message.content.length] : []))).toEqual([
        3, 1,
      ])
    }),
  )

  it.effect("writes whole messages inline with experimental.part_rows set to false", () =>
    Effect.gen(function* () {
      const db = yield* seedSession()
      const store = yield* SessionStore.Service
      yield* projectTwoSteps(sessionID, () => false)

      expect(yield* db.select().from(SessionPartTable).all().pipe(Effect.orDie)).toEqual([])
      const messages = yield* store.messages({ sessionID, order: "asc" })
      const assistants = messages.filter((message) => message.type === "assistant")
      expect(assistants.map((message) => message.content.length)).toEqual([3, 1])
      // Each row holds the whole encoded message, as before part rows existed.
      const rows = yield* messageRows(db, sessionID)
      for (const message of assistants) {
        const { id: _, type: __, ...data } = encodeMessage(message)
        expect(rows.find((row) => row.id === message.id)?.data).toEqual(data)
      }
    }),
  )

  it.effect("reads the same reply when experimental.part_rows is switched on, off and on again mid-session", () =>
    Effect.gen(function* () {
      const db = yield* seedSession()
      const store = yield* SessionStore.Service
      const off = Session.ID.make("ses_part_rows_off")
      const on = Session.ID.make("ses_part_rows_on")
      yield* db
        .insert(SessionTable)
        .values(
          [off, on].map((id) => ({
            id,
            project_id: Project.ID.global,
            slug: id,
            directory: "/project",
            title: "test",
            version: "test",
          })),
        )
        .run()
        .pipe(Effect.orDie)

      yield* projectTwoSteps(off, () => false)
      yield* projectTwoSteps(on, () => true)
      // On for the first step's start, off for its tool call, on for its end; then off for the second step's text start.
      yield* projectTwoSteps(sessionID, (index) => ![4, 5, 6, 7, 10].includes(index))

      const read = (session: Session.ID) =>
        store.messages({ sessionID: session, order: "asc" }).pipe(Effect.map(withoutIDs))
      const mixed = yield* read(sessionID)
      expect(mixed).toEqual(yield* read(off))
      expect(mixed).toEqual(yield* read(on))
      expect(mixed.flatMap((message) => (message.type === "assistant" ? [message.content.length] : []))).toEqual([3, 1])

      const parts = yield* db
        .select({ message: SessionPartTable.message_id, ordinal: SessionPartTable.ordinal })
        .from(SessionPartTable)
        .where(eq(SessionPartTable.session_id, sessionID))
        .orderBy(asc(SessionPartTable.message_id), asc(SessionPartTable.ordinal))
        .all()
        .pipe(Effect.orDie)
      expect(
        Object.values(Object.groupBy(parts, (part) => part.message)).map((rows) => rows?.map((row) => row.ordinal)),
      ).toEqual([[0, 1, 2], [0]])
      for (const row of yield* messageRows(db, sessionID))
        if (row.type === "assistant") expect(row.data).toMatchObject({ content: [] })
    }),
  )

  it.effect("returns Effect.void from SessionMessageUpdater.update on non-message durable events", () =>
    Effect.gen(function* () {
      yield* seedSession()
      const bus = yield* Bus.Service
      const event = yield* bus.publish(SessionEvent.Created, {
        sessionID: Session.ID.make("ses_updater_noop"),
        projectID: Project.ID.global,
        location: { directory: AbsolutePath.make("/project") },
        slug: "updater-noop",
        version: "test",
      })
      const fail = () => Effect.die(new Error("unexpected adapter call"))
      const adapter: SessionMessageUpdater.Adapter = {
        getAgent: fail,
        getModel: fail,
        getLocation: fail,
        getCurrentAssistant: fail,
        getLatestAssistant: fail,
        getAssistant: fail,
        getShell: fail,
        getCompaction: fail,
        updateAssistant: fail,
        appendAssistantPart: fail,
        updateAssistantPart: fail,
        replaceAssistantParts: fail,
        updateShell: fail,
        updateCompaction: fail,
        appendMessage: fail,
      }
      expect(yield* SessionMessageUpdater.update(adapter, event)).toBeUndefined()
    }),
  )
})

/**
 * Two assistant steps, the first with reasoning, text and a tool call. Event `index` is projected with
 * `experimental.part_rows` set to `partRowsAt(index)`, or with no config at all when it returns undefined.
 */
const projectTwoSteps = Effect.fnUntraced(function* (
  session: Session.ID,
  partRowsAt: (index: number) => boolean | undefined,
) {
  const bus = yield* Bus.Service
  const first = SessionMessage.ID.make(`msg_${session}_first`)
  const second = SessionMessage.ID.make(`msg_${session}_second`)
  const usage = { cost: Money.USD.make(0), tokens: { input: 1, output: 1, reasoning: 0, cache: { read: 0, write: 0 } } }
  const events: ReadonlyArray<Effect.Effect<unknown>> = [
    bus.publish(SessionEvent.Step.Started, {
      sessionID: session,
      assistantMessageID: first,
      agent: build,
      model,
      started: 1,
    }),
    bus.publish(SessionEvent.Reasoning.Started, { sessionID: session, assistantMessageID: first, ordinal: 0 }),
    bus.publish(SessionEvent.Reasoning.Ended, {
      sessionID: session,
      assistantMessageID: first,
      ordinal: 0,
      text: "plan",
    }),
    bus.publish(SessionEvent.Text.Started, { sessionID: session, assistantMessageID: first, ordinal: 1 }),
    bus.publish(SessionEvent.Text.Ended, {
      sessionID: session,
      assistantMessageID: first,
      ordinal: 1,
      text: "reading",
    }),
    bus.publish(SessionEvent.Tool.Input.Started, {
      sessionID: session,
      assistantMessageID: first,
      id: "call",
      name: "read",
    }),
    bus.publish(SessionEvent.Tool.Called, {
      sessionID: session,
      assistantMessageID: first,
      id: "call",
      input: { file: "a.ts" },
      executed: true,
    }),
    bus.publish(SessionEvent.Tool.Success, {
      sessionID: session,
      assistantMessageID: first,
      id: "call",
      content: [{ type: "text", text: "a contents" }],
      executed: true,
    }),
    bus.publish(SessionEvent.Step.Ended, {
      sessionID: session,
      assistantMessageID: first,
      finish: "tool-calls",
      ...usage,
    }),
    bus.publish(SessionEvent.Step.Started, {
      sessionID: session,
      assistantMessageID: second,
      agent: build,
      model,
      started: 2,
    }),
    bus.publish(SessionEvent.Text.Started, { sessionID: session, assistantMessageID: second, ordinal: 0 }),
    bus.publish(SessionEvent.Text.Ended, { sessionID: session, assistantMessageID: second, ordinal: 0, text: "done" }),
    bus.publish(SessionEvent.Step.Ended, { sessionID: session, assistantMessageID: second, finish: "stop", ...usage }),
  ]
  for (const [index, event] of events.entries()) {
    const enabled = partRowsAt(index)
    yield* enabled === undefined ? event : event.pipe(Effect.provide(enabled ? partRows : partRowsOff))
  }
})

const inlineShot = {
  type: "tool",
  id: "call_inline_shot",
  name: "screenshot",
  executed: true,
  state: {
    status: "completed",
    input: {},
    content: [{ type: "file", uri: `data:image/png;base64,${png.toString("base64")}`, mime: "image/png" }],
  },
  time: { created: 2, ran: 2, completed: 2 },
} as const

/** An assistant row with inline content, the shape an older build writes even when session_part rows exist. */
const hybridRow = (
  messageID: SessionMessage.ID,
  content: ReadonlyArray<typeof SessionMessage.AssistantContent.Encoded>,
  time?: { created: DateTime.Utc; completed?: DateTime.Utc },
) => {
  const row = assistantRow(messageID, 0, time)
  return { ...row, data: { ...row.data, content } }
}

const textPart = (messageID: SessionMessage.ID, ordinal: number, text: string) => ({
  message_id: messageID,
  session_id: sessionID,
  ordinal,
  type: "text" as const,
  call_id: null,
  time_created: 0,
  time_updated: 0,
  data: { type: "text" as const, text },
})

const messageRows = (db: Database.Interface["db"], session: Session.ID) =>
  db
    .select()
    .from(SessionMessageTable)
    .where(eq(SessionMessageTable.session_id, session))
    .orderBy(asc(SessionMessageTable.seq))
    .all()
    .pipe(Effect.orDie)

const withoutIDs = (messages: ReadonlyArray<SessionMessage.Info>) => messages.map(({ id: _, ...message }) => message)

/** A parent written before media blobs: an inline user file, and a tool screenshot in a session_part row. */
const seedInlineMedia = Effect.fnUntraced(function* (db: Database.Interface["db"]) {
  const userID = SessionMessage.ID.make("msg_inline_user")
  const assistantID = SessionMessage.ID.make("msg_inline_assistant")
  yield* db
    .insert(SessionMessageTable)
    .values([
      {
        id: userID,
        session_id: sessionID,
        type: "user",
        seq: 1,
        time_created: 1,
        data: { text: "look", files: [attachment("shot.png")], time: { created: 1 } },
      },
      assistantRow(assistantID, 2, { created, completed: created }),
    ])
    .run()
    .pipe(Effect.orDie)
  yield* db
    .insert(SessionPartTable)
    .values({
      message_id: assistantID,
      session_id: sessionID,
      ordinal: 0,
      type: "tool",
      call_id: "call_shot",
      time_created: 2,
      time_updated: 2,
      data: {
        type: "tool",
        id: "call_shot",
        name: "screenshot",
        executed: true,
        state: {
          status: "completed",
          input: {},
          content: [{ type: "file", uri: `data:image/png;base64,${png.toString("base64")}`, mime: "image/png" }],
        },
        time: { created: 2, ran: 2, completed: 2 },
      },
    })
    .run()
    .pipe(Effect.orDie)
  return assistantID
})
