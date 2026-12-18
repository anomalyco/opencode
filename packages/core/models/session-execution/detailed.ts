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

export type DetailedLlmMode = "ok" | "retryableThenOk" | "authError" | "nonRetryableError"

export type SessionExecutionDetailedAction =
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
  | {
      readonly op: "crossSessionIdReuse"
      readonly fromSlot: SeSlot
      readonly toSlot: SeSlot
      readonly inboxId: string
    }
  | { readonly op: "steerVsQueueBatch"; readonly slot: SeSlot; readonly batchSeq: number }
  | { readonly op: "toolCallWithMidRunSteer"; readonly slot: SeSlot; readonly runSeq: number }
  | {
      readonly op: "resumeWithLlmOutcome"
      readonly slot: SeSlot
      readonly mode: DetailedLlmMode
      readonly seedInboxId: string
    }
  | { readonly op: "concurrentResumeWake"; readonly slot: SeSlot; readonly seedInboxId: string }
  | { readonly op: "suspendAndRestart"; readonly slot: SeSlot; readonly seedInboxId: string }
  | { readonly op: "staleInboxMutationFails"; readonly slot: SeSlot; readonly inboxId: string }
  | { readonly op: "unknownSessionOps" }
  | { readonly op: "interruptIdle"; readonly slot: SeSlot }

interface DetailedTrackedItem {
  readonly id: string
  originalText: string
  cancelled: boolean
  delivered: boolean
}

interface DetailedTrackedSession {
  readonly id: string
  items: Record<string, DetailedTrackedItem>
  nextSeq: number
  batchSeq: number
  toolRunSeq: number
  seenRestartNotice: boolean
}

export interface SessionExecutionDetailedState {
  sessions: Partial<Record<SeSlot, DetailedTrackedSession>>
}

export interface DetailedInboxRowSnap {
  readonly id: string
  readonly type: string
  readonly delivery: string
  readonly enqueuedSeq: number
}

export interface DetailedUserMessageSnap {
  readonly id: string
  readonly text: string
}

export interface DetailedSeSessionSnap {
  readonly exists: boolean
  readonly active: boolean
  readonly claimed: boolean
  readonly inboxRows: DetailedInboxRowSnap[]
  readonly userMessages: DetailedUserMessageSnap[]
  readonly restartNoticeCount: number
  readonly assistantCount: number
}

export interface SessionExecutionDetailedSnap {
  readonly sessions: Record<string, DetailedSeSessionSnap>
}

type DetailedReply =
  | { readonly op: "createSession"; readonly slot: SeSlot; readonly id: string }
  | {
      readonly op: "admitPrompt"
      readonly slot: SeSlot
      readonly inboxId: string
      readonly isDuplicate: boolean
      readonly ok: boolean
      readonly returnedText: string | null
    }
  | {
      readonly op: "cancelInbox"
      readonly slot: SeSlot
      readonly inboxId: string
      readonly ok: boolean
      readonly errorTag: string | null
    }
  | {
      readonly op: "setInboxMode"
      readonly slot: SeSlot
      readonly inboxId: string
      readonly delivery: SessionInbox.Delivery
      readonly ok: boolean
      readonly errorTag: string | null
    }
  | {
      readonly op: "crossSessionIdReuse"
      readonly fromSlot: SeSlot
      readonly toSlot: SeSlot
      readonly inboxId: string
      readonly ok: boolean
      readonly errorTag: string | null
    }
  | {
      readonly op: "steerVsQueueBatch"
      readonly slot: SeSlot
      readonly batchSeq: number
      readonly q1Id: string
      readonly q2Id: string
      readonly s1Id: string
      readonly ok: boolean
      readonly deliveredOrder: string[]
    }
  | {
      readonly op: "toolCallWithMidRunSteer"
      readonly slot: SeSlot
      readonly runSeq: number
      readonly promptId: string
      readonly steerId: string
      readonly ok: boolean
      readonly toolCallDelta: number
      readonly steerAdmitted: boolean
      readonly promptDelivered: boolean
      readonly steerDelivered: boolean
      readonly inboxCountAfter: number
    }
  | {
      readonly op: "resumeWithLlmOutcome"
      readonly slot: SeSlot
      readonly mode: DetailedLlmMode
      readonly seedInboxId: string
      readonly seedText: string
      readonly ok: boolean
      readonly errorTag: string | null
      readonly retryHookDelta: number
      readonly claimedAfter: boolean
    }
  | {
      readonly op: "concurrentResumeWake"
      readonly slot: SeSlot
      readonly seedInboxId: string
      readonly seedText: string
      readonly ok: boolean
      readonly matchCount: number
      readonly claimedAfter: boolean
    }
  | {
      readonly op: "suspendAndRestart"
      readonly slot: SeSlot
      readonly seedInboxId: string
      readonly seedText: string
      readonly claimedBeforeRestart: boolean
      readonly claimedAfter: boolean
      readonly restartNoticeCount: number
      readonly restarted: true
    }
  | {
      readonly op: "staleInboxMutationFails"
      readonly slot: SeSlot
      readonly inboxId: string
      readonly cancelErrorTag: string | null
      readonly steerErrorTag: string | null
    }
  | {
      readonly op: "unknownSessionOps"
      readonly resumeErrorTag: string | null
      readonly cancelErrorTag: string | null
      readonly interruptResult: boolean
    }
  | { readonly op: "interruptIdle"; readonly slot: SeSlot; readonly interrupted: boolean }

