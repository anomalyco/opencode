import { assert, choice, host, test, type Choice, type HostCtx } from "@anomaly/tear/mbt"
import { Database } from "@opencode/core/database/database"
import { Session } from "@opencode/core/session"
import { SessionExecution } from "@opencode/core/session/execution"
import { SessionRestart } from "@opencode/core/session/execution/restart"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionInboxTable } from "@opencode/core/session/sql"
import { SessionStore } from "@opencode/core/session/store"
import { eq } from "drizzle-orm"
import { Deferred, Duration, Effect } from "effect"
import type { CoreApp } from "./harness"
import simple, {
  getSeLlm,
  isSessionExecutionAction,
  openSessionExecutionApp,
  SE_SLOTS,
  seSessionId,
  seUnknownId,
  sessionExecutionAct,
  sessionExecutionCheck,
  sessionExecutionChoices,
  sessionExecutionObserve,
  sessionExecutionReply,
  sessionExecutionState,
  type SeSlot,
  type SessionExecutionAction,
  type SessionExecutionServices,
  type SessionExecutionSnap,
  type SessionExecutionState,
} from "./session-execution.simple.tear"
import { shErrorTag } from "./session-history.simple.tear"

type LlmMode = "ok" | "retryableThenOk" | "authError" | "nonRetryableError"

type DetailedAction =
  | SessionExecutionAction
  | { readonly op: "se:crossReuse"; readonly from: SeSlot; readonly to: SeSlot; readonly inboxId: string }
  | { readonly op: "se:steerQueue"; readonly slot: SeSlot }
  | { readonly op: "se:toolSteer"; readonly slot: SeSlot }
  | { readonly op: "se:llmOutcome"; readonly slot: SeSlot; readonly mode: LlmMode }
  | { readonly op: "se:concResume"; readonly slot: SeSlot }
  | { readonly op: "se:suspendRestart"; readonly slot: SeSlot }
  | { readonly op: "se:staleInbox"; readonly slot: SeSlot; readonly inboxId: string }
  | { readonly op: "se:unknownOps" }

interface DetailedState extends SessionExecutionState {
  restartedSlots: Partial<Record<SeSlot, true>>
}

