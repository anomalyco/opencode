import { assert, choice, type Choice } from "@anomaly/tear/mbt"
import { Database } from "@opencode/core/database/database"
import { Session } from "@opencode/core/session"
import { SessionExecution } from "@opencode/core/session/execution"
import { SessionInbox } from "@opencode/core/session/inbox"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionInboxTable } from "@opencode/core/session/sql"
import { SessionStore } from "@opencode/core/session/store"
import { asc, eq } from "drizzle-orm"
import { Effect } from "effect"
import type { ModelSlice } from "../compose"
import { eventBusSimpleSlice } from "../event-bus/simple"
import { interactionsSimpleSlice } from "../interactions/simple"
import { locationLifecycleSimpleSlice } from "../location-lifecycle/simple"
import { sessionHistorySimpleSlice } from "../session-history/simple"
import { SE_SLOTS, seInboxId, seSessionId, seUnknownSessionId, type SeSlot, type SessionExecutionApp } from "./app"

export type SessionExecutionSimpleAction =
  | { readonly op: "createSession"; readonly slot: SeSlot }
  | {
      readonly op: "admitPrompt"
      readonly slot: SeSlot
      readonly inboxId: string
      readonly text: string
      readonly delivery: SessionInbox.Delivery
      readonly isDuplicate: boolean
    }
  | { readonly op: "cancelInbox"; readonly slot: SeSlot; readonly inboxId: string }
  | {
      readonly op: "setInboxMode"
      readonly slot: SeSlot
      readonly inboxId: string
      readonly delivery: SessionInbox.Delivery
    }
  | { readonly op: "resume"; readonly slot: SeSlot }
  | { readonly op: "interruptIdle"; readonly target: SeSlot | "unknown" }

interface TrackedInboxItem {
  readonly id: string
  readonly originalText: string
  delivery: SessionInbox.Delivery
  status: "pending" | "delivered" | "cancelled"
  readonly admitOrder: number
}

interface TrackedSeSession {
  readonly id: string
  items: Record<string, TrackedInboxItem>
  nextSeq: number
  orderCounter: number
}

export interface SessionExecutionSimpleState {
  sessions: Partial<Record<SeSlot, TrackedSeSession>>
}

export interface SimpleInboxRowSnap {
  readonly id: string
  readonly type: string
  readonly delivery: string
  readonly enqueuedSeq: number
}

export interface SimpleUserMessageSnap {
  readonly id: string
  readonly text: string
}

export interface SimpleSeSessionSnap {
  readonly exists: boolean
  readonly active: boolean
  readonly claimed: boolean
  readonly inboxRows: SimpleInboxRowSnap[]
  readonly userMessages: SimpleUserMessageSnap[]
  readonly assistantCount: number
}

export interface SessionExecutionSimpleSnap {
  readonly sessions: Record<string, SimpleSeSessionSnap>
}

type SimpleReply =
  | { readonly op: "createSession"; readonly slot: SeSlot; readonly id: string }
  | {
      readonly op: "admitPrompt"
      readonly slot: SeSlot
      readonly inboxId: string
      readonly text: string
      readonly delivery: SessionInbox.Delivery
      readonly isDuplicate: boolean
      readonly ok: boolean
      readonly returnedText: string | null
    }
  | { readonly op: "cancelInbox"; readonly slot: SeSlot; readonly inboxId: string; readonly ok: boolean }
  | {
      readonly op: "setInboxMode"
      readonly slot: SeSlot
      readonly inboxId: string
      readonly delivery: SessionInbox.Delivery
      readonly ok: boolean
    }
  | { readonly op: "resume"; readonly slot: SeSlot; readonly ok: boolean }
  | { readonly op: "interruptIdle"; readonly target: SeSlot | "unknown"; readonly interrupted: boolean }

export const sessionExecutionSimpleSlice: ModelSlice<
  SessionExecutionApp,
  SessionExecutionSimpleAction,
  SessionExecutionSimpleState,
  SessionExecutionSimpleSnap,
  "simple"