function extractErrorTag(err: unknown): string {
  if (typeof err === "object" && err !== null && "_tag" in err) {
    return String((err as { readonly _tag: unknown })._tag)
  }
  return String(err)
}

export const sessionExecutionDetailedSlice: ModelSlice<
  SessionExecutionApp,
  SessionExecutionDetailedAction,
  SessionExecutionDetailedState,
  SessionExecutionDetailedSnap,
  "detailed"
> = {
  name: "session-execution",
  tier: "detailed",
  deps: [eventBusSimpleSlice, interactionsSimpleSlice, locationLifecycleSimpleSlice, sessionHistorySimpleSlice],
  state: () => ({
    sessions: {},
  }),
  choices: ({ state, snap }) => {
    const out: Choice<SessionExecutionDetailedAction>[] = []
    out.push(choice({ op: "unknownSessionOps" }, 1))

    for (const slot of SE_SLOTS) {
      const tracked = state.sessions[slot]
      if (!tracked) {
        out.push(choice({ op: "createSession", slot }, 6))
        continue
      }

      const id = seSessionId(slot)
      const actual = snap.sessions[id]
      const pendingIds = new Set((actual?.inboxRows ?? []).map((r) => r.id))
      const deliveredIds = new Set((actual?.userMessages ?? []).map((m) => m.id))
      const items = Object.values(tracked.items)
      const pendingItems = items.filter((item) => !item.cancelled && pendingIds.has(item.id))
      const deliveredItems = items.filter((item) => !item.cancelled && deliveredIds.has(item.id))
      const cancelledItems = items.filter((item) => item.cancelled)

      const nextId = seInboxId(slot, tracked.nextSeq)

      if (pendingItems.length < 3 && tracked.nextSeq <= 12) {
        out.push(
          choice(
            {
              op: "admitPrompt",
              slot,
              inboxId: nextId,
              text: `se-d-${slot}-${tracked.nextSeq}`,
              delivery: "steer",
              isDuplicate: false,
            },
            3,
          ),
        )
        out.push(
          choice(
            {
              op: "admitPrompt",
              slot,
              inboxId: nextId,
              text: `se-d-${slot}-${tracked.nextSeq}`,
              delivery: "queue",
              isDuplicate: false,
            },
            3,
          ),
        )
      }

      const reuseTarget = pendingItems[0] ?? deliveredItems[0]
      if (reuseTarget) {
        out.push(
          choice(
            {
              op: "admitPrompt",
              slot,
              inboxId: reuseTarget.id,
              text: `se-overwrite-${tracked.nextSeq}`,
              delivery: "steer",
              isDuplicate: true,
            },
            2,
          ),
        )
      }

      const otherSlot: SeSlot = slot === 0 ? 1 : 0
      if (state.sessions[otherSlot] && reuseTarget) {
        out.push(
          choice(
            {
              op: "crossSessionIdReuse",
              fromSlot: slot,
              toSlot: otherSlot,
              inboxId: reuseTarget.id,
            },
            3,
          ),
        )
      }

      if (pendingItems[0]) {
        const row = actual?.inboxRows.find((r) => r.id === pendingItems[0].id)
        out.push(choice({ op: "cancelInbox", slot, inboxId: pendingItems[0].id }, 2))
        const flipped: SessionInbox.Delivery = row?.delivery === "steer" ? "queue" : "steer"
        out.push(choice({ op: "setInboxMode", slot, inboxId: pendingItems[0].id, delivery: flipped }, 2))
      }

      const staleTarget = deliveredItems[0] ?? cancelledItems[0]
      if (staleTarget) {
        out.push(choice({ op: "staleInboxMutationFails", slot, inboxId: staleTarget.id }, 2))
      }

      if (pendingItems.length === 0 && tracked.batchSeq <= 3) {
        out.push(choice({ op: "steerVsQueueBatch", slot, batchSeq: tracked.batchSeq }, 3))
      }

      if (tracked.toolRunSeq <= 3) {
        out.push(choice({ op: "toolCallWithMidRunSteer", slot, runSeq: tracked.toolRunSeq }, 3))
      }

      if (tracked.nextSeq <= 12) {
        out.push(choice({ op: "resumeWithLlmOutcome", slot, mode: "ok", seedInboxId: nextId }, 3))
        out.push(choice({ op: "resumeWithLlmOutcome", slot, mode: "retryableThenOk", seedInboxId: nextId }, 2))
        out.push(choice({ op: "resumeWithLlmOutcome", slot, mode: "authError", seedInboxId: nextId }, 2))
        out.push(choice({ op: "resumeWithLlmOutcome", slot, mode: "nonRetryableError", seedInboxId: nextId }, 2))
        out.push(choice({ op: "concurrentResumeWake", slot, seedInboxId: nextId }, 3))
        out.push(choice({ op: "suspendAndRestart", slot, seedInboxId: nextId }, 2))
      }

      out.push(choice({ op: "interruptIdle", slot }, 1))
    }

    return out
  },
  act: async (app, action): Promise<DetailedReply> => {
    if (action.op === "createSession") {
      const sessionID = seSessionId(action.slot)
      return app.runSessionExecution(
        Effect.gen(function* () {
          const sessions = yield* Session.Service
          const info = yield* sessions.create({
            id: sessionID,
            location: app.seRef("se-dir-0"),
            title: `SE-D-${action.slot}`,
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
            errorTag: res._tag === "Failure" ? extractErrorTag(res.failure) : null,
          }
        }),
      )
    }

    if (action.op === "setInboxMode") {
      const sessionID = seSessionId(action.slot)
      const inboxID = SessionMessage.ID.make(action.inboxId)
      if (action.delivery === "steer") {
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
                errorTag: res._tag === "Failure" ? extractErrorTag(res.failure) : null,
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
            errorTag: res._tag === "Failure" ? extractErrorTag(res.failure) : null,
          }
        }),
      )
    }

    if (action.op === "crossSessionIdReuse") {
      const targetSessionID = seSessionId(action.toSlot)
      const id = SessionMessage.ID.make(action.inboxId)
      return app.runSessionExecution(
        Effect.gen(function* () {
          const sessions = yield* Session.Service
          const res = yield* Effect.result(
            sessions.prompt({
              sessionID: targetSessionID,
              id,
              text: "cross-session-collision",
              delivery: "steer",
              resume: false,
            }),
          )
          return {
            op: "crossSessionIdReuse" as const,
            fromSlot: action.fromSlot,
            toSlot: action.toSlot,
            inboxId: action.inboxId,
            ok: res._tag === "Success",
            errorTag: res._tag === "Failure" ? extractErrorTag(res.failure) : null,
          }
        }),
      )
    }

    if (action.op === "steerVsQueueBatch") {
      const sessionID = seSessionId(action.slot)
      const q1Id = SessionMessage.ID.make(`msg_se_b${action.slot}_${action.batchSeq}_q1`)
      const q2Id = SessionMessage.ID.make(`msg_se_b${action.slot}_${action.batchSeq}_q2`)
      const s1Id = SessionMessage.ID.make(`msg_se_b${action.slot}_${action.batchSeq}_s1`)
      return app.withLlmLock(async () => {
        app.setLlmOutcome("ok")
        return app.runSessionExecution(
          Effect.gen(function* () {
            const sessions = yield* Session.Service
            const exec = yield* SessionExecution.Service
            const store = yield* SessionStore.Service
            yield* sessions.prompt({
              sessionID,
              id: q1Id,
              text: `batch-q1-${action.batchSeq}`,
              delivery: "queue",
              resume: false,
            })
            yield* sessions.prompt({
              sessionID,
              id: q2Id,
              text: `batch-q2-${action.batchSeq}`,
              delivery: "queue",
              resume: false,
            })
            yield* sessions.prompt({
              sessionID,
              id: s1Id,
              text: `batch-s1-${action.batchSeq}`,
              delivery: "steer",
              resume: false,
            })
            const res = yield* Effect.result(sessions.resume(sessionID))
            yield* exec.awaitIdle(sessionID)
            const messages = yield* store.messages({ sessionID, order: "asc" })
            const batchSet = new Set<string>([q1Id, q2Id, s1Id])
            const deliveredOrder = messages
              .filter((m): m is SessionMessage.User => m.type === "user" && batchSet.has(m.id))
              .map((m) => m.id)
            return {
              op: "steerVsQueueBatch" as const,
              slot: action.slot,
              batchSeq: action.batchSeq,
              q1Id,
              q2Id,
              s1Id,
              ok: res._tag === "Success",
              deliveredOrder,
            }
          }),
        )
      })
    }

    if (action.op === "toolCallWithMidRunSteer") {
      const sessionID = seSessionId(action.slot)
      const promptId = SessionMessage.ID.make(`msg_se_t${action.slot}_${action.runSeq}_p`)
      const steerId = SessionMessage.ID.make(`msg_se_t${action.slot}_${action.runSeq}_s`)
      return app.withLlmLock(async () => {
        const beforeCalls = app.getToolCallCount()
        app.setLlmOutcome("toolThenText")
        app.armMidRunSteer({
          sessionID,
          id: steerId,
          text: `mid-run-steer-${action.runSeq}`,
        })
        try {
          return await app.runSessionExecution(
            Effect.gen(function* () {
              const sessions = yield* Session.Service
              const exec = yield* SessionExecution.Service
              const store = yield* SessionStore.Service
              const { db } = yield* Database.Service
              yield* sessions.prompt({
                sessionID,
                id: promptId,
                text: `tool-prompt-${action.runSeq}`,
                delivery: "steer",
                resume: false,
              })
              const res = yield* Effect.result(sessions.resume(sessionID))
              yield* exec.awaitIdle(sessionID)
              const messages = yield* store.messages({ sessionID, order: "asc" })
              const userIds = new Set(messages.filter((m) => m.type === "user").map((m) => m.id))
              const inboxRows = yield* db
                .select({ id: SessionInboxTable.id })
                .from(SessionInboxTable)
                .where(eq(SessionInboxTable.session_id, sessionID))
                .all()
                .pipe(Effect.orDie)
              return {
                op: "toolCallWithMidRunSteer" as const,
                slot: action.slot,
                runSeq: action.runSeq,
                promptId,
                steerId,
                ok: res._tag === "Success",
                toolCallDelta: app.getToolCallCount() - beforeCalls,
                steerAdmitted: app.takeMidRunSteerAdmitted(),
                promptDelivered: userIds.has(promptId),
                steerDelivered: userIds.has(steerId),
                inboxCountAfter: inboxRows.length,
              }
            }),
          )
        } finally {
          app.armMidRunSteer(undefined)
          app.setLlmOutcome("ok")
        }
      })
    }

    if (action.op === "resumeWithLlmOutcome") {
      const sessionID = seSessionId(action.slot)
      const seedId = SessionMessage.ID.make(action.seedInboxId)
      const seedText = `llm-${action.mode}-${action.seedInboxId}`
      return app.withLlmLock(async () => {
        const beforeRetry = app.getRetryHookCount()
        app.setLlmOutcome(action.mode)
        try {
          return await app.runSessionExecution(
            Effect.gen(function* () {
              const sessions = yield* Session.Service
              const exec = yield* SessionExecution.Service
              const store = yield* SessionStore.Service
              const admitted = yield* Effect.result(
                sessions.prompt({
                  sessionID,
                  id: seedId,
                  text: seedText,
                  delivery: "steer",
                  resume: false,
                }),
              )
              const actualText =
                admitted._tag === "Success" && admitted.success.type === "user"
                  ? admitted.success.payload.text
                  : seedText
              const res = yield* Effect.result(sessions.resume(sessionID))
              yield* exec.awaitIdle(sessionID)
              const suspended = yield* store.listSuspended()
              return {
                op: "resumeWithLlmOutcome" as const,
                slot: action.slot,
                mode: action.mode,
                seedInboxId: action.seedInboxId,
                seedText: actualText,
                ok: res._tag === "Success",
                errorTag: res._tag === "Failure" ? extractErrorTag(res.failure) : null,
                retryHookDelta: app.getRetryHookCount() - beforeRetry,
                claimedAfter: suspended.includes(sessionID),
              }
            }),
          )
        } finally {
          app.setLlmOutcome("ok")
        }
      })
    }

    if (action.op === "concurrentResumeWake") {
      const sessionID = seSessionId(action.slot)
      const seedId = SessionMessage.ID.make(action.seedInboxId)
      const seedText = `conc-${action.seedInboxId}`
      return app.withLlmLock(async () => {
        app.setLlmOutcome("ok")
        return app.runSessionExecution(
          Effect.gen(function* () {
            const sessions = yield* Session.Service
            const exec = yield* SessionExecution.Service
            const store = yield* SessionStore.Service
            const admitted = yield* Effect.result(
              sessions.prompt({
                sessionID,
                id: seedId,
                text: seedText,
                delivery: "steer",
                resume: false,
              }),
            )
            const actualText =
              admitted._tag === "Success" && admitted.success.type === "user" ? admitted.success.payload.text : seedText
            const res = yield* Effect.result(
              Effect.all([sessions.resume(sessionID), exec.wake(sessionID), sessions.resume(sessionID)], {
                concurrency: "unbounded",
              }),
            )
            yield* exec.awaitIdle(sessionID)
            const messages = yield* store.messages({ sessionID, order: "asc" })
            const matchCount = messages.filter((m) => m.id === seedId).length
            const suspended = yield* store.listSuspended()
            return {
              op: "concurrentResumeWake" as const,
              slot: action.slot,
              seedInboxId: action.seedInboxId,
              seedText: actualText,
              ok: res._tag === "Success",
              matchCount,
              claimedAfter: suspended.includes(sessionID),
            }
          }),
        )
      })
    }

    if (action.op === "suspendAndRestart") {
      const sessionID = seSessionId(action.slot)
      const seedId = SessionMessage.ID.make(action.seedInboxId)
      const seedText = `suspend-${action.seedInboxId}`
      const admitted = await app.runSessionExecution(
        Session.Service.use((sessions) =>
          Effect.result(
            sessions.prompt({
              sessionID,
              id: seedId,
              text: seedText,
              delivery: "steer",
              resume: false,
            }),
          ),
        ),
      )
      const actualText =
        admitted._tag === "Success" && admitted.success.type === "user" ? admitted.success.payload.text : seedText
      const { claimedBeforeRestart } = await app.suspendAndRestart(sessionID)
      const after = await app.runSessionExecution(
        Effect.gen(function* () {
          const store = yield* SessionStore.Service
          const suspended = yield* store.listSuspended()
          const messages = yield* store.messages({ sessionID, order: "asc" })
          const restartNoticeCount = messages.filter(
            (m) => m.type === "synthetic" && m.metadata?.notice === "restart",
          ).length
          return { claimedAfter: suspended.includes(sessionID), restartNoticeCount }
        }),
      )
      return {
        op: "suspendAndRestart" as const,
        slot: action.slot,
        seedInboxId: action.seedInboxId,
        seedText: actualText,
        claimedBeforeRestart,
        claimedAfter: after.claimedAfter,
        restartNoticeCount: after.restartNoticeCount,
        restarted: true as const,
      }
    }

    if (action.op === "staleInboxMutationFails") {
      const sessionID = seSessionId(action.slot)
      const inboxID = SessionMessage.ID.make(action.inboxId)
      return app.runSessionExecution(
        Effect.gen(function* () {
          const sessions = yield* Session.Service
          const cancelRes = yield* Effect.result(sessions.cancelInbox({ sessionID, inboxID }))
          const steerRes = yield* Effect.result(sessions.steerInbox({ sessionID, inboxID }))
          return {
            op: "staleInboxMutationFails" as const,
            slot: action.slot,
            inboxId: action.inboxId,
            cancelErrorTag: cancelRes._tag === "Failure" ? extractErrorTag(cancelRes.failure) : null,
            steerErrorTag: steerRes._tag === "Failure" ? extractErrorTag(steerRes.failure) : null,
          }
        }),
      )
    }

    if (action.op === "unknownSessionOps") {
      const unknownID = seUnknownSessionId()
      const bogusInboxID = SessionMessage.ID.make("msg_se_unknown_1")
      return app.runSessionExecution(
        Effect.gen(function* () {
          const sessions = yield* Session.Service
          const resumeRes = yield* Effect.result(sessions.resume(unknownID))
          const cancelRes = yield* Effect.result(sessions.cancelInbox({ sessionID: unknownID, inboxID: bogusInboxID }))
          const interruptResult = yield* sessions.interrupt(unknownID)
          return {
            op: "unknownSessionOps" as const,
            resumeErrorTag: resumeRes._tag === "Failure" ? extractErrorTag(resumeRes.failure) : null,
            cancelErrorTag: cancelRes._tag === "Failure" ? extractErrorTag(cancelRes.failure) : null,
            interruptResult,
          }
        }),
      )
    }

    const sessionID = seSessionId(action.slot)
    return app.runSessionExecution(
      Effect.gen(function* () {
        const sessions = yield* Session.Service
        const interrupted = yield* sessions.interrupt(sessionID)
        return { op: "interruptIdle" as const, slot: action.slot, interrupted }
      }),
    )
  },
  reply: ({ state, reply, emit }) => {
    const r = reply as DetailedReply

    if (r.op === "createSession") {
      if (!state.sessions[r.slot]) {
        state.sessions[r.slot] = {
          id: r.id,
          items: {},
          nextSeq: 1,
          batchSeq: 1,
          toolRunSeq: 1,
          seenRestartNotice: false,
        }
      }
      emit("create-session", { slot: r.slot })
      return
    }

    if (r.op === "admitPrompt") {
      assert(
        r.ok,
        "session-execution.detailed.admit-succeeds",
        JSON.stringify({ slot: r.slot, inboxId: r.inboxId, isDuplicate: r.isDuplicate }),
      )
      const tracked = state.sessions[r.slot]
      if (!tracked) return
      const existing = tracked.items[r.inboxId]
      if (existing) {
        if (existing.cancelled) {
          // A concurrent cancel removed the pending row before this admission ran, so it admitted fresh.
          existing.cancelled = false
          existing.delivered = false
          if (r.returnedText !== null) existing.originalText = r.returnedText
          emit("admit-after-cancel", { slot: r.slot })
          return
        }
        assert(
          r.returnedText === existing.originalText,
          "session-execution.detailed.idempotent-first-admission-wins",
          JSON.stringify({
            slot: r.slot,
            inboxId: r.inboxId,
            expected: existing.originalText,
            actual: r.returnedText,
          }),
        )
        emit("admit-idempotent", { slot: r.slot })
        return
      }
      if (r.returnedText !== null) {
        tracked.items[r.inboxId] = {
          id: r.inboxId,
          originalText: r.returnedText,
          cancelled: false,
          delivered: false,
        }
        tracked.nextSeq += 1
      }
      emit("admit-prompt", { slot: r.slot })
      return
    }

    if (r.op === "cancelInbox") {
      const tracked = state.sessions[r.slot]
      const item = tracked?.items[r.inboxId]
      if (r.ok && item) {
        item.cancelled = true
        emit("cancel-inbox-ok", { slot: r.slot })
        return
      }
      // Under concurrency: 2, a concurrent resume/steer may have already delivered or cancelled it.
      assert(
        r.errorTag === "Session.InboxConflictError",
        "session-execution.detailed.cancel-conflict-or-ok",
        JSON.stringify({ slot: r.slot, inboxId: r.inboxId, errorTag: r.errorTag }),
      )
      emit("cancel-inbox-conflict", { slot: r.slot })
      return
    }

    if (r.op === "setInboxMode") {
      if (!r.ok) {
        assert(
          r.errorTag === "Session.InboxConflictError",
          "session-execution.detailed.set-mode-conflict-or-ok",
          JSON.stringify({ slot: r.slot, inboxId: r.inboxId, errorTag: r.errorTag }),
        )
      }
      emit("set-inbox-mode", { slot: r.slot, delivery: r.delivery, ok: r.ok })
      return
    }

    if (r.op === "crossSessionIdReuse") {
      assert(
        !r.ok && r.errorTag === "Session.PromptConflictError",
        "session-execution.detailed.cross-session-reuse-rejected",
        JSON.stringify({
          fromSlot: r.fromSlot,
          toSlot: r.toSlot,
          inboxId: r.inboxId,
          ok: r.ok,
          errorTag: r.errorTag,
        }),
      )
      emit("cross-session-reuse-rejected", { fromSlot: r.fromSlot, toSlot: r.toSlot })
      return
    }

    if (r.op === "steerVsQueueBatch") {
      assert(r.ok, "session-execution.detailed.steer-vs-queue-succeeds", JSON.stringify({ slot: r.slot }))
      assert(
        r.deliveredOrder.length === 3 &&
          r.deliveredOrder[0] === r.s1Id &&
          r.deliveredOrder[1] === r.q1Id &&
          r.deliveredOrder[2] === r.q2Id,
        "session-execution.detailed.steer-priority-before-fifo-queue",
        JSON.stringify({
          slot: r.slot,
          expected: [r.s1Id, r.q1Id, r.q2Id],
          actual: r.deliveredOrder,
        }),
      )
      const tracked = state.sessions[r.slot]
      if (tracked) {
        tracked.batchSeq = Math.max(tracked.batchSeq, r.batchSeq + 1)
        if (!tracked.items[r.q1Id]) {
          tracked.items[r.q1Id] = {
            id: r.q1Id,
            originalText: `batch-q1-${r.batchSeq}`,
            cancelled: false,
            delivered: true,
          }
        }
        if (!tracked.items[r.q2Id]) {
          tracked.items[r.q2Id] = {
            id: r.q2Id,
            originalText: `batch-q2-${r.batchSeq}`,
            cancelled: false,
            delivered: true,
          }
        }
        if (!tracked.items[r.s1Id]) {
          tracked.items[r.s1Id] = {
            id: r.s1Id,
            originalText: `batch-s1-${r.batchSeq}`,
            cancelled: false,
            delivered: true,
          }
        }
      }
      emit("steer-vs-queue-batch", { slot: r.slot })
      return
    }

    if (r.op === "toolCallWithMidRunSteer") {
      assert(r.ok, "session-execution.detailed.tool-midrun-steer-succeeds", JSON.stringify({ slot: r.slot }))
      assert(
        r.toolCallDelta >= 1,
        "session-execution.detailed.tool-executed",
        JSON.stringify({ slot: r.slot, toolCallDelta: r.toolCallDelta }),
      )
      assert(r.steerAdmitted, "session-execution.detailed.midrun-steer-admitted", JSON.stringify({ slot: r.slot }))
      assert(
        r.promptDelivered && r.steerDelivered,
        "session-execution.detailed.midrun-steer-delivered",
        JSON.stringify({ slot: r.slot, promptDelivered: r.promptDelivered, steerDelivered: r.steerDelivered }),
      )
      const tracked = state.sessions[r.slot]
      if (tracked) {
        tracked.toolRunSeq = Math.max(tracked.toolRunSeq, r.runSeq + 1)
        if (!tracked.items[r.promptId]) {
          tracked.items[r.promptId] = {
            id: r.promptId,
            originalText: `tool-prompt-${r.runSeq}`,
            cancelled: false,
            delivered: true,
          }
        }
        if (!tracked.items[r.steerId]) {
          tracked.items[r.steerId] = {
            id: r.steerId,
            originalText: `mid-run-steer-${r.runSeq}`,
            cancelled: false,
            delivered: true,
          }
        }
      }
      emit("tool-midrun-steer", { slot: r.slot })
      return
    }

    if (r.op === "resumeWithLlmOutcome") {
      const tracked = state.sessions[r.slot]
      if (tracked && !tracked.items[r.seedInboxId]) {
        tracked.items[r.seedInboxId] = {
          id: r.seedInboxId,
          originalText: r.seedText,
          cancelled: false,
          delivered: false,
        }
        tracked.nextSeq += 1
      }
      assert(
        !r.claimedAfter,
        "session-execution.detailed.llm-outcome-releases-claim",
        JSON.stringify({ slot: r.slot, mode: r.mode, claimedAfter: r.claimedAfter }),
      )
      if (r.mode === "ok") {
        assert(r.ok, "session-execution.detailed.llm-ok-succeeds", JSON.stringify({ slot: r.slot }))
      } else if (r.mode === "retryableThenOk") {
        assert(r.ok, "session-execution.detailed.llm-retryable-recovers", JSON.stringify({ slot: r.slot }))
        assert(
          r.retryHookDelta >= 1,
          "session-execution.detailed.llm-retry-hook-invoked",
          JSON.stringify({ slot: r.slot, retryHookDelta: r.retryHookDelta }),
        )
      } else {
        assert(
          !r.ok,
          "session-execution.detailed.llm-terminal-error-fails",
          JSON.stringify({ slot: r.slot, mode: r.mode, ok: r.ok }),
        )
      }
      emit("llm-outcome", { slot: r.slot, mode: r.mode, ok: r.ok })
      return
    }

    if (r.op === "concurrentResumeWake") {
      assert(r.ok, "session-execution.detailed.concurrent-resume-wake-succeeds", JSON.stringify({ slot: r.slot }))
      assert(
        r.matchCount === 1,
        "session-execution.detailed.concurrent-resume-single-delivery",
        JSON.stringify({ slot: r.slot, seedInboxId: r.seedInboxId, matchCount: r.matchCount }),
      )
      assert(
        !r.claimedAfter,
        "session-execution.detailed.concurrent-resume-releases-claim",
        JSON.stringify({ slot: r.slot }),
      )
      const tracked = state.sessions[r.slot]
      if (tracked && !tracked.items[r.seedInboxId]) {
        tracked.items[r.seedInboxId] = {
          id: r.seedInboxId,
          originalText: r.seedText,
          cancelled: false,
          delivered: true,
        }
        tracked.nextSeq += 1
      }
      emit("concurrent-resume-wake", { slot: r.slot })
      return
    }

    if (r.op === "suspendAndRestart") {
      assert(
        r.claimedBeforeRestart,
        "session-execution.detailed.suspend-writes-claim",
        JSON.stringify({ slot: r.slot }),
      )
      assert(
        !r.claimedAfter,
        "session-execution.detailed.restart-recovery-releases-claim",
        JSON.stringify({ slot: r.slot }),
      )
      assert(
        r.restartNoticeCount >= 1,
        "session-execution.detailed.restart-recovery-records-notice",
        JSON.stringify({ slot: r.slot, restartNoticeCount: r.restartNoticeCount }),
      )
      const tracked = state.sessions[r.slot]
      if (tracked) {
        tracked.seenRestartNotice = true
        if (!tracked.items[r.seedInboxId]) {
          tracked.items[r.seedInboxId] = {
            id: r.seedInboxId,
            originalText: r.seedText,
            cancelled: false,
            delivered: true,
          }
          tracked.nextSeq += 1
        }
      }
      emit("suspend-and-restart", { slot: r.slot })
      return
    }

    if (r.op === "staleInboxMutationFails") {
      assert(
        r.cancelErrorTag === "Session.InboxConflictError",
        "session-execution.detailed.cancel-stale-rejected",
        JSON.stringify({ slot: r.slot, inboxId: r.inboxId, cancelErrorTag: r.cancelErrorTag }),
      )
      assert(
        r.steerErrorTag === "Session.InboxConflictError",
        "session-execution.detailed.steer-stale-rejected",
        JSON.stringify({ slot: r.slot, inboxId: r.inboxId, steerErrorTag: r.steerErrorTag }),
      )
      emit("stale-inbox-mutation-rejected", { slot: r.slot })
      return
    }

    if (r.op === "unknownSessionOps") {
      assert(
        r.resumeErrorTag === "Session.NotFoundError",
        "session-execution.detailed.resume-unknown-not-found",
        JSON.stringify({ resumeErrorTag: r.resumeErrorTag }),
      )
      assert(
        r.cancelErrorTag === "Session.NotFoundError",
        "session-execution.detailed.cancel-unknown-not-found",
        JSON.stringify({ cancelErrorTag: r.cancelErrorTag }),
      )
      assert(
        r.interruptResult === false,
        "session-execution.detailed.interrupt-unknown-noop",
        JSON.stringify({ interruptResult: r.interruptResult }),
      )
      emit("unknown-session-ops")
      return
    }

    // interruptIdle: under concurrency: 2, a concurrent resume might be active; either way it must not crash.
    emit("interrupt-idle", { slot: r.slot, interrupted: r.interrupted })
  },
  observe: (app) =>
    app.runSessionExecution(
      Effect.gen(function* () {
        const store = yield* SessionStore.Service
        const exec = yield* SessionExecution.Service
        const { db } = yield* Database.Service
        const activeSet = yield* exec.active
        const suspendedSet = new Set(yield* store.listSuspended())
        const sessions: Record<string, DetailedSeSessionSnap> = {}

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
          const restartNoticeCount = messages.filter(
            (m) => m.type === "synthetic" && m.metadata?.notice === "restart",
          ).length
          const assistantCount = messages.filter((m) => m.type === "assistant").length

          sessions[id] = {
            exists: info !== undefined,
            active: activeSet.has(id),
            claimed: suspendedSet.has(id),
            inboxRows,
            userMessages,
            restartNoticeCount,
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
      assert(actual !== undefined, "session-execution.detailed.snap-present", JSON.stringify({ id }))
      if (!actual) continue

      const inboxIds = actual.inboxRows.map((r) => r.id)
      const uniqueInboxIds = new Set(inboxIds)
      assert(
        uniqueInboxIds.size === inboxIds.length,
        "session-execution.detailed.no-duplicate-inbox-ids",
        JSON.stringify({ id, inboxIds }),
      )

      const userMsgIds = actual.userMessages.map((m) => m.id)
      const uniqueUserMsgIds = new Set(userMsgIds)
      assert(
        uniqueUserMsgIds.size === userMsgIds.length,
        "session-execution.detailed.no-duplicate-user-message-ids",
        JSON.stringify({ id, userMsgIds }),
      )

      for (const rowId of inboxIds) {
        assert(
          !uniqueUserMsgIds.has(rowId),
          "session-execution.detailed.inbox-disjoint-from-messages",
          JSON.stringify({ id, rowId }),
        )
      }

      if (!tracked) continue

      assert(actual.exists, "session-execution.detailed.created-session-exists", JSON.stringify({ id }))
      assert(!actual.active, "session-execution.detailed.idle-at-quiet", JSON.stringify({ id }))
      assert(!actual.claimed, "session-execution.detailed.claim-released-at-quiet", JSON.stringify({ id }))

      if (tracked.seenRestartNotice) {
        assert(
          actual.restartNoticeCount >= 1,
          "session-execution.detailed.restart-notice-persists",
          JSON.stringify({ id, restartNoticeCount: actual.restartNoticeCount }),
        )
      }

      const inboxById = new Map(actual.inboxRows.map((r) => [r.id, r]))
      const msgById = new Map(actual.userMessages.map((m) => [m.id, m]))

      for (const item of Object.values(tracked.items)) {
        if (item.cancelled) {
          assert(
            !inboxById.has(item.id),
            "session-execution.detailed.cancelled-absent-from-inbox",
            JSON.stringify({ id, itemId: item.id }),
          )
          assert(
            !msgById.has(item.id),
            "session-execution.detailed.cancelled-absent-from-messages",
            JSON.stringify({ id, itemId: item.id }),
          )
          continue
        }

        const inInbox = inboxById.has(item.id)
        const msg = msgById.get(item.id)
        const inMessages = msg !== undefined

        // Every admitted, non-cancelled item must be in exactly one of inbox or messages (never lost, never both).
        assert(
          inInbox !== inMessages,
          "session-execution.detailed.admitted-item-present-once",
          JSON.stringify({ id, itemId: item.id, inInbox, inMessages }),
        )

        if (item.delivered) {
          assert(
            inMessages && !inInbox,
            "session-execution.detailed.delivered-remains-delivered",
            JSON.stringify({ id, itemId: item.id, inInbox, inMessages }),
          )
        }

        if (msg) {
          assert(
            msg.text === item.originalText,
            "session-execution.detailed.delivered-preserves-first-text",
            JSON.stringify({ id, itemId: item.id, expected: item.originalText, actual: msg.text }),
          )
        }
      }
    }
  },
}