const detailedHost = host<CoreApp<SessionExecutionServices>, DetailedAction, unknown, SessionExecutionSnap>({
  open: (_ctx: HostCtx) => openSessionExecutionApp("session-execution-det"),
  close: (app) => app.close(),
  observe: (app) => sessionExecutionObserve(app),
  act: async (app, action) => {
    if (isSessionExecutionAction(action)) return sessionExecutionAct(app, action)
    const llm = getSeLlm(app)

    if (action.op === "se:crossReuse") {
      return app.run(
        Session.Service.use((s) =>
          Effect.result(
            s.prompt({
              sessionID: seSessionId(action.to),
              id: SessionMessage.ID.make(action.inboxId),
              text: "cross-session-collision",
              delivery: "steer",
              resume: false,
            }),
          ).pipe(
            Effect.map((res) => ({
              op: action.op,
              from: action.from,
              to: action.to,
              inboxId: action.inboxId,
              ok: res._tag === "Success",
              errorTag: res._tag === "Failure" ? shErrorTag(res.failure) : null,
            })),
          ),
        ),
      )
    }

    if (action.op === "se:steerQueue") {
      const sessionID = seSessionId(action.slot)
      const q1 = SessionMessage.ID.make(app.nextId(`msg_sq_${action.slot}_q1`))
      const q2 = SessionMessage.ID.make(app.nextId(`msg_sq_${action.slot}_q2`))
      const s1 = SessionMessage.ID.make(app.nextId(`msg_sq_${action.slot}_s1`))
      return llm.withLock(async () => {
        llm.setOutcome("ok")
        return app.run(
          Effect.gen(function* () {
            const s = yield* Session.Service
            const exec = yield* SessionExecution.Service
            const store = yield* SessionStore.Service
            yield* s.prompt({ sessionID, id: q1, text: `q1-${q1}`, delivery: "queue", resume: false })
            yield* s.prompt({ sessionID, id: q2, text: `q2-${q2}`, delivery: "queue", resume: false })
            yield* s.prompt({ sessionID, id: s1, text: `s1-${s1}`, delivery: "steer", resume: false })
            const res = yield* Effect.result(s.resume(sessionID))
            yield* exec.awaitIdle(sessionID)
            const msgs = yield* store.messages({ sessionID, order: "asc" })
            const ids = new Set<string>([q1, q2, s1])
            const order = msgs
              .filter((m): m is SessionMessage.User => m.type === "user" && ids.has(m.id))
              .map((m) => m.id)
            return { op: action.op, slot: action.slot, q1, q2, s1, ok: res._tag === "Success", order }
          }),
        )
      })
    }

    if (action.op === "se:toolSteer") {
      const sessionID = seSessionId(action.slot)
      const promptId = SessionMessage.ID.make(app.nextId(`msg_ts_${action.slot}_p`))
      const steerId = SessionMessage.ID.make(app.nextId(`msg_ts_${action.slot}_s`))
      return llm.withLock(async () => {
        const beforeCalls = llm.toolCalls
        llm.setOutcome("toolThenText")
        llm.midRunSteer = { sessionID, id: steerId, text: `mid-steer-${steerId}` }
        llm.midRunSteerAdmitted = false
        try {
          return await app.run(
            Effect.gen(function* () {
              const s = yield* Session.Service
              const exec = yield* SessionExecution.Service
              const store = yield* SessionStore.Service
              const { db } = yield* Database.Service
              yield* s.prompt({ sessionID, id: promptId, text: `tool-${promptId}`, delivery: "steer", resume: false })
              const res = yield* Effect.result(s.resume(sessionID))
              yield* exec.awaitIdle(sessionID)
              const msgs = yield* store.messages({ sessionID, order: "asc" })
              const userIds = new Set(msgs.filter((m) => m.type === "user").map((m) => m.id))
              const inbox = yield* db
                .select({ id: SessionInboxTable.id })
                .from(SessionInboxTable)
                .where(eq(SessionInboxTable.session_id, sessionID))
                .all()
                .pipe(Effect.orDie)
              return {
                op: action.op,
                slot: action.slot,
                promptId,
                steerId,
                ok: res._tag === "Success",
                toolDelta: llm.toolCalls - beforeCalls,
                steerAdmitted: llm.midRunSteerAdmitted,
                promptDelivered: userIds.has(promptId),
                steerDelivered: userIds.has(steerId),
                inboxAfter: inbox.length,
              }
            }),
          )
        } finally {
          llm.midRunSteer = undefined
          llm.midRunSteerAdmitted = false
          llm.setOutcome("ok")
        }
      })
    }

    if (action.op === "se:llmOutcome") {
      const sessionID = seSessionId(action.slot)
      const seedId = SessionMessage.ID.make(app.nextId(`msg_llm_${action.slot}`))
      return llm.withLock(async () => {
        const beforeRetry = llm.retryHooks
        llm.setOutcome(action.mode)
        try {
          return await app.run(
            Effect.gen(function* () {
              const s = yield* Session.Service
              const exec = yield* SessionExecution.Service
              const store = yield* SessionStore.Service
              yield* s.prompt({
                sessionID,
                id: seedId,
                text: `llm-${action.mode}-${seedId}`,
                delivery: "steer",
                resume: false,
              })
              const res = yield* Effect.result(s.resume(sessionID))
              yield* exec.awaitIdle(sessionID)
              const suspended = yield* store.listSuspended()
              return {
                op: action.op,
                slot: action.slot,
                mode: action.mode,
                ok: res._tag === "Success",
                retryDelta: llm.retryHooks - beforeRetry,
                claimedAfter: suspended.includes(sessionID),
              }
            }),
          )
        } finally {
          llm.setOutcome("ok")
        }
      })
    }

    if (action.op === "se:concResume") {
      const sessionID = seSessionId(action.slot)
      const seedId = SessionMessage.ID.make(app.nextId(`msg_cr_${action.slot}`))
      return llm.withLock(async () => {
        llm.setOutcome("ok")
        return app.run(
          Effect.gen(function* () {
            const s = yield* Session.Service
            const exec = yield* SessionExecution.Service
            const store = yield* SessionStore.Service
            yield* s.prompt({ sessionID, id: seedId, text: `conc-${seedId}`, delivery: "steer", resume: false })
            const res = yield* Effect.result(
              Effect.all([s.resume(sessionID), exec.wake(sessionID), s.resume(sessionID)], {
                concurrency: "unbounded",
              }),
            )
            yield* exec.awaitIdle(sessionID)
            const msgs = yield* store.messages({ sessionID, order: "asc" })
            const suspended = yield* store.listSuspended()
            return {
              op: action.op,
              slot: action.slot,
              seedId,
              ok: res._tag === "Success",
              matchCount: msgs.filter((m) => m.id === seedId).length,
              claimedAfter: suspended.includes(sessionID),
            }
          }),
        )
      })
    }

    if (action.op === "se:suspendRestart") {
      const sessionID = seSessionId(action.slot)
      const seedId = SessionMessage.ID.make(app.nextId(`msg_sr_${action.slot}`))
      return llm.withLock(async () => {
        const claimedBefore = await app.run(
          Effect.gen(function* () {
            const s = yield* Session.Service
            const exec = yield* SessionExecution.Service
            const store = yield* SessionStore.Service
            yield* s.prompt({ sessionID, id: seedId, text: `suspend-${seedId}`, delivery: "steer", resume: false })
            llm.setOutcome("hang")
            const entered = Deferred.makeUnsafe<void>()
            llm.hangEntered = entered
            yield* exec.wake(sessionID)
            yield* Deferred.await(entered).pipe(Effect.timeoutOption(Duration.seconds(5)))
            llm.hangEntered = undefined
            return (yield* store.listSuspended()).includes(sessionID)
          }),
        )
        await app.restart()
        llm.setOutcome("ok")
        const after = await app.run(
          Effect.gen(function* () {
            const restart = yield* SessionRestart.Service
            const exec = yield* SessionExecution.Service
            const store = yield* SessionStore.Service
            yield* restart.resumeSuspendedSessions
            for (let i = 0; i < 100; i += 1) {
              if (yield* exec.isActive(sessionID)) break
              if (!(yield* store.listSuspended()).includes(sessionID)) break
              yield* Effect.sleep(Duration.millis(5))
            }
            yield* exec.awaitIdle(sessionID)
            const suspended = yield* store.listSuspended()
            const msgs = yield* store.messages({ sessionID, order: "asc" })
            return {
              claimedAfter: suspended.includes(sessionID),
              restartNotices: msgs.filter((m) => m.type === "synthetic" && m.metadata?.notice === "restart").length,
            }
          }),
        )
        return { op: action.op, slot: action.slot, gen: app.generation, claimedBefore, ...after }
      })
    }

    if (action.op === "se:staleInbox") {
      const sessionID = seSessionId(action.slot)
      const inboxID = SessionMessage.ID.make(action.inboxId)
      return app.run(
        Session.Service.use((s) =>
          Effect.gen(function* () {
            const c = yield* Effect.result(s.cancelInbox({ sessionID, inboxID }))
            const st = yield* Effect.result(s.steerInbox({ sessionID, inboxID }))
            return {
              op: action.op,
              slot: action.slot,
              inboxId: action.inboxId,
              cancelTag: c._tag === "Failure" ? shErrorTag(c.failure) : null,
              steerTag: st._tag === "Failure" ? shErrorTag(st.failure) : null,
            }
          }),
        ),
      )
    }

    const unknownID = seUnknownId()
    const bogusInbox = SessionMessage.ID.make(app.nextId("msg_unknown"))
    return app.run(
      Session.Service.use((s) =>
        Effect.gen(function* () {
          const r = yield* Effect.result(s.resume(unknownID))
          const c = yield* Effect.result(s.cancelInbox({ sessionID: unknownID, inboxID: bogusInbox }))
          const intr = yield* s.interrupt(unknownID)
          return {
            op: action.op,
            resumeTag: r._tag === "Failure" ? shErrorTag(r.failure) : null,
            cancelTag: c._tag === "Failure" ? shErrorTag(c.failure) : null,
            interrupted: intr,
          }
        }),
      ),
    )
  },
})

