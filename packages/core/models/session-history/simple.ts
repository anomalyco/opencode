import { assert, choice, type Choice } from "@anomaly/tear/mbt"
import { Bus } from "@opencode/core/bus"
import { Database } from "@opencode/core/database/database"
import { EventTable } from "@opencode/core/event/sql"
import { Session } from "@opencode/core/session"
import { SessionInbox } from "@opencode/core/session/inbox"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionInboxTable, SessionMessageTable, SessionPartTable, SessionTable } from "@opencode/core/session/sql"
import { SessionStore } from "@opencode/core/session/store"
import { asc, eq } from "drizzle-orm"
import { Effect } from "effect"
import type { ModelSlice } from "../compose"
import { eventBusSimpleSlice } from "../event-bus/simple"
import { interactionsSimpleSlice } from "../interactions/simple"
import { locationLifecycleSimpleSlice } from "../location-lifecycle/simple"
import { SH_BASE_SLOTS, shBaseSessionId, type SessionHistoryApp, type ShBaseSlot, type ShDirSlot } from "./app"

export type SessionHistorySimpleAction =
  | { readonly op: "create"; readonly slot: ShBaseSlot; readonly title: string }
  | { readonly op: "update"; readonly slot: ShBaseSlot; readonly title: string }
  | {
      readonly op: "appendUserPrompt"
      readonly slot: ShBaseSlot
      readonly text: string
      readonly promote: boolean
    }
  | { readonly op: "archive"; readonly slot: ShBaseSlot }
  | { readonly op: "unarchive"; readonly slot: ShBaseSlot }
  | { readonly op: "remove"; readonly slot: ShBaseSlot }

interface TrackedSimpleSession {
  readonly id: string
  title: string
  projectId: string
  archived: boolean
  projectedTexts: string[]
  inboxTexts: string[]
  minEventCount: number
}

export interface SessionHistorySimpleState {
  live: Partial<Record<ShBaseSlot, TrackedSimpleSession>>
  removed: Record<string, boolean>
  titleCounter: number
  msgCounter: number
}

export interface SimpleSessionSnap {
  readonly storePresent: boolean
  readonly storeTitle: string | null
  readonly storeDirSlot: ShDirSlot | null
  readonly storeProjectId: string | null
  readonly storeArchived: boolean
  readonly tableRowCount: number
  readonly tableTitle: string | null
  readonly messageTexts: string[]
  readonly messageSeqs: number[]
  readonly partRowCount: number
  readonly inboxCount: number
  readonly eventCount: number
  readonly eventSeqs: number[]
}

export interface SessionHistorySimpleSnap {
  readonly sessions: Record<string, SimpleSessionSnap>
}

type SimpleReply =
  | {
      readonly op: "create"
      readonly slot: ShBaseSlot
      readonly id: string
      readonly title: string | null
      readonly projectId: string
      readonly dirSlot: ShDirSlot | null
      readonly archived: boolean
    }
  | { readonly op: "update"; readonly slot: ShBaseSlot; readonly title: string; readonly ok: boolean }
  | {
      readonly op: "appendUserPrompt"
      readonly slot: ShBaseSlot
      readonly text: string
      readonly promote: boolean
      readonly ok: boolean
    }
  | { readonly op: "archive"; readonly slot: ShBaseSlot; readonly ok: boolean }
  | { readonly op: "unarchive"; readonly slot: ShBaseSlot; readonly ok: boolean }
  | { readonly op: "remove"; readonly slot: ShBaseSlot; readonly ok: boolean }

export const sessionHistorySimpleSlice: ModelSlice<
  SessionHistoryApp,
  SessionHistorySimpleAction,
  SessionHistorySimpleState,
  SessionHistorySimpleSnap,
  "simple"
