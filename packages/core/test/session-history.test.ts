import { describe, expect } from "bun:test"
import { createHash } from "node:crypto"
import { and, eq } from "drizzle-orm"
import { Effect } from "effect"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { ProjectTable } from "@opencode/core/project/sql"
import { SessionHistory } from "@opencode/core/session/history"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionSchema } from "@opencode/core/session/schema"
import { BlobRefTable, BlobTable, SessionMessageTable, SessionPartTable, SessionTable } from "@opencode/core/session/sql"
import { SessionStored } from "@opencode/core/session/stored"
import { Agent } from "@opencode/schema/agent"
import { Model } from "@opencode/schema/model"
import { Project } from "@opencode/schema/project"
import { Provider } from "@opencode/schema/provider"
import { AbsolutePath } from "@opencode/schema/schema"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { testEffect } from "./lib/effect"

const it = testEffect(AppNodeBuilder.build(LayerNode.group([Database.node])))

const TIMESTAMP = 1_760_000_000_000
const AGENT = Agent.ID.make("build")
const MODEL = { providerID: Provider.ID.make("anthropic"), id: Model.ID.make("claude-sonnet-4-5") }

const seedSession = (id: string) =>
  Effect.gen(function* () {
    const database = yield* Database.Service
    const directory = AbsolutePath.make("/project")
    yield* database.db
      .insert(ProjectTable)
      .values({ id: Project.ID.global, worktree: directory, sandboxes: [], time_created: TIMESTAMP, time_updated: TIMESTAMP })
      .onConflictDoNothing()
      .run()
    const sessionID = SessionSchema.ID.make(id)
    yield* database.db
      .insert(SessionTable)
      .values({
        id: sessionID,
        project_id: Project.ID.global,
        slug: id,
        directory,
        version: "2.0.0",
        time_created: TIMESTAMP,
        time_updated: TIMESTAMP,
      })
      .run()
    return { db: database.db, sessionID }
  })

const makeAssistantData = (completed = TIMESTAMP + 100) => ({
  agent: AGENT,
  model: MODEL,
  content: [],
  finish: "stop" as const,
  cost: 0,
  tokens: { input: 10, output: 10, reasoning: 0, cache: { read: 0, write: 0 } },
  time: { created: TIMESTAMP, completed },
})

const makeBlob = (seed: number, bytes: number) => {
  const data = Buffer.alloc(bytes, seed)
  const hash = createHash("sha256").update(data).digest("hex")
  return { data, hash, base64: data.toString("base64") }
}