export default test({
  ...simple,
  id: "session-execution-detailed",
  maxSteps: 28,
  concurrency: 2,
  hosts: { app: detailedHost },
  state: (): DetailedState => ({ ...sessionExecutionState(), restartedSlots: {} }),
  choices: (w): Choice<DetailedAction>[] => {
    const out: Choice<DetailedAction>[] = [
      ...sessionExecutionChoices(w.state, w.snapshots.app, w.step),
      choice({ op: "se:unknownOps" }, 1),
    ]
    for (const slot of SE_SLOTS) {
      const s = w.snapshots.app.seSessions[seSessionId(slot)]
      if (!s?.exists) continue
      const other: SeSlot = slot === 0 ? 1 : 0
      const otherSnap = w.snapshots.app.seSessions[seSessionId(other)]
      const sampleId = s.inboxRows[0]?.id ?? s.userMessages[0]?.id
      if (otherSnap?.exists && sampleId)
        out.push(choice({ op: "se:crossReuse", from: slot, to: other, inboxId: sampleId }, 2))
      const staleId = s.userMessages[0]?.id
      if (staleId) out.push(choice({ op: "se:staleInbox", slot, inboxId: staleId }, 2))
      out.push(
        choice({ op: "se:steerQueue", slot }, 3),
        choice({ op: "se:toolSteer", slot }, 3),
        choice({ op: "se:llmOutcome", slot, mode: "ok" }, 2),
        choice({ op: "se:llmOutcome", slot, mode: "retryableThenOk" }, 2),
        choice({ op: "se:llmOutcome", slot, mode: "authError" }, 2),
        choice({ op: "se:llmOutcome", slot, mode: "nonRetryableError" }, 2),
        choice({ op: "se:concResume", slot }, 3),
        choice({ op: "se:suspendRestart", slot }, 2),
      )
    }
    return out
  },
  act: (w, a) => {
    w.hosts.app.send(a)
  },
  reply: (w, sent, raw) => {
    if (isSessionExecutionAction(sent.action)) {
      sessionExecutionReply(w.state, raw)
      return
    }
    const r = raw as Record<string, unknown>
    if (r.op === "se:crossReuse") {
      assert(
        r.ok === false && r.errorTag === "Session.PromptConflictError",
        "se.det.cross-session-conflict",
        JSON.stringify(r),
      )
      return
    }
    if (r.op === "se:steerQueue") {
      const order = r.order as string[]
      assert(r.ok === true, "se.det.steer-queue-ok", JSON.stringify(r))
      assert(
        order.length === 3 && order[0] === r.s1 && order[1] === r.q1 && order[2] === r.q2,
        "se.det.steer-before-fifo-queue",
        JSON.stringify(r),
      )
      return
    }
    if (r.op === "se:toolSteer") {
      assert(r.ok === true && (r.toolDelta as number) >= 1, "se.det.tool-executed", JSON.stringify(r))
      assert(
        r.steerAdmitted === true && r.promptDelivered === true && r.steerDelivered === true,
        "se.det.midrun-steer-delivered",
        JSON.stringify(r),
      )
      return
    }
    if (r.op === "se:llmOutcome") {
      assert(r.claimedAfter === false, "se.det.llm-releases-claim", JSON.stringify(r))
      if (r.mode === "ok") {
        assert(r.ok === true, "se.det.llm-ok", JSON.stringify(r))
        return
      }
      if (r.mode === "retryableThenOk") {
        assert(r.ok === true && (r.retryDelta as number) >= 1, "se.det.llm-retry-recovers", JSON.stringify(r))
        return
      }
      assert(r.ok === false, "se.det.llm-terminal-fails", JSON.stringify(r))
      return
    }
    if (r.op === "se:concResume") {
      assert(
        r.ok === true && r.matchCount === 1 && r.claimedAfter === false,
        "se.det.concurrent-resume-coalesced",
        JSON.stringify(r),
      )
      return
    }
    if (r.op === "se:suspendRestart") {
      assert(
        r.claimedBefore === true && r.claimedAfter === false && (r.restartNotices as number) >= 1,
        "se.det.suspend-restart-recovery",
        JSON.stringify(r),
      )
      sessionExecutionReply(w.state, { op: "core:restart", gen: r.gen })
      w.state.restartedSlots[r.slot as SeSlot] = true
      return
    }
    if (r.op === "se:staleInbox") {
      assert(
        r.cancelTag === "Session.InboxConflictError" && r.steerTag === "Session.InboxConflictError",
        "se.det.stale-inbox-rejected",
        JSON.stringify(r),
      )
      return
    }
    if (r.op === "se:unknownOps") {
      assert(
        r.resumeTag === "Session.NotFoundError" && r.cancelTag === "Session.NotFoundError" && r.interrupted === false,
        "se.det.unknown-session-ops",
        JSON.stringify(r),
      )
    }
  },
  check: (w) => {
    sessionExecutionCheck(w.state, w.snapshots.app)
    for (const slot of SE_SLOTS) {
      if (!w.state.restartedSlots[slot]) continue
      const s = w.snapshots.app.seSessions[seSessionId(slot)]
      assert(
        (s?.restartNotices ?? 0) >= 1,
        "se.det.restart-notice-persists",
        JSON.stringify({ slot, notices: s?.restartNotices }),
      )
    }
  },
})