> = {
  name: "session-history",
  tier: "simple",
  deps: [eventBusSimpleSlice, interactionsSimpleSlice, locationLifecycleSimpleSlice],
  state: () => ({
    live: {},
    removed: {},
    titleCounter: 1,
    msgCounter: 1,
  }),
  choices: ({ state }) => {
    const out: Choice<SessionHistorySimpleAction>[] = []
    for (const slot of SH_BASE_SLOTS) {
      const existing = state.live[slot]
      out.push(choice({ op: "create", slot, title: `SH-${slot}-t${state.titleCounter}` }, existing ? 2 : 4))
      if (!existing) continue
      out.push(choice({ op: "update", slot, title: `SH-${slot}-u${state.titleCounter}` }, 3))
      if (existing.projectedTexts.length + existing.inboxTexts.length < 4) {
        out.push(
          choice(
            {
              op: "appendUserPrompt",
              slot,
              text: `prompt-${slot}-${state.msgCounter}`,
              promote: true,
            },
            3,
          ),
        )
        out.push(
          choice(
            {
              op: "appendUserPrompt",
              slot,
              text: `inbox-${slot}-${state.msgCounter}`,
              promote: false,
            },
            2,
          ),
        )
      }
      if (!existing.archived) {
        out.push(choice({ op: "archive", slot }, 2))
      }
      if (existing.archived) {
        out.push(choice({ op: "unarchive", slot }, 2))
      }
      out.push(choice({ op: "remove", slot }, 2))
    }
    return out
  },
  act: async (app, action): Promise<SimpleReply> => {
    const sessionID = shBaseSessionId(action.slot)

    if (action.op === "create") {
      return app.runSessionHistory(
        Effect.gen(function* () {
          const sessions = yield* Session.Service
          const info = yield* sessions.create({
            id: sessionID,
            location: app.shRef("sh-dir-0"),
            title: action.title,
          })
          return {
            op: "create" as const,
            slot: action.slot,
            id: info.id,
            title: info.title ?? null,
            projectId: info.projectID,
            dirSlot: app.shDirSlotFor(info.location.directory) ?? null,
            archived: info.time.archived !== undefined,
          }
        }),
      )
    }

    if (action.op === "update") {
      return app.runSessionHistory(
        Effect.gen(function* () {
          const sessions = yield* Session.Service
          const res = yield* Effect.result(sessions.rename({ sessionID, title: action.title }))
          return { op: "update" as const, slot: action.slot, title: action.title, ok: res._tag === "Success" }
        }),
      )
    }

    if (action.op === "appendUserPrompt") {
      return app.runSessionHistory(
        Effect.gen(function* () {
          const sessions = yield* Session.Service
          const { db } = yield* Database.Service
          const bus = yield* Bus.Service
          const msgID = SessionMessage.ID.make(`msg_sh_${action.slot}_${action.text.replaceAll("-", "_")}`)
          const res = yield* Effect.result(
            sessions.prompt({
              sessionID,
              id: msgID,
              text: action.text,
              resume: false,
            }),
          )
          if (res._tag !== "Success") {
            return {
              op: "appendUserPrompt" as const,
              slot: action.slot,
              text: action.text,
              promote: action.promote,
              ok: false,
            }
          }
          if (action.promote) {
            yield* SessionInbox.promote(db, bus, sessionID, "steer")
          }
          return {
            op: "appendUserPrompt" as const,
            slot: action.slot,
            text: action.text,
            promote: action.promote,
            ok: true,
          }
        }),
      )
    }

    if (action.op === "archive") {
      return app.runSessionHistory(
        Effect.gen(function* () {
          const sessions = yield* Session.Service
          const res = yield* Effect.result(sessions.archive(sessionID))
          return { op: "archive" as const, slot: action.slot, ok: res._tag === "Success" }
        }),
      )
    }

    if (action.op === "unarchive") {
      return app.runSessionHistory(
        Effect.gen(function* () {
          const sessions = yield* Session.Service
          const res = yield* Effect.result(sessions.unarchive(sessionID))
          return { op: "unarchive" as const, slot: action.slot, ok: res._tag === "Success" }
        }),
      )
    }

    return app.runSessionHistory(
      Effect.gen(function* () {
        const sessions = yield* Session.Service
        const res = yield* Effect.result(sessions.remove(sessionID))
        return { op: "remove" as const, slot: action.slot, ok: res._tag === "Success" }
      }),
    )
  },
  reply: ({ state, reply, emit }) => {
    const r = reply as SimpleReply
    if (r.op === "create") {
      state.titleCounter += 1
      const existing = state.live[r.slot]
      if (existing) {
        assert(
          r.title === existing.title,
          "session-history.create-adopts-without-wiping-title",
          JSON.stringify({ slot: r.slot, expected: existing.title, actual: r.title }),
        )
        assert(
          r.archived === existing.archived,
          "session-history.create-adopts-preserves-archive",
          JSON.stringify({ slot: r.slot, expected: existing.archived, actual: r.archived }),
        )
        emit("adopt", { slot: r.slot })
        return
      }
      delete state.removed[r.id]
      state.live[r.slot] = {
        id: r.id,
        title: r.title ?? "",
        projectId: r.projectId,
        archived: r.archived,
        projectedTexts: [],
        inboxTexts: [],
        minEventCount: 1,
      }
      emit("create", { slot: r.slot })
      return
    }

    if (r.op === "update") {
      state.titleCounter += 1
      assert(r.ok, "session-history.update-succeeds", JSON.stringify({ slot: r.slot, title: r.title }))
      const existing = state.live[r.slot]
      if (existing) existing.title = r.title
      emit("update", { slot: r.slot })
      return
    }

    if (r.op === "appendUserPrompt") {
      state.msgCounter += 1
      assert(r.ok, "session-history.prompt-succeeds", JSON.stringify({ slot: r.slot, text: r.text }))
      const existing = state.live[r.slot]
      if (existing) {
        if (r.promote) {
          for (const queued of existing.inboxTexts) {
            existing.projectedTexts.push(queued)
          }
          existing.inboxTexts = []
          existing.projectedTexts.push(r.text)
        } else {
          existing.inboxTexts.push(r.text)
        }
      }
      emit("prompt", { slot: r.slot, promote: r.promote })
      return
    }

    if (r.op === "archive") {
      assert(r.ok, "session-history.archive-succeeds", JSON.stringify({ slot: r.slot }))
      const existing = state.live[r.slot]
      if (existing) existing.archived = true
      emit("archive", { slot: r.slot })
      return
    }

    if (r.op === "unarchive") {
      assert(r.ok, "session-history.unarchive-succeeds", JSON.stringify({ slot: r.slot }))
      const existing = state.live[r.slot]
      if (existing) existing.archived = false
      emit("unarchive", { slot: r.slot })
      return
    }

    assert(r.ok, "session-history.remove-succeeds", JSON.stringify({ slot: r.slot }))
    const existing = state.live[r.slot]
    if (existing) {
      state.removed[existing.id] = true
      delete state.live[r.slot]
    }
    emit("remove", { slot: r.slot })
  },
  observe: (app) =>
    app.runSessionHistory(
      Effect.gen(function* () {
        const store = yield* SessionStore.Service
        const { db } = yield* Database.Service
        const sessions: Record<string, SimpleSessionSnap> = {}

        for (const slot of SH_BASE_SLOTS) {
          const id = shBaseSessionId(slot)
          const info = yield* store.get(id)
          const tableRows = yield* db
            .select({ id: SessionTable.id, title: SessionTable.title })
            .from(SessionTable)
            .where(eq(SessionTable.id, id))
            .all()
            .pipe(Effect.orDie)
          const msgRows = yield* db
            .select({ seq: SessionMessageTable.seq })
            .from(SessionMessageTable)
            .where(eq(SessionMessageTable.session_id, id))
            .orderBy(asc(SessionMessageTable.seq))
            .all()
            .pipe(Effect.orDie)
          const partRows = yield* db
            .select({ ordinal: SessionPartTable.ordinal })
            .from(SessionPartTable)
            .where(eq(SessionPartTable.session_id, id))
            .all()
            .pipe(Effect.orDie)
          const inboxRows = yield* db
            .select({ id: SessionInboxTable.id })
            .from(SessionInboxTable)
            .where(eq(SessionInboxTable.session_id, id))
            .all()
            .pipe(Effect.orDie)
          const eventRows = yield* db
            .select({ seq: EventTable.seq })
            .from(EventTable)
            .where(eq(EventTable.aggregate_id, id))
            .orderBy(asc(EventTable.seq))
            .all()
            .pipe(Effect.orDie)

          const messages = info ? yield* store.messages({ sessionID: id, order: "asc" }) : []
          const messageTexts = messages.filter((m): m is SessionMessage.User => m.type === "user").map((m) => m.text)

          sessions[id] = {
            storePresent: info !== undefined,
            storeTitle: info?.title ?? null,
            storeDirSlot: info ? (app.shDirSlotFor(info.location.directory) ?? null) : null,
            storeProjectId: info?.projectID ?? null,
            storeArchived: info?.time.archived !== undefined,
            tableRowCount: tableRows.length,
            tableTitle: tableRows[0]?.title ?? null,
            messageTexts,
            messageSeqs: msgRows.map((r) => r.seq),
            partRowCount: partRows.length,
            inboxCount: inboxRows.length,
            eventCount: eventRows.length,
            eventSeqs: eventRows.map((r) => r.seq),
          }
        }
        return { sessions }
      }),
    ),
  check: ({ state, snap }) => {
    for (const slot of SH_BASE_SLOTS) {
      const id = shBaseSessionId(slot)
      const expected = state.live[slot]
      const actual = snap.sessions[id]
      assert(actual !== undefined, "session-history.snapshot-has-slot", JSON.stringify({ id }))
      if (!actual) continue

      if (!expected) {
        assert(!actual.storePresent, "session-history.removed-absent-from-store", JSON.stringify({ id, actual }))
        assert(actual.tableRowCount === 0, "session-history.removed-absent-from-table", JSON.stringify({ id, actual }))
        assert(
          actual.messageSeqs.length === 0,
          "session-history.removed-no-orphan-messages",
          JSON.stringify({ id, count: actual.messageSeqs.length }),
        )
        assert(
          actual.partRowCount === 0,
          "session-history.removed-no-orphan-parts",
          JSON.stringify({ id, count: actual.partRowCount }),
        )
        assert(
          actual.inboxCount === 0,
          "session-history.removed-no-orphan-inbox",
          JSON.stringify({ id, count: actual.inboxCount }),
        )
        assert(
          actual.eventCount === 0,
          "session-history.removed-no-orphan-events",
          JSON.stringify({ id, count: actual.eventCount }),
        )
        continue
      }

      assert(actual.storePresent, "session-history.live-present-in-store", JSON.stringify({ id }))
      assert(
        actual.tableRowCount === 1,
        "session-history.live-unique-row",
        JSON.stringify({ id, count: actual.tableRowCount }),
      )
      assert(
        actual.storeTitle === expected.title && actual.tableTitle === expected.title,
        "session-history.live-title-matches",
        JSON.stringify({ id, expected: expected.title, store: actual.storeTitle, table: actual.tableTitle }),
      )
      assert(
        actual.storeDirSlot === "sh-dir-0",
        "session-history.live-directory-matches",
        JSON.stringify({ id, expected: "sh-dir-0", actual: actual.storeDirSlot }),
      )
      assert(
        actual.storeProjectId === expected.projectId,
        "session-history.live-project-matches",
        JSON.stringify({ id, expected: expected.projectId, actual: actual.storeProjectId }),
      )
      assert(
        actual.storeArchived === expected.archived,
        "session-history.live-archive-matches",
        JSON.stringify({ id, expected: expected.archived, actual: actual.storeArchived }),
      )
      assert(
        JSON.stringify(actual.messageTexts) === JSON.stringify(expected.projectedTexts),
        "session-history.live-messages-match",
        JSON.stringify({ id, expected: expected.projectedTexts, actual: actual.messageTexts }),
      )
      assert(
        actual.inboxCount === expected.inboxTexts.length,
        "session-history.live-inbox-count-matches",
        JSON.stringify({ id, expected: expected.inboxTexts.length, actual: actual.inboxCount }),
      )
      assert(
        actual.eventCount >= expected.minEventCount,
        "session-history.live-durable-events-present",
        JSON.stringify({ id, min: expected.minEventCount, actual: actual.eventCount }),
      )
      for (let i = 1; i < actual.messageSeqs.length; i += 1) {
        assert(
          actual.messageSeqs[i]! > actual.messageSeqs[i - 1]!,
          "session-history.message-seq-monotonic",
          JSON.stringify({ id, seqs: actual.messageSeqs }),
        )
      }
      for (let i = 1; i < actual.eventSeqs.length; i += 1) {
        assert(
          actual.eventSeqs[i]! > actual.eventSeqs[i - 1]!,
          "session-history.event-seq-monotonic",
          JSON.stringify({ id, seqs: actual.eventSeqs }),
        )
      }
    }
  },
}