> = {
  name: "session-execution",
  tier: "simple",
  deps: [eventBusSimpleSlice, interactionsSimpleSlice, locationLifecycleSimpleSlice, sessionHistorySimpleSlice],
  state: () => ({
    sessions: {},
  }),
  choices: ({ state }) => {
    const out: Choice<SessionExecutionSimpleAction>[] = []
    out.push(choice({ op: "interruptIdle", target: "unknown" }, 1))

    for (const slot of SE_SLOTS) {
      const tracked = state.sessions[slot]
      if (!tracked) {
        out.push(choice({ op: "createSession", slot }, 5))
        continue
      }

      const items = Object.values(tracked.items)
      const pending = items.filter((item) => item.status === "pending")
      const delivered = items.filter((item) => item.status === "delivered")

      if (pending.length < 3 && tracked.nextSeq <= 6) {
        const nextId = seInboxId(slot, tracked.nextSeq)
        out.push(
          choice(
            {
              op: "admitPrompt",
              slot,
              inboxId: nextId,
              text: `se-${slot}-steer-${tracked.nextSeq}`,
              delivery: "steer",
              isDuplicate: false,
            },
            4,
          ),
        )
        out.push(
          choice(
            {
              op: "admitPrompt",
              slot,
              inboxId: nextId,
              text: `se-${slot}-queue-${tracked.nextSeq}`,
              delivery: "queue",
              isDuplicate: false,
            },
            3,
          ),
        )
      }

      // Idempotent re-admission of an existing pending or already-delivered item ID.
      const reuseTarget = pending[0] ?? delivered[0]
      if (reuseTarget) {
        out.push(
          choice(
            {
              op: "admitPrompt",
              slot,
              inboxId: reuseTarget.id,
              text: `se-overwrite-attempt-${tracked.nextSeq}`,
              delivery: reuseTarget.delivery === "steer" ? "queue" : "steer",
              isDuplicate: true,
            },
            2,
          ),
        )
      }

      if (pending[0]) {
        out.push(choice({ op: "cancelInbox", slot, inboxId: pending[0].id }, 2))
        const flipped: SessionInbox.Delivery = pending[0].delivery === "steer" ? "queue" : "steer"
        out.push(choice({ op: "setInboxMode", slot, inboxId: pending[0].id, delivery: flipped }, 2))
      }

      out.push(choice({ op: "resume", slot }, pending.length > 0 ? 5 : 2))
      out.push(choice({ op: "interruptIdle", target: slot }, 2))
    }

    return out
  },
  act: async (app, action): Promise<SimpleReply> => {
    if (action.op === "createSession") {
      const sessionID = seSessionId(action.slot)
      return app.runSessionExecution(
        Effect.gen(function* () {
          const sessions = yield* Session.Service
          const info = yield* sessions.create({
            id: sessionID,
            location: app.seRef("se-dir-0"),
            title: `SE-${action.slot}`,
          })
          return { op: "createSession" as const, slot: action.slot, id: info.id }
        }),
      )
    }

    if (action.op === "admitPrompt") {
      const sessionID = seSessionId(action.slot)
      const id = SessionMessage.ID.make(action.inboxId)
      return app.runSessionExecution(
        Effect.gen(function* () {
          const sessions = yield* Session.Service
          const res = yield* Effect.result(
            sessions.prompt({
              sessionID,
              id,
              text: action.text,
              delivery: action.delivery,
              resume: false,
            }),
          )
          if (res._tag !== "Success") {
            return {
              op: "admitPrompt" as const,
              slot: action.slot,
              inboxId: action.inboxId,
              text: action.text,
              delivery: action.delivery,
              isDuplicate: action.isDuplicate,
              ok: false,
              returnedText: null,
            }
          }
          const returnedText = res.success.type === "user" ? res.success.payload.text : null
          return {
            op: "admitPrompt" as const,
            slot: action.slot,
            inboxId: action.inboxId,
            text: action.text,
            delivery: action.delivery,
            isDuplicate: action.isDuplicate,
            ok: true,
            returnedText,
          }
        }),
      )
    }

    if (action.op === "cancelInbox") {
      const sessionID = seSessionId(action.slot)
      const inboxID = SessionMessage.ID.make(action.inboxId)
      return app.runSessionExecution(
        Effect.gen(function* () {
          const sessions = yield* Session.Service
          const res = yield* Effect.result(sessions.cancelInbox({ sessionID, inboxID }))
          return {
            op: "cancelInbox" as const,
            slot: action.slot,
            inboxId: action.inboxId,
            ok: res._tag === "Success",
          }
        }),
      )
    }

    if (action.op === "setInboxMode") {
      const sessionID = seSessionId(action.slot)
      const inboxID = SessionMessage.ID.make(action.inboxId)
      if (action.delivery === "steer") {
        // Session.steerInbox wakes execution, so run under the LLM lock and await idle.
        return app.withLlmLock(async () => {
          app.setLlmOutcome("ok")
          return app.runSessionExecution(
            Effect.gen(function* () {
              const sessions = yield* Session.Service
              const exec = yield* SessionExecution.Service
              const res = yield* Effect.result(sessions.steerInbox({ sessionID, inboxID }))
              yield* exec.awaitIdle(sessionID)
              return {
                op: "setInboxMode" as const,
                slot: action.slot,
                inboxId: action.inboxId,
                delivery: action.delivery,
                ok: res._tag === "Success",
              }
            }),
          )
        })
      }
      return app.runSessionExecution(
        Effect.gen(function* () {
          const sessions = yield* Session.Service
          const res = yield* Effect.result(sessions.queueInbox({ sessionID, inboxID }))
          return {
            op: "setInboxMode" as const,
            slot: action.slot,
            inboxId: action.inboxId,
            delivery: action.delivery,
            ok: res._tag === "Success",
          }
        }),
      )
    }

    if (action.op === "resume") {
      const sessionID = seSessionId(action.slot)
      return app.withLlmLock(async () => {
        app.setLlmOutcome("ok")
        return app.runSessionExecution(
          Effect.gen(function* () {
            const sessions = yield* Session.Service
            const exec = yield* SessionExecution.Service
            const res = yield* Effect.result(sessions.resume(sessionID))
            yield* exec.awaitIdle(sessionID)
            return { op: "resume" as const, slot: action.slot, ok: res._tag === "Success" }
          }),
        )
      })
    }

    const sessionID = action.target === "unknown" ? seUnknownSessionId() : seSessionId(action.target)
    return app.runSessionExecution(
      Effect.gen(function* () {
        const sessions = yield* Session.Service
        const interrupted = yield* sessions.interrupt(sessionID)
        return { op: "interruptIdle" as const, target: action.target, interrupted }
      }),
    )
  },
  reply: ({ state, reply, emit }) => {
    const r = reply as SimpleReply

    if (r.op === "createSession") {
      if (!state.sessions[r.slot]) {
        state.sessions[r.slot] = {
          id: r.id,
          items: {},
          nextSeq: 1,
          orderCounter: 1,
        }
      }
      emit("create-session", { slot: r.slot })
      return
    }

    if (r.op === "admitPrompt") {
      assert(
        r.ok,
        "session-execution.admit-succeeds",
        JSON.stringify({ slot: r.slot, inboxId: r.inboxId, isDuplicate: r.isDuplicate }),
      )
      const tracked = state.sessions[r.slot]
      if (!tracked) return
      const existing = tracked.items[r.inboxId]
      if (existing) {
        assert(
          r.returnedText === existing.originalText,
          "session-execution.idempotent-first-admission-wins",
          JSON.stringify({
            slot: r.slot,
            inboxId: r.inboxId,
            expected: existing.originalText,
            actual: r.returnedText,
          }),
        )
        emit("admit-idempotent", { slot: r.slot, status: existing.status })
        return
      }
      tracked.items[r.inboxId] = {
        id: r.inboxId,
        originalText: r.text,
        delivery: r.delivery,
        status: "pending",
        admitOrder: tracked.orderCounter,
      }
      tracked.nextSeq += 1
      tracked.orderCounter += 1
      emit("admit-prompt", { slot: r.slot, delivery: r.delivery })
      return
    }

    if (r.op === "cancelInbox") {
      assert(r.ok, "session-execution.cancel-pending-succeeds", JSON.stringify({ slot: r.slot, inboxId: r.inboxId }))
      const tracked = state.sessions[r.slot]
      const item = tracked?.items[r.inboxId]
      if (item) item.status = "cancelled"
      emit("cancel-inbox", { slot: r.slot })
      return
    }

    if (r.op === "setInboxMode") {
      assert(
        r.ok,
        "session-execution.set-mode-succeeds",
        JSON.stringify({ slot: r.slot, inboxId: r.inboxId, delivery: r.delivery }),
      )
      const tracked = state.sessions[r.slot]
      const item = tracked?.items[r.inboxId]
      if (item) item.delivery = r.delivery
      if (r.delivery === "steer" && tracked) {
        // steerInbox wakes the session and drains all pending inbox items to idle.
        for (const pendingItem of Object.values(tracked.items)) {
          if (pendingItem.status === "pending") pendingItem.status = "delivered"
        }
      }
      emit("set-inbox-mode", { slot: r.slot, delivery: r.delivery })
      return
    }

    if (r.op === "resume") {
      assert(r.ok, "session-execution.resume-succeeds", JSON.stringify({ slot: r.slot }))
      const tracked = state.sessions[r.slot]
      if (tracked) {
        for (const item of Object.values(tracked.items)) {
          if (item.status === "pending") item.status = "delivered"
        }
      }
      emit("resume", { slot: r.slot })
      return
    }

    assert(
      r.interrupted === false,
      "session-execution.interrupt-idle-noop",
      JSON.stringify({ target: r.target, interrupted: r.interrupted }),
    )
    emit("interrupt-idle", { target: r.target })
  },
  observe: (app) =>
    app.runSessionExecution(
      Effect.gen(function* () {
        const store = yield* SessionStore.Service
        const exec = yield* SessionExecution.Service
        const { db } = yield* Database.Service
        const activeSet = yield* exec.active
        const suspendedSet = new Set(yield* store.listSuspended())
        const sessions: Record<string, SimpleSeSessionSnap> = {}

        for (const slot of SE_SLOTS) {
          const id = seSessionId(slot)
          const info = yield* store.get(id)
          const inboxRows = yield* db
            .select({
              id: SessionInboxTable.id,
              type: SessionInboxTable.type,
              delivery: SessionInboxTable.delivery,
              enqueuedSeq: SessionInboxTable.enqueued_seq,
            })
            .from(SessionInboxTable)
            .where(eq(SessionInboxTable.session_id, id))
            .orderBy(asc(SessionInboxTable.enqueued_seq))
            .all()
            .pipe(Effect.orDie)

          const messages = info ? yield* store.messages({ sessionID: id, order: "asc" }) : []
          const userMessages = messages
            .filter((m): m is SessionMessage.User => m.type === "user")
            .map((m) => ({ id: m.id, text: m.text }))
          const assistantCount = messages.filter((m) => m.type === "assistant").length

          sessions[id] = {
            exists: info !== undefined,
            active: activeSet.has(id),
            claimed: suspendedSet.has(id),
            inboxRows,
            userMessages,
            assistantCount,
          }
        }
        return { sessions }
      }),
    ),
  check: ({ state, snap }) => {
    for (const slot of SE_SLOTS) {
      const id = seSessionId(slot)
      const tracked = state.sessions[slot]
      const actual = snap.sessions[id]
      assert(actual !== undefined, "session-execution.snap-present", JSON.stringify({ id }))
      if (!actual) continue

      const inboxIds = actual.inboxRows.map((r) => r.id)
      const uniqueInboxIds = new Set(inboxIds)
      assert(
        uniqueInboxIds.size === inboxIds.length,
        "session-execution.no-duplicate-inbox-ids",
        JSON.stringify({ id, inboxIds }),
      )

      const userMsgIds = actual.userMessages.map((m) => m.id)
      const uniqueUserMsgIds = new Set(userMsgIds)
      assert(
        uniqueUserMsgIds.size === userMsgIds.length,
        "session-execution.no-duplicate-user-message-ids",
        JSON.stringify({ id, userMsgIds }),
      )

      // No ID may exist in both session_inbox and SessionMessageTable simultaneously.
      for (const rowId of inboxIds) {
        assert(
          !uniqueUserMsgIds.has(rowId),
          "session-execution.inbox-disjoint-from-messages",
          JSON.stringify({ id, rowId }),
        )
      }

      if (!tracked) continue

      assert(actual.exists, "session-execution.created-session-exists", JSON.stringify({ id }))
      assert(!actual.active, "session-execution.idle-at-quiet", JSON.stringify({ id }))
      assert(!actual.claimed, "session-execution.claim-released-at-quiet", JSON.stringify({ id }))

      const inboxById = new Map(actual.inboxRows.map((r) => [r.id, r]))
      const msgById = new Map(actual.userMessages.map((m) => [m.id, m]))

      for (const item of Object.values(tracked.items)) {
        if (item.status === "pending") {
          const row = inboxById.get(item.id)
          assert(
            row !== undefined,
            "session-execution.pending-present-in-inbox",
            JSON.stringify({ id, itemId: item.id }),
          )
          if (row) {
            assert(
              row.delivery === item.delivery,
              "session-execution.pending-delivery-matches",
              JSON.stringify({ id, itemId: item.id, expected: item.delivery, actual: row.delivery }),
            )
          }
          assert(
            !msgById.has(item.id),
            "session-execution.pending-not-in-messages",
            JSON.stringify({ id, itemId: item.id }),
          )
          continue
        }

        if (item.status === "delivered") {
          assert(
            !inboxById.has(item.id),
            "session-execution.delivered-absent-from-inbox",
            JSON.stringify({ id, itemId: item.id }),
          )
          const msg = msgById.get(item.id)
          assert(
            msg !== undefined,
            "session-execution.delivered-present-in-messages",
            JSON.stringify({ id, itemId: item.id }),
          )
          if (msg) {
            assert(
              msg.text === item.originalText,
              "session-execution.delivered-preserves-first-text",
              JSON.stringify({ id, itemId: item.id, expected: item.originalText, actual: msg.text }),
            )
          }
          continue
        }

        // Cancelled before delivery
        assert(
          !inboxById.has(item.id),
          "session-execution.cancelled-absent-from-inbox",
          JSON.stringify({ id, itemId: item.id }),
        )
        assert(
          !msgById.has(item.id),
          "session-execution.cancelled-absent-from-messages",
          JSON.stringify({ id, itemId: item.id }),
        )
      }
    }
  },
}