describe("SessionHistory cache hardening", () => {
  it.effect("detects same-millisecond equal-length message updates without latching stale cache", () =>
    Effect.gen(function* () {
      const { db, sessionID } = yield* seedSession("ses_hist_msg_update")
      const msg1 = SessionMessage.ID.make("msg_000000000001")
      const msg2 = SessionMessage.ID.make("msg_000000000002")

      yield* db
        .insert(SessionMessageTable)
        .values([
          {
            id: msg1,
            session_id: sessionID,
            type: "user",
            seq: 1,
            time_created: TIMESTAMP,
            time_updated: TIMESTAMP,
            data: { text: "hello world", time: { created: TIMESTAMP } },
          },
          {
            id: msg2,
            session_id: sessionID,
            type: "user",
            seq: 2,
            time_created: TIMESTAMP,
            time_updated: TIMESTAMP,
            data: { text: "unchanged!!", time: { created: TIMESTAMP } },
          },
        ])
        .run()

      const first = yield* SessionHistory.load(db, sessionID, "local")
      expect(first[0]?.type === "user" ? first[0].text : undefined).toBe("hello world")

      // Equal length, identical time_updated.
      yield* db
        .update(SessionMessageTable)
        .set({ time_updated: TIMESTAMP, data: { text: "jello world", time: { created: TIMESTAMP } } })
        .where(eq(SessionMessageTable.id, msg1))
        .run()

      const second = yield* SessionHistory.load(db, sessionID, "local")
      expect(second[0]?.type === "user" ? second[0].text : undefined).toBe("jello world")
      expect(second[0]).not.toBe(first[0])
      expect(second[1]).toBe(first[1])

      // Tier 1 hit on subsequent read must reflect the updated value, not the old one.
      const third = yield* SessionHistory.load(db, sessionID, "local")
      expect(third[0]?.type === "user" ? third[0].text : undefined).toBe("jello world")
      expect(third[0]).toBe(second[0])
    }),
  )

  it.effect("detects same-millisecond equal-length session_part updates and ordinal reorderings", () =>
    Effect.gen(function* () {
      const { db, sessionID } = yield* seedSession("ses_hist_part_update")
      const msgID = SessionMessage.ID.make("msg_000000000010")

      yield* db
        .insert(SessionMessageTable)
        .values({
          id: msgID,
          session_id: sessionID,
          type: "assistant",
          seq: 1,
          time_created: TIMESTAMP,
          time_updated: TIMESTAMP,
          data: makeAssistantData(),
        })
        .run()

      yield* db
        .insert(SessionPartTable)
        .values([
          {
            message_id: msgID,
            session_id: sessionID,
            ordinal: 0,
            type: "text",
            time_created: TIMESTAMP,
            time_updated: TIMESTAMP,
            data: { type: "text", text: "alpha" },
          },
          {
            message_id: msgID,
            session_id: sessionID,
            ordinal: 1,
            type: "text",
            time_created: TIMESTAMP,
            time_updated: TIMESTAMP,
            data: { type: "text", text: "bravo" },
          },
        ])
        .run()

      const texts = (messages: ReadonlyArray<SessionMessage.Info>) => {
        const msg = messages[0]
        if (!msg || msg.type !== "assistant") return []
        return msg.content.flatMap((part) => (part.type === "text" ? [part.text] : []))
      }

      expect(texts(yield* SessionHistory.load(db, sessionID, "local"))).toEqual(["alpha", "bravo"])

      // Same-ms, equal-length part edit.
      yield* db
        .update(SessionPartTable)
        .set({ time_updated: TIMESTAMP, data: { type: "text", text: "omega" } })
        .where(and(eq(SessionPartTable.message_id, msgID), eq(SessionPartTable.ordinal, 0)))
        .run()

      expect(texts(yield* SessionHistory.load(db, sessionID, "local"))).toEqual(["omega", "bravo"])
      expect(texts(yield* SessionHistory.load(db, sessionID, "local"))).toEqual(["omega", "bravo"])

      // Reorder parts while preserving ordinals set {0, 1}, timestamps, and payload lengths.
      yield* db
        .update(SessionPartTable)
        .set({ ordinal: 99 })
        .where(and(eq(SessionPartTable.message_id, msgID), eq(SessionPartTable.ordinal, 0)))
        .run()
      yield* db
        .update(SessionPartTable)
        .set({ ordinal: 0 })
        .where(and(eq(SessionPartTable.message_id, msgID), eq(SessionPartTable.ordinal, 1)))
        .run()
      yield* db
        .update(SessionPartTable)
        .set({ ordinal: 1 })
        .where(and(eq(SessionPartTable.message_id, msgID), eq(SessionPartTable.ordinal, 99)))
        .run()

      expect(texts(yield* SessionHistory.load(db, sessionID, "local"))).toEqual(["bravo", "omega"])
      expect(texts(yield* SessionHistory.load(db, sessionID, "local"))).toEqual(["bravo", "omega"])
    }),
  )

  it.effect("invalidates compaction recentKeep text on equal-length edits and keepID deletion", () =>
    Effect.gen(function* () {
      const { db, sessionID } = yield* seedSession("ses_hist_recent_keep")
      const keptID = SessionMessage.ID.make("msg_000000000020")
      const compactID = SessionMessage.ID.make("msg_000000000021")

      yield* db
        .insert(SessionMessageTable)
        .values([
          {
            id: keptID,
            session_id: sessionID,
            type: "user",
            seq: 1,
            time_created: TIMESTAMP,
            time_updated: TIMESTAMP,
            data: { text: "keep-aaa", time: { created: TIMESTAMP } },
          },
          {
            id: compactID,
            session_id: sessionID,
            type: "compaction",
            seq: 2,
            time_created: TIMESTAMP,
            time_updated: TIMESTAMP,
            data: {
              status: "completed",
              reason: "auto",
              summary: "summary",
              model: MODEL,
              metadata: { keepID: keptID, recent: "stored-fallback" },
              time: { created: TIMESTAMP, completed: TIMESTAMP + 50 },
            },
          },
        ])
        .run()

      const recentOf = (messages: ReadonlyArray<SessionMessage.Info>) => {
        const msg = messages[0]
        return msg?.type === "compaction" ? msg.metadata?.recent : undefined
      }

      expect(String(recentOf(yield* SessionHistory.load(db, sessionID, "local")))).toContain("keep-aaa")

      yield* db
        .update(SessionMessageTable)
        .set({ time_updated: TIMESTAMP, data: { text: "keep-bbb", time: { created: TIMESTAMP } } })
        .where(eq(SessionMessageTable.id, keptID))
        .run()

      expect(String(recentOf(yield* SessionHistory.load(db, sessionID, "local")))).toContain("keep-bbb")
      expect(String(recentOf(yield* SessionHistory.load(db, sessionID, "local")))).toContain("keep-bbb")

      // Deleting the referenced keepID message restores the compaction row's original metadata.recent.
      yield* db.delete(SessionMessageTable).where(eq(SessionMessageTable.id, keptID)).run()
      expect(recentOf(yield* SessionHistory.load(db, sessionID, "local"))).toBe("stored-fallback")
    }),
  )

  it.effect("re-hydrates unchanged message rows when referenced blobs are deleted or re-inserted", () =>
    Effect.gen(function* () {
      const { db, sessionID } = yield* seedSession("ses_hist_blob_toggle")
      const blob = makeBlob(7, 256)
      const msgID = SessionMessage.ID.make("msg_000000000030")

      yield* db
        .insert(BlobTable)
        .values({ hash: blob.hash, mime: "image/png", bytes: blob.data.byteLength, data: blob.data, time_created: TIMESTAMP })
        .run()
      yield* db
        .insert(SessionMessageTable)
        .values({
          id: msgID,
          session_id: sessionID,
          type: "user",
          seq: 1,
          time_created: TIMESTAMP,
          time_updated: TIMESTAMP,
          data: {
            text: "with image",
            files: [{ uri: SessionStored.ref(blob.hash), mime: "image/png", source: { type: "inline" }, name: "a.png" }],
            time: { created: TIMESTAMP },
          },
        })
        .run()
      yield* db
        .insert(BlobRefTable)
        .values({ session_id: sessionID, message_id: msgID, hash: blob.hash, seq: 1 })
        .run()

      const loaded1 = yield* SessionHistory.load(db, sessionID, "local")
      expect(loaded1[0]?.type === "user" ? loaded1[0].files?.[0]?.data : undefined).toBe(blob.base64)

      // Delete blob without touching session_message.
      yield* db.delete(BlobTable).where(eq(BlobTable.hash, blob.hash)).run()
      const loaded2 = yield* SessionHistory.load(db, sessionID, "local")
      expect(loaded2[0]?.type === "user" ? loaded2[0].files?.[0]?.mime : undefined).toBe("text/plain")

      // Re-insert blob without touching session_message.
      yield* db
        .insert(BlobTable)
        .values({ hash: blob.hash, mime: "image/png", bytes: blob.data.byteLength, data: blob.data, time_created: TIMESTAMP })
        .run()
      const loaded3 = yield* SessionHistory.load(db, sessionID, "local")
      expect(loaded3[0]?.type === "user" ? loaded3[0].files?.[0]?.data : undefined).toBe(blob.base64)
    }),
  )

  it.effect("accounts for hydrated base64 byte lengths when enforcing MAX_CACHED_BYTES", () =>
    Effect.gen(function* () {
      const { db, sessionID: smallID } = yield* seedSession("ses_hist_small")
      const { sessionID: medium1ID } = yield* seedSession("ses_hist_medium_1")
      const { sessionID: medium2ID } = yield* seedSession("ses_hist_medium_2")
      const { sessionID: hugeUserID } = yield* seedSession("ses_hist_huge_user")
      const { sessionID: hugeToolID } = yield* seedSession("ses_hist_huge_tool")

      // 1 MiB binary -> ~1.33 MiB base64 (~2.67 MiB UTF-16 estimate per hydrated reference).
      const blob = makeBlob(42, 1024 * 1024)
      yield* db
        .insert(BlobTable)
        .values({ hash: blob.hash, mime: "image/png", bytes: blob.data.byteLength, data: blob.data, time_created: TIMESTAMP })
        .run()

      const ref = SessionStored.ref(blob.hash)
      yield* db
        .insert(SessionMessageTable)
        .values({
          id: SessionMessage.ID.make("msg_000000000100"),
          session_id: smallID,
          type: "user",
          seq: 1,
          time_created: TIMESTAMP,
          time_updated: TIMESTAMP,
          data: { text: "tiny", time: { created: TIMESTAMP } },
        })
        .run()

      // Oversized user session: 50 refs to 1 MiB blob (~66.7 MiB ASCII / ~133 MiB UTF-16 > 64 MiB).
      yield* db
        .insert(SessionMessageTable)
        .values({
          id: SessionMessage.ID.make("msg_000000000101"),
          session_id: hugeUserID,
          type: "user",
          seq: 1,
          time_created: TIMESTAMP,
          time_updated: TIMESTAMP,
          data: {
            text: "huge user",
            files: Array.from({ length: 50 }, (_, i) => ({
              uri: ref,
              mime: "image/png",
              source: { type: "inline" as const },
              name: `f-${i}.png`,
            })),
            time: { created: TIMESTAMP },
          },
        })
        .run()

      // Oversized assistant tool session: 50 tool file refs in a split part.
      const hugeToolMsg = SessionMessage.ID.make("msg_000000000102")
      yield* db
        .insert(SessionMessageTable)
        .values({
          id: hugeToolMsg,
          session_id: hugeToolID,
          type: "assistant",
          seq: 1,
          time_created: TIMESTAMP,
          time_updated: TIMESTAMP,
          data: makeAssistantData(),
        })
        .run()
      yield* db
        .insert(SessionPartTable)
        .values({
          message_id: hugeToolMsg,
          session_id: hugeToolID,
          ordinal: 0,
          type: "tool",
          call_id: "call_huge",
          time_created: TIMESTAMP,
          time_updated: TIMESTAMP,
          data: {
            type: "tool",
            id: "call_huge",
            name: "read",
            executed: true,
            state: {
              status: "completed",
              input: {},
              content: [
                { type: "file" as const, uri: ref, mime: "image/png", name: "t-0.png" },
                ...Array.from({ length: 49 }, (_, i) => ({
                  type: "file" as const,
                  uri: ref,
                  mime: "image/png",
                  name: `t-${i + 1}.png`,
                })),
              ],
            },
            time: { created: TIMESTAMP, ran: TIMESTAMP, completed: TIMESTAMP },
          },
        })
        .run()

      // Two medium sessions: 15 refs each (~40 MiB UTF-16 estimate each) fit individually (< 64 MiB) but together (> 64 MiB) evict the first.
      const seedMedium = (sessionID: SessionSchema.ID, msgID: string) =>
        db
          .insert(SessionMessageTable)
          .values({
            id: SessionMessage.ID.make(msgID),
            session_id: sessionID,
            type: "user",
            seq: 1,
            time_created: TIMESTAMP,
            time_updated: TIMESTAMP,
            data: {
              text: "medium",
              files: Array.from({ length: 15 }, (_, i) => ({
                uri: ref,
                mime: "image/png",
                source: { type: "inline" as const },
                name: `m-${i}.png`,
              })),
              time: { created: TIMESTAMP },
            },
          })
          .run()
      yield* seedMedium(medium1ID, "msg_000000000103")
      yield* seedMedium(medium2ID, "msg_000000000104")

      // Small session caches normally (Tier 1 returns identical message object).
      const small1 = yield* SessionHistory.load(db, smallID, "local")
      const small2 = yield* SessionHistory.load(db, smallID, "local")
      expect(small2[0]).toBe(small1[0])

      // Oversized user & tool sessions are NOT retained in HistoryLru despite tiny SQLite JSON payloads.
      const hugeUser1 = yield* SessionHistory.load(db, hugeUserID, "local")
      const hugeUser2 = yield* SessionHistory.load(db, hugeUserID, "local")
      expect(hugeUser2[0]).not.toBe(hugeUser1[0])

      const hugeTool1 = yield* SessionHistory.load(db, hugeToolID, "local")
      const hugeTool2 = yield* SessionHistory.load(db, hugeToolID, "local")
      expect(hugeTool2[0]).not.toBe(hugeTool1[0])

      // Loading two medium sessions caches each on its own, and the second evicts the first.
      const med1a = yield* SessionHistory.load(db, medium1ID, "local")
      const med1b = yield* SessionHistory.load(db, medium1ID, "local")
      expect(med1b[0]).toBe(med1a[0])

      const med2a = yield* SessionHistory.load(db, medium2ID, "local")
      const med2b = yield* SessionHistory.load(db, medium2ID, "local")
      expect(med2b[0]).toBe(med2a[0])

      const med1c = yield* SessionHistory.load(db, medium1ID, "local")
      expect(med1c[0]).not.toBe(med1a[0])
    }),
  )
})