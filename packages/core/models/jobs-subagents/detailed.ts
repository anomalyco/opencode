import { assert, choice, type Choice } from "@anomaly/tear/mbt"
import { Database } from "@opencode/core/database/database"
import { Job } from "@opencode/core/job"
import { JobTable } from "@opencode/core/job/sql"
import { Session } from "@opencode/core/session"
import { SessionExecution } from "@opencode/core/session/execution"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionSchema } from "@opencode/core/session/schema"
import { SessionInboxTable } from "@opencode/core/session/sql"
import { SessionStopTree } from "@opencode/core/session/stop-tree"
import { SessionStore } from "@opencode/core/session/store"
import { SubagentJob } from "@opencode/core/session/subagent-job"
import { asc, eq, like, or } from "drizzle-orm"
import { Duration, Effect } from "effect"
import type { ModelSlice } from "../compose"
import { eventBusSimpleSlice } from "../event-bus/simple"
import { sessionExecutionSimpleSlice } from "../session-execution/simple"
import { sessionHistorySimpleSlice } from "../session-history/simple"
import {
  JS_ALL_SESSION_IDS,
  JS_CHILD_0_ID,
  JS_CHILD_1_ID,
  JS_GRANDCHILD_0_ID,
  JS_JOB_SLOTS,
  JS_PARENT_ID,
  jsJobId,
  jsNotifId,
  type JobsSubagentsApp,
  type JsJobSlot,
} from "./app"

export type SubagentOutcomeMode = "ok" | "error" | "cancel"

export type JobsSubagentsDetailedAction =
  | { readonly op: "ensureTree" }
  | { readonly op: "createJob"; readonly slot: JsJobSlot; readonly seq: number }
  | { readonly op: "idempotentStartJob"; readonly slot: JsJobSlot; readonly seq: number }
  | { readonly op: "updateProgress"; readonly slot: JsJobSlot; readonly step: number }
  | { readonly op: "completeJob"; readonly slot: JsJobSlot }
  | { readonly op: "failJob"; readonly slot: JsJobSlot }
  | { readonly op: "cancelJob"; readonly slot: JsJobSlot; readonly quiet: boolean }
  | { readonly op: "concurrentCompleteVsCancel"; readonly slot: JsJobSlot }
  | {
      readonly op: "runSubagentOutcome"
      readonly child: 0 | 1
      readonly mode: SubagentOutcomeMode
      readonly seq: number
    }
  | { readonly op: "heldSubagentBlockingInbox"; readonly seq: number }
  | { readonly op: "parentStagedRevert"; readonly seq: number }
  | { readonly op: "multiLevelStopTree"; readonly seq: number }
  | { readonly op: "suspendSubagentAndRestart"; readonly seq: number }

interface TrackedDetailedJob {
  readonly id: string
  readonly notificationID: string
  readonly ownerID: string
  status: Job.Status
  terminalOutput: string | null
  terminalError: string | null
}

export interface JobsSubagentsDetailedState {
  treeReady: boolean
  seq: number
  jobs: Partial<Record<JsJobSlot, TrackedDetailedJob>>
  deliveredSubagentNotifIds: string[]
  justRestarted: boolean
}

export interface DetailedJobRowSnap {
  readonly id: string
  readonly notificationID: string
  readonly sessionID: string
  readonly childSessionID: string | null
  readonly kind: string
  readonly status: Job.Status
}

export interface DetailedLiveJobSnap {
  readonly id: string
  readonly notificationID: string | null
  readonly status: Job.Status
  readonly progress: number | null
  readonly output: string | null
  readonly error: string | null
}

export interface DetailedListedJobSnap {
  readonly id: string
  readonly sessionID: string
  readonly kind: string
  readonly status: Job.Status
  readonly progress: number | null
}

export interface DetailedSessionSnap {
  readonly id: string
  readonly exists: boolean
  readonly active: boolean
  readonly claimed: boolean
  readonly reverted: boolean
  readonly inboxIds: string[]
  readonly messageIds: string[]
}

export interface JobsSubagentsDetailedSnap {
  readonly tableRows: DetailedJobRowSnap[]
  readonly liveJobs: Record<string, DetailedLiveJobSnap>
  readonly listedJobs: DetailedListedJobSnap[]
  readonly sessions: Record<string, DetailedSessionSnap>
}

type DetailedReply =
  | { readonly op: "ensureTree"; readonly ok: boolean }
  | {
      readonly op: "createJob"
      readonly slot: JsJobSlot
      readonly id: string
      readonly notificationID: string
      readonly ownerID: string
      readonly status: Job.Status
    }
  | {
      readonly op: "idempotentStartJob"
      readonly slot: JsJobSlot
      readonly expectedNotifID: string | null
      readonly returnedNotifID: string | null
      readonly returnedStatus: Job.Status
      readonly tableCountForId: number
    }
  | {
      readonly op: "updateProgress"
      readonly slot: JsJobSlot
      readonly updated: boolean
      readonly progress: number | null
      readonly listedProgress: number | null
      readonly statusAfter: Job.Status | null
    }
  | {
      readonly op: "completeJob"
      readonly slot: JsJobSlot
      readonly status: Job.Status | null
      readonly output: string | null
    }
  | {
      readonly op: "failJob"
      readonly slot: JsJobSlot
      readonly status: Job.Status | null
      readonly error: string | null
    }
  | {
      readonly op: "cancelJob"
      readonly slot: JsJobSlot
      readonly quiet: boolean
      readonly status: Job.Status | null
      readonly output: string | null
      readonly error: string | null
      readonly tableRowExists: boolean
    }
  | {
      readonly op: "concurrentCompleteVsCancel"
      readonly slot: JsJobSlot
      readonly finalLiveStatus: Job.Status | null
      readonly finalTableStatus: Job.Status | null
    }
  | {
      readonly op: "runSubagentOutcome"
      readonly child: 0 | 1
      readonly mode: SubagentOutcomeMode
      readonly notificationID: string
      readonly parentHasReport: boolean
      readonly jobRowRemaining: boolean
    }
  | {
      readonly op: "heldSubagentBlockingInbox"
      readonly notificationID: string
      readonly heldWhileBlocked: boolean
      readonly afterSeqSet: boolean
      readonly parentSawReportWhileBlocked: boolean
      readonly deliveredAfterUnblock: boolean
      readonly jobRowRemainingAfterUnblock: boolean
    }
  | {
      readonly op: "parentStagedRevert"
      readonly notificationID: string
      readonly revertedDuringDelivery: boolean
      readonly parentActiveDuringRevert: boolean
      readonly reportInInboxDuringRevert: boolean
      readonly wakeOnRestartDuringRevert: boolean | null
      readonly jobRowRemainingDuringRevert: boolean
      readonly reportProcessedAfterClear: boolean
      readonly revertedAfterClear: boolean
    }
  | {
      readonly op: "multiLevelStopTree"
      readonly remainingActive: number
      readonly remainingInbox: number
      readonly remainingRunningJobs: number
      readonly remainingTableRows: number
    }
  | {
      readonly op: "suspendSubagentAndRestart"
      readonly notificationID: string
      readonly jobWasRunningBeforeRestart: boolean
      readonly claimedBeforeRestart: boolean
      readonly parentHasReportAfterRestart: boolean
      readonly jobRowRemainingAfterRestart: boolean
      readonly restarted: true
    }

function ownerForDetailedSlot(_slot: JsJobSlot): SessionSchema.ID {
  return JS_PARENT_ID
}

function childId(child: 0 | 1): SessionSchema.ID {
  return child === 0 ? JS_CHILD_0_ID : JS_CHILD_1_ID
}

export const jobsSubagentsDetailedSlice: ModelSlice<
  JobsSubagentsApp,
  JobsSubagentsDetailedAction,
  JobsSubagentsDetailedState,
  JobsSubagentsDetailedSnap,
  "detailed"
> = {
  name: "jobs-subagents",
  tier: "detailed",
  deps: [eventBusSimpleSlice, sessionHistorySimpleSlice, sessionExecutionSimpleSlice],
  state: () => ({
    treeReady: false,
    seq: 1,
    jobs: {},
    deliveredSubagentNotifIds: [],
    justRestarted: false,
  }),
  choices: ({ state }) => {
    const out: Choice<JobsSubagentsDetailedAction>[] = []
    if (!state.treeReady) {
      out.push(choice({ op: "ensureTree" }, 10))
      return out
    }

    for (const slot of JS_JOB_SLOTS) {
      const tracked = state.jobs[slot]
      if (!tracked) {
        out.push(choice({ op: "createJob", slot, seq: state.seq }, 4))
        continue
      }
      if (tracked.status === "running") {
        out.push(choice({ op: "idempotentStartJob", slot, seq: state.seq }, 2))
        out.push(choice({ op: "updateProgress", slot, step: state.seq }, 3))
        out.push(choice({ op: "completeJob", slot }, 3))
        out.push(choice({ op: "failJob", slot }, 2))
        out.push(choice({ op: "cancelJob", slot, quiet: false }, 2))
        out.push(choice({ op: "cancelJob", slot, quiet: true }, 2))
        out.push(choice({ op: "concurrentCompleteVsCancel", slot }, 3))
      } else {
        out.push(choice({ op: "updateProgress", slot, step: state.seq }, 1))
        out.push(choice({ op: "cancelJob", slot, quiet: false }, 2))
      }
    }

    out.push(choice({ op: "runSubagentOutcome", child: 0, mode: "ok", seq: state.seq }, 3))
    out.push(choice({ op: "runSubagentOutcome", child: 1, mode: "error", seq: state.seq }, 2))
    out.push(choice({ op: "runSubagentOutcome", child: 1, mode: "cancel", seq: state.seq }, 2))
    out.push(choice({ op: "heldSubagentBlockingInbox", seq: state.seq }, 4))
    out.push(choice({ op: "parentStagedRevert", seq: state.seq }, 4))
    out.push(choice({ op: "multiLevelStopTree", seq: state.seq }, 3))
    out.push(choice({ op: "suspendSubagentAndRestart", seq: state.seq }, 3))
    return out
  },
  act: async (app, action): Promise<DetailedReply> => {
    if (action.op === "ensureTree") {
      const ref = app.jsRef("js-dir-0")
      await app.runJobsSubagents(
        Effect.gen(function* () {
          const sessions = yield* Session.Service
          const store = yield* SessionStore.Service
          if (!(yield* store.get(JS_PARENT_ID))) {
            yield* sessions.create({ id: JS_PARENT_ID, location: ref, title: "js-parent-0" })
          }
          if (!(yield* store.get(JS_CHILD_0_ID))) {
            yield* sessions.create({
              id: JS_CHILD_0_ID,
              parentID: JS_PARENT_ID,
              title: "js-child-0",
            })
          }
          if (!(yield* store.get(JS_CHILD_1_ID))) {
            yield* sessions.create({
              id: JS_CHILD_1_ID,
              parentID: JS_PARENT_ID,
              title: "js-child-1",
            })
          }
          if (!(yield* store.get(JS_GRANDCHILD_0_ID))) {
            yield* sessions.create({
              id: JS_GRANDCHILD_0_ID,
              parentID: JS_CHILD_0_ID,
              title: "js-grandchild-0",
            })
          }
        }),
      )
      return { op: "ensureTree", ok: true }
    }

    if (action.op === "createJob") {
      const id = jsJobId(action.slot)
      const ownerID = ownerForDetailedSlot(action.slot)
      const nonce = app.nextNonce()
      const notificationID = jsNotifId(`djob_${action.slot}_${action.seq}_${nonce}`)
      const info = await app.createControlledJob({
        id,
        sessionID: ownerID,
        notificationID,
        title: `js-djob-${action.slot}-${action.seq}`,
      })
      return {
        op: "createJob",
        slot: action.slot,
        id,
        notificationID: info.notificationID ?? notificationID,
        ownerID,
        status: info.status,
      }
    }

    if (action.op === "idempotentStartJob") {
      const id = jsJobId(action.slot)
      const ownerID = ownerForDetailedSlot(action.slot)
      const nonce = app.nextNonce()
      const duplicateNotif = jsNotifId(`djob_dup_${action.slot}_${action.seq}_${nonce}`)
      return app.runJobsSubagents(
        Effect.gen(function* () {
          const jobs = yield* Job.Service
          const db = (yield* Database.Service).db
          const before = yield* jobs.get(id)
          if (before?.status !== "running") {
            return {
              op: "idempotentStartJob" as const,
              slot: action.slot,
              expectedNotifID: null,
              returnedNotifID: before?.notificationID ?? null,
              returnedStatus: before?.status ?? ("cancelled" as const),
              tableCountForId: 0,
            }
          }
          const restarted = yield* jobs.start({
            id,
            type: "image",
            title: `js-dup-${action.slot}-${action.seq}`,
            notificationID: duplicateNotif,
            background: true,
            recovery: {
              kind: "image",
              sessionID: ownerID,
              path: `/tmp/${id}-dup.png`,
              model: "js-test-image",
            },
            run: Effect.never,
          })
          const rows = yield* db
            .select({ id: JobTable.id })
            .from(JobTable)
            .where(eq(JobTable.id, id))
            .all()
            .pipe(Effect.orDie)
          return {
            op: "idempotentStartJob" as const,
            slot: action.slot,
            expectedNotifID: before?.status === "running" ? (before.notificationID ?? null) : null,
            returnedNotifID: restarted.notificationID ?? null,
            returnedStatus: restarted.status,
            tableCountForId: rows.length,
          }
        }),
      )
    }

    if (action.op === "updateProgress") {
      const id = jsJobId(action.slot)
      const progressValue = (action.step % 9) + 1
      return app.runJobsSubagents(
        Effect.gen(function* () {
          const jobs = yield* Job.Service
          const updated = yield* jobs.progress(id, {
            progress: progressValue,
            total: 10,
            phase: "working",
            message: `step-${action.step}`,
          })
          const listed = yield* jobs.backgroundJobs
          const item = listed.find((entry) => entry.id === id)
          const after = yield* jobs.get(id)
          return {
            op: "updateProgress" as const,
            slot: action.slot,
            updated: updated !== undefined,
            progress: updated?.progress?.progress ?? null,
            listedProgress: item?.progress?.progress ?? null,
            statusAfter: after?.status ?? null,
          }
        }),
      )
    }

    if (action.op === "completeJob") {
      const id = jsJobId(action.slot)
      await app.resolveControlledJob(id, `js-doutput-${action.slot}`)
      const info = await app.runJobsSubagents(Job.Service.use((jobs) => jobs.get(id)))
      return {
        op: "completeJob",
        slot: action.slot,
        status: info?.status ?? null,
        output: info?.output ?? null,
      }
    }

    if (action.op === "failJob") {
      const id = jsJobId(action.slot)
      await app.failControlledJob(id, `js-derror-${action.slot}`)
      const info = await app.runJobsSubagents(Job.Service.use((jobs) => jobs.get(id)))
      return {
        op: "failJob",
        slot: action.slot,
        status: info?.status ?? null,
        error: info?.error ?? null,
      }
    }

    if (action.op === "cancelJob") {
      const id = jsJobId(action.slot)
      return app.runJobsSubagents(
        Effect.gen(function* () {
          const jobs = yield* Job.Service
          const db = (yield* Database.Service).db
          const info = yield* jobs.cancel(id, action.quiet ? { quiet: true } : undefined)
          const rows = yield* db
            .select({ id: JobTable.id })
            .from(JobTable)
            .where(eq(JobTable.id, id))
            .all()
            .pipe(Effect.orDie)
          return {
            op: "cancelJob" as const,
            slot: action.slot,
            quiet: action.quiet,
            status: info?.status ?? null,
            output: info?.output ?? null,
            error: info?.error ?? null,
            tableRowExists: rows.length > 0,
          }
        }),
      )
    }

    if (action.op === "concurrentCompleteVsCancel") {
      const id = jsJobId(action.slot)
      await Promise.all([
        app.resolveControlledJob(id, `js-race-output-${action.slot}`),
        app.runJobsSubagents(Job.Service.use((jobs) => jobs.cancel(id))),
      ])
      return app.runJobsSubagents(
        Effect.gen(function* () {
          const jobs = yield* Job.Service
          const db = (yield* Database.Service).db
          const live = yield* jobs.get(id)
          const row = yield* db
            .select({ status: JobTable.status })
            .from(JobTable)
            .where(eq(JobTable.id, id))
            .get()
            .pipe(Effect.orDie)
          return {
            op: "concurrentCompleteVsCancel" as const,
            slot: action.slot,
            finalLiveStatus: live?.status ?? null,
            finalTableStatus: row?.status ?? null,
          }
        }),
      )
    }

    if (action.op === "runSubagentOutcome") {
      const targetChild = childId(action.child)
      return app.withLlmLock(async () => {
        const nonce = app.nextNonce()
        const promptID = jsNotifId(`dsub_p_${action.child}_${action.seq}_${nonce}`)
        const notificationID = jsNotifId(`dsub_n_${action.child}_${action.seq}_${nonce}`)
        const promptText = `js-dsub-${action.mode}-${action.seq}-${nonce}`
        if (action.mode === "cancel") {
          app.setHangPromptMarker(promptText)
        } else if (action.mode === "error") {
          app.setErrorPromptMarker(promptText)
        }

        const result = await app.runJobsSubagents(
          Effect.gen(function* () {
            const sessions = yield* Session.Service
            const jobs = yield* Job.Service
            const exec = yield* SessionExecution.Service
            const store = yield* SessionStore.Service
            const db = (yield* Database.Service).db

            yield* sessions.prompt({
              sessionID: targetChild,
              id: promptID,
              text: promptText,
              delivery: "steer",
              resume: false,
            })

            yield* SubagentJob.start(
              jobs,
              exec,
              {
                kind: "subagent",
                parentSessionID: JS_PARENT_ID,
                childSessionID: targetChild,
                agent: "build",
                description: promptText,
              },
              { notificationID },
            )

            if (action.mode === "cancel") {
              for (let i = 0; i < 60; i += 1) {
                if (yield* exec.isActive(targetChild)) break
                yield* Effect.sleep(Duration.millis(5))
              }
              app.setHangPromptMarker(undefined)
              yield* jobs.cancel(targetChild)
            } else if (action.mode === "error") {
              yield* exec.awaitIdle(targetChild)
              app.setErrorPromptMarker(undefined)
            }

            yield* jobs.wait({ id: targetChild, timeout: 5_000 })
            yield* exec.awaitIdle(targetChild)
            yield* exec.awaitIdle(JS_PARENT_ID)

            const inboxRows = yield* db
              .select({ id: SessionInboxTable.id })
              .from(SessionInboxTable)
              .where(eq(SessionInboxTable.session_id, JS_PARENT_ID))
              .all()
              .pipe(Effect.orDie)
            const msgs = yield* store
              .messages({ sessionID: JS_PARENT_ID })
              .pipe(Effect.orElseSucceed(() => [] as SessionMessage.Info[]))
            const jobRow = yield* db
              .select({ notification_id: JobTable.notification_id })
              .from(JobTable)
              .where(eq(JobTable.notification_id, notificationID))
              .get()
              .pipe(Effect.orDie)

            const parentHasReport =
              inboxRows.some((r) => r.id === notificationID) || msgs.some((m) => m.id === notificationID)

            return {
              op: "runSubagentOutcome" as const,
              child: action.child,
              mode: action.mode,
              notificationID,
              parentHasReport,
              jobRowRemaining: jobRow !== undefined,
            }
          }),
        )
        app.setHangPromptMarker(undefined)
        app.setErrorPromptMarker(undefined)
        return result
      })
    }

    if (action.op === "heldSubagentBlockingInbox") {
      return app.withLlmLock(async () => {
        const nonce = app.nextNonce()
        const blockingInboxID = jsNotifId(`gc_block_${action.seq}_${nonce}`)
        const childPromptID = jsNotifId(`c0_held_p_${action.seq}_${nonce}`)
        const notificationID = jsNotifId(`c0_held_n_${action.seq}_${nonce}`)
        app.setLlmOutcome("ok")
        return app.runJobsSubagents(
          Effect.gen(function* () {
            const sessions = yield* Session.Service
            const jobs = yield* Job.Service
            const exec = yield* SessionExecution.Service
            const store = yield* SessionStore.Service
            const db = (yield* Database.Service).db

            // Seed a blocking inbox item on grandchild ses_js_gc0 (not resumed).
            yield* sessions.prompt({
              sessionID: JS_GRANDCHILD_0_ID,
              id: blockingInboxID,
              text: `js-gc-blocking-${action.seq}`,
              delivery: "queue",
              resume: false,
            })

            // Prompt and start child ses_js_c0 as a subagent job.
            yield* sessions.prompt({
              sessionID: JS_CHILD_0_ID,
              id: childPromptID,
              text: `js-c0-held-task-${action.seq}`,
              delivery: "steer",
              resume: false,
            })

            yield* SubagentJob.start(
              jobs,
              exec,
              {
                kind: "subagent",
                parentSessionID: JS_PARENT_ID,
                childSessionID: JS_CHILD_0_ID,
                agent: "build",
                description: `js-c0-held-${action.seq}`,
              },
              { notificationID },
            )

            // Wait for child's turn to settle (it becomes idle while its subagent job stays HELD).
            for (let i = 0; i < 60; i += 1) {
              if (yield* exec.isActive(JS_CHILD_0_ID)) break
              const afterSeq = yield* jobs.subagentAfterSeq(JS_CHILD_0_ID)
              if (afterSeq !== undefined) break
              yield* Effect.sleep(Duration.millis(5))
            }
            yield* exec.awaitIdle(JS_CHILD_0_ID)

            const liveWhileBlocked = yield* jobs.get(JS_CHILD_0_ID)
            const afterSeqWhileBlocked = yield* jobs.subagentAfterSeq(JS_CHILD_0_ID)
            const parentInboxBefore = yield* db
              .select({ id: SessionInboxTable.id })
              .from(SessionInboxTable)
              .where(eq(SessionInboxTable.session_id, JS_PARENT_ID))
              .all()
              .pipe(Effect.orDie)
            const parentMsgsBefore = yield* store
              .messages({ sessionID: JS_PARENT_ID })
              .pipe(Effect.orElseSucceed(() => [] as SessionMessage.Info[]))
            const parentSawReportWhileBlocked =
              parentInboxBefore.some((r) => r.id === notificationID) ||
              parentMsgsBefore.some((m) => m.id === notificationID)

            // Now cancel the blocking inbox item on grandchild -> triggers recheckAll -> delivers held report!
            yield* sessions.cancelInbox({
              sessionID: JS_GRANDCHILD_0_ID,
              inboxID: blockingInboxID,
            })

            yield* jobs.wait({ id: JS_CHILD_0_ID, timeout: 5_000 })
            yield* exec.awaitIdle(JS_CHILD_0_ID)
            yield* exec.awaitIdle(JS_PARENT_ID)

            const parentInboxAfter = yield* db
              .select({ id: SessionInboxTable.id })
              .from(SessionInboxTable)
              .where(eq(SessionInboxTable.session_id, JS_PARENT_ID))
              .all()
              .pipe(Effect.orDie)
            const parentMsgsAfter = yield* store
              .messages({ sessionID: JS_PARENT_ID })
              .pipe(Effect.orElseSucceed(() => [] as SessionMessage.Info[]))
            const jobRowAfter = yield* db
              .select({ notification_id: JobTable.notification_id })
              .from(JobTable)
              .where(eq(JobTable.notification_id, notificationID))
              .get()
              .pipe(Effect.orDie)

            return {
              op: "heldSubagentBlockingInbox" as const,
              notificationID,
              heldWhileBlocked: liveWhileBlocked?.status === "running",
              afterSeqSet: afterSeqWhileBlocked !== undefined,
              parentSawReportWhileBlocked,
              deliveredAfterUnblock:
                parentInboxAfter.some((r) => r.id === notificationID) ||
                parentMsgsAfter.some((m) => m.id === notificationID),
              jobRowRemainingAfterUnblock: jobRowAfter !== undefined,
            }
          }),
        )
      })
    }

    if (action.op === "parentStagedRevert") {
      return app.withLlmLock(async () => {
        const nonce = app.nextNonce()
        const seedPromptID = jsNotifId(`p0_rev_seed_${action.seq}_${nonce}`)
        const childPromptID = jsNotifId(`c1_rev_p_${action.seq}_${nonce}`)
        const notificationID = jsNotifId(`c1_rev_n_${action.seq}_${nonce}`)
        app.setLlmOutcome("ok")
        return app.runJobsSubagents(
          Effect.gen(function* () {
            const sessions = yield* Session.Service
            const jobs = yield* Job.Service
            const exec = yield* SessionExecution.Service
            const store = yield* SessionStore.Service
            const db = (yield* Database.Service).db

            // Ensure parent has at least one message to revert to.
            let parentMsgs = yield* store
              .messages({ sessionID: JS_PARENT_ID })
              .pipe(Effect.orElseSucceed(() => [] as SessionMessage.Info[]))
            if (parentMsgs.length === 0) {
              yield* sessions.prompt({
                sessionID: JS_PARENT_ID,
                id: seedPromptID,
                text: `js-parent-seed-${action.seq}`,
                delivery: "steer",
                resume: true,
              })
              yield* exec.awaitIdle(JS_PARENT_ID)
              parentMsgs = yield* store
                .messages({ sessionID: JS_PARENT_ID })
                .pipe(Effect.orElseSucceed(() => [] as SessionMessage.Info[]))
            }
            const targetMessageID = parentMsgs[parentMsgs.length - 1]!.id

            // Stage a revert on parent.
            yield* sessions.revert.stage({
              sessionID: JS_PARENT_ID,
              messageID: targetMessageID,
              files: false,
            })

            // Run child c1 while parent is reverted.
            yield* sessions.prompt({
              sessionID: JS_CHILD_1_ID,
              id: childPromptID,
              text: `js-c1-revert-task-${action.seq}`,
              delivery: "steer",
              resume: false,
            })
            yield* SubagentJob.start(
              jobs,
              exec,
              {
                kind: "subagent",
                parentSessionID: JS_PARENT_ID,
                childSessionID: JS_CHILD_1_ID,
                agent: "build",
                description: `js-c1-revert-${action.seq}`,
              },
              { notificationID },
            )
            yield* jobs.wait({ id: JS_CHILD_1_ID, timeout: 5_000 })
            yield* exec.awaitIdle(JS_CHILD_1_ID)

            // Inspect parent while still reverted: report must be in inbox, NOT woken, wake_on_restart = false.
            const parentWhileReverted = yield* store.get(JS_PARENT_ID)
            const parentActiveDuringRevert = yield* exec.isActive(JS_PARENT_ID)
            const inboxRow = yield* db
              .select({
                id: SessionInboxTable.id,
                wake_on_restart: SessionInboxTable.wake_on_restart,
              })
              .from(SessionInboxTable)
              .where(eq(SessionInboxTable.id, notificationID))
              .get()
              .pipe(Effect.orDie)
            const jobRowDuring = yield* db
              .select({ notification_id: JobTable.notification_id })
              .from(JobTable)
              .where(eq(JobTable.notification_id, notificationID))
              .get()
              .pipe(Effect.orDie)

            // Now clear the revert and resume parent so the held inbox report is processed.
            yield* sessions.revert.clear(JS_PARENT_ID)
            yield* exec.resume(JS_PARENT_ID)
            yield* exec.awaitIdle(JS_PARENT_ID)

            const parentAfterClear = yield* store.get(JS_PARENT_ID)
            const msgsAfterClear = yield* store
              .messages({ sessionID: JS_PARENT_ID })
              .pipe(Effect.orElseSucceed(() => [] as SessionMessage.Info[]))

            return {
              op: "parentStagedRevert" as const,
              notificationID,
              revertedDuringDelivery: parentWhileReverted?.revert !== undefined,
              parentActiveDuringRevert,
              reportInInboxDuringRevert: inboxRow !== undefined,
              wakeOnRestartDuringRevert: inboxRow?.wake_on_restart ?? null,
              jobRowRemainingDuringRevert: jobRowDuring !== undefined,
              reportProcessedAfterClear: msgsAfterClear.some((m) => m.id === notificationID),
              revertedAfterClear: parentAfterClear?.revert !== undefined,
            }
          }),
        )
      })
    }

    if (action.op === "multiLevelStopTree") {
      return app.withLlmLock(async () => {
        const nonce = app.nextNonce()
        await app.createControlledJob({
          id: jsJobId(2),
          sessionID: JS_GRANDCHILD_0_ID,
          notificationID: jsNotifId(`stop_gc_job_${action.seq}_${nonce}`),
          title: `js-gc-stop-job-${action.seq}-${nonce}`,
        })
        return app.runJobsSubagents(
          Effect.gen(function* () {
            const sessions = yield* Session.Service
            const jobs = yield* Job.Service
            const exec = yield* SessionExecution.Service
            const db = (yield* Database.Service).db

            for (const target of [JS_PARENT_ID, JS_CHILD_0_ID, JS_GRANDCHILD_0_ID] as const) {
              yield* sessions
                .prompt({
                  sessionID: target,
                  id: jsNotifId(`stop_inb_${target}_${action.seq}_${nonce}`),
                  text: `js-stop-pending-${action.seq}`,
                  delivery: "queue",
                  resume: false,
                })
                .pipe(Effect.ignore)
            }

            const { stopTree } = SessionStopTree.make(sessions, jobs)
            yield* stopTree(JS_PARENT_ID)

            let remainingActive = 0
            let remainingInbox = 0
            for (const target of JS_ALL_SESSION_IDS) {
              if (yield* exec.isActive(target)) remainingActive += 1
              const rows = yield* db
                .select({ id: SessionInboxTable.id })
                .from(SessionInboxTable)
                .where(eq(SessionInboxTable.session_id, target))
                .all()
                .pipe(Effect.orDie)
              remainingInbox += rows.length
            }

            let remainingRunningJobs = 0
            for (const slot of JS_JOB_SLOTS) {
              const info = yield* jobs.get(jsJobId(slot))
              if (info?.status === "running") remainingRunningJobs += 1
            }

            const remainingTable = yield* db
              .select({ id: JobTable.id })
              .from(JobTable)
              .where(or(like(JobTable.id, "job_js_%"), like(JobTable.id, "ses_js_%")))
              .all()
              .pipe(Effect.orDie)

            return {
              op: "multiLevelStopTree" as const,
              remainingActive,
              remainingInbox,
              remainingRunningJobs,
              remainingTableRows: remainingTable.length,
            }
          }),
        )
      })
    }

    // suspendSubagentAndRestart
    const nonce = app.nextNonce()
    const promptID = jsNotifId(`susp_p_${action.seq}_${nonce}`)
    const notificationID = jsNotifId(`susp_n_${action.seq}_${nonce}`)
    const promptText = `js-suspend-subagent-${action.seq}-${nonce}`
    const outcome = await app.suspendSubagentAndRestart(JS_CHILD_0_ID, promptID, notificationID, promptText, promptText)
    const after = await app.runJobsSubagents(
      Effect.gen(function* () {
        const store = yield* SessionStore.Service
        const db = (yield* Database.Service).db
        const inboxRows = yield* db
          .select({ id: SessionInboxTable.id })
          .from(SessionInboxTable)
          .where(eq(SessionInboxTable.session_id, JS_PARENT_ID))
          .all()
          .pipe(Effect.orDie)
        const msgs = yield* store
          .messages({ sessionID: JS_PARENT_ID })
          .pipe(Effect.orElseSucceed(() => [] as SessionMessage.Info[]))
        const jobRow = yield* db
          .select({ notification_id: JobTable.notification_id })
          .from(JobTable)
          .where(eq(JobTable.notification_id, notificationID))
          .get()
          .pipe(Effect.orDie)
        return {
          parentHasReportAfterRestart:
            inboxRows.some((r) => r.id === notificationID) || msgs.some((m) => m.id === notificationID),
          jobRowRemainingAfterRestart: jobRow !== undefined,
        }
      }),
    )
    return {
      op: "suspendSubagentAndRestart",
      notificationID,
      jobWasRunningBeforeRestart: outcome.jobWasRunningBeforeRestart,
      claimedBeforeRestart: outcome.claimedBeforeRestart,
      parentHasReportAfterRestart: after.parentHasReportAfterRestart,
      jobRowRemainingAfterRestart: after.jobRowRemainingAfterRestart,
      restarted: true,
    }
  },
  reply: ({ state, reply, emit }) => {
    const r = reply as DetailedReply
    state.seq += 1
    state.justRestarted = false

    if (r.op === "ensureTree") {
      state.treeReady = true
      emit("tree-ready")
      return
    }

    if (r.op === "createJob") {
      assert(r.status === "running", "jobs-subagents.detailed.create-running", JSON.stringify(r))
      state.jobs[r.slot] = {
        id: r.id,
        notificationID: r.notificationID,
        ownerID: r.ownerID,
        status: "running",
        terminalOutput: null,
        terminalError: null,
      }
      emit("job-created", { slot: r.slot })
      return
    }

    if (r.op === "idempotentStartJob") {
      if (r.expectedNotifID !== null) {
        assert(
          r.returnedNotifID === r.expectedNotifID && r.returnedStatus === "running",
          "jobs-subagents.detailed.idempotent-start-reuses-running",
          JSON.stringify(r),
        )
        assert(r.tableCountForId === 1, "jobs-subagents.detailed.idempotent-start-single-row", JSON.stringify(r))
      }
      emit("idempotent-start", { slot: r.slot })
      return
    }

    if (r.op === "updateProgress") {
      if (r.updated) {
        assert(
          r.listedProgress === r.progress || r.statusAfter !== "running",
          "jobs-subagents.detailed.progress-in-list",
          JSON.stringify(r),
        )
        emit("progress-updated", { slot: r.slot })
      } else {
        emit("progress-noop-terminal", { slot: r.slot })
      }
      return
    }

    if (r.op === "completeJob") {
      const tracked = state.jobs[r.slot]
      if (!tracked) return
      if (r.status === "completed") {
        tracked.status = "completed"
        tracked.terminalOutput = r.output
        emit("job-completed", { slot: r.slot })
      } else if (r.status === "cancelled" || r.status === null) {
        // Concurrent cancel or stopTree may have won the race.
        delete state.jobs[r.slot]
      }
      return
    }

    if (r.op === "failJob") {
      const tracked = state.jobs[r.slot]
      if (!tracked) return
      if (r.status === "error") {
        tracked.status = "error"
        tracked.terminalError = r.error
        emit("job-failed", { slot: r.slot })
      } else if (r.status === "cancelled" || r.status === null) {
        delete state.jobs[r.slot]
      }
      return
    }

    if (r.op === "cancelJob") {
      const tracked = state.jobs[r.slot]
      if (!tracked) return
      if (tracked.status !== "running") {
        if (r.status !== null) {
          assert(
            r.status === tracked.status,
            "jobs-subagents.detailed.terminal-cancel-noop",
            JSON.stringify({ tracked, r }),
          )
        }
        emit("terminal-cancel-noop", { slot: r.slot })
        return
      }
      if (r.quiet) {
        assert(!r.tableRowExists, "jobs-subagents.detailed.quiet-cancel-deletes-row", JSON.stringify(r))
        delete state.jobs[r.slot]
        emit("job-cancelled-quiet", { slot: r.slot })
      } else if (r.status === "cancelled") {
        tracked.status = "cancelled"
        emit("job-cancelled-caller", { slot: r.slot })
      } else if (r.status === "completed" || r.status === "error") {
        tracked.status = r.status
        tracked.terminalOutput = r.output
        tracked.terminalError = r.error
      }
      return
    }

    if (r.op === "concurrentCompleteVsCancel") {
      if (r.finalLiveStatus !== null) {
        assert(
          r.finalLiveStatus === "completed" || r.finalLiveStatus === "cancelled",
          "jobs-subagents.detailed.race-single-terminal",
          JSON.stringify(r),
        )
        if (r.finalTableStatus !== null) {
          assert(
            r.finalTableStatus === r.finalLiveStatus,
            "jobs-subagents.detailed.race-table-matches-live",
            JSON.stringify(r),
          )
        }
        const tracked = state.jobs[r.slot]
        if (tracked) tracked.status = r.finalLiveStatus
      } else {
        delete state.jobs[r.slot]
      }
      emit("concurrent-complete-vs-cancel", { winner: r.finalLiveStatus })
      return
    }

    if (r.op === "runSubagentOutcome") {
      assert(r.parentHasReport, "jobs-subagents.detailed.subagent-report-delivered", JSON.stringify(r))
      assert(!r.jobRowRemaining, "jobs-subagents.detailed.subagent-row-acknowledged", JSON.stringify(r))
      state.deliveredSubagentNotifIds.push(r.notificationID)
      emit("subagent-outcome", { mode: r.mode, child: r.child })
      return
    }

    if (r.op === "heldSubagentBlockingInbox") {
      assert(r.heldWhileBlocked, "jobs-subagents.detailed.held-while-blocking-inbox", JSON.stringify(r))
      assert(r.afterSeqSet, "jobs-subagents.detailed.held-afterseq-set", JSON.stringify(r))
      assert(
        !r.parentSawReportWhileBlocked,
        "jobs-subagents.detailed.no-premature-report-while-held",
        JSON.stringify(r),
      )
      assert(
        r.deliveredAfterUnblock,
        "jobs-subagents.detailed.delivered-after-blocking-inbox-cancelled",
        JSON.stringify(r),
      )
      assert(
        !r.jobRowRemainingAfterUnblock,
        "jobs-subagents.detailed.held-row-acknowledged-after-delivery",
        JSON.stringify(r),
      )
      state.deliveredSubagentNotifIds.push(r.notificationID)
      emit("held-subagent-unblocked")
      return
    }

    if (r.op === "parentStagedRevert") {
      assert(
        r.revertedDuringDelivery && !r.parentActiveDuringRevert,
        "jobs-subagents.detailed.revert-blocks-wake",
        JSON.stringify(r),
      )
      assert(
        r.reportInInboxDuringRevert && r.wakeOnRestartDuringRevert === false,
        "jobs-subagents.detailed.revert-holds-report-in-inbox",
        JSON.stringify(r),
      )
      assert(!r.jobRowRemainingDuringRevert, "jobs-subagents.detailed.revert-acknowledges-job-row", JSON.stringify(r))
      assert(
        r.reportProcessedAfterClear && !r.revertedAfterClear,
        "jobs-subagents.detailed.revert-clear-processes-report",
        JSON.stringify(r),
      )
      state.deliveredSubagentNotifIds.push(r.notificationID)
      emit("parent-staged-revert-resolved")
      return
    }

    if (r.op === "multiLevelStopTree") {
      assert(
        r.remainingActive === 0 && r.remainingInbox === 0,
        "jobs-subagents.detailed.stop-tree-sessions-clean",
        JSON.stringify(r),
      )
      assert(
        r.remainingRunningJobs === 0 && r.remainingTableRows === 0,
        "jobs-subagents.detailed.stop-tree-jobs-clean",
        JSON.stringify(r),
      )
      state.jobs = {}
      emit("multi-level-stop-tree")
      return
    }

    if (r.op === "suspendSubagentAndRestart") {
      assert(
        r.jobWasRunningBeforeRestart && r.claimedBeforeRestart,
        "jobs-subagents.detailed.suspend-subagent-was-running",
        JSON.stringify(r),
      )
      assert(
        r.parentHasReportAfterRestart && !r.jobRowRemainingAfterRestart,
        "jobs-subagents.detailed.suspend-subagent-recovered-and-reported",
        JSON.stringify(r),
      )
      state.deliveredSubagentNotifIds.push(r.notificationID)
      emit("suspend-subagent-restarted")
    }
  },
  observe: async (app): Promise<JobsSubagentsDetailedSnap> => {
    return app.runJobsSubagents(
      Effect.gen(function* () {
        const db = (yield* Database.Service).db
        const jobs = yield* Job.Service
        const store = yield* SessionStore.Service
        const exec = yield* SessionExecution.Service

        const rows = yield* db
          .select()
          .from(JobTable)
          .where(or(like(JobTable.id, "job_js_%"), like(JobTable.id, "ses_js_%")))
          .orderBy(asc(JobTable.id), asc(JobTable.notification_id))
          .all()
          .pipe(Effect.orDie)

        const tableRows: DetailedJobRowSnap[] = rows.map((row) => ({
          id: row.id,
          notificationID: row.notification_id,
          sessionID: row.session_id,
          childSessionID: row.child_session_id,
          kind: row.kind,
          status: row.status,
        }))

        const liveJobs: Record<string, DetailedLiveJobSnap> = {}
        for (const id of [...JS_JOB_SLOTS.map(jsJobId), ...JS_ALL_SESSION_IDS]) {
          const info = yield* jobs.get(id)
          if (info) {
            liveJobs[id] = {
              id: info.id,
              notificationID: info.notificationID ?? null,
              status: info.status,
              progress: info.progress?.progress ?? null,
              output: info.output ?? null,
              error: info.error ?? null,
            }
          }
        }

        const allListed = yield* jobs.backgroundJobs
        const listedJobs: DetailedListedJobSnap[] = allListed
          .filter((item) => item.id.startsWith("job_js_") || item.id.startsWith("ses_js_"))
          .map((item) => ({
            id: item.id,
            sessionID: item.sessionID,
            kind: item.kind,
            status: item.status,
            progress: item.progress?.progress ?? null,
          }))

        const suspended = new Set(yield* store.listSuspended())
        const sessions: Record<string, DetailedSessionSnap> = {}
        for (const sessionID of JS_ALL_SESSION_IDS) {
          const info = yield* store.get(sessionID)
          const active = yield* exec.isActive(sessionID)
          const inboxRows = yield* db
            .select({ id: SessionInboxTable.id })
            .from(SessionInboxTable)
            .where(eq(SessionInboxTable.session_id, sessionID))
            .orderBy(asc(SessionInboxTable.enqueued_seq))
            .all()
            .pipe(Effect.orDie)
          const messages = info
            ? yield* store.messages({ sessionID }).pipe(Effect.orElseSucceed(() => [] as SessionMessage.Info[]))
            : []
          sessions[sessionID] = {
            id: sessionID,
            exists: info !== undefined,
            active,
            claimed: suspended.has(sessionID),
            reverted: info?.revert !== undefined,
            inboxIds: inboxRows.map((row) => row.id),
            messageIds: messages.map((msg) => msg.id),
          }
        }

        return { tableRows, liveJobs, listedJobs, sessions }
      }),
    )
  },
  check: ({ state, snap }) => {
    // 1. Terminal job states never transition back to running.
    for (const slot of JS_JOB_SLOTS) {
      const tracked = state.jobs[slot]
      if (!tracked || tracked.status === "running") continue
      const live = snap.liveJobs[tracked.id]
      if (live && live.notificationID === tracked.notificationID) {
        assert(
          live.status === tracked.status,
          "jobs-subagents.detailed.terminal-never-reverts-live",
          JSON.stringify({ tracked, live }),
        )
      }
      const row = snap.tableRows.find(
        (item) => item.id === tracked.id && item.notificationID === tracked.notificationID,
      )
      if (row) {
        assert(
          row.status === tracked.status,
          "jobs-subagents.detailed.terminal-never-reverts-table",
          JSON.stringify({ tracked, row }),
        )
      }
    }

    // 2. Every job_js_* / ses_js_* row in JobTable matches Job.backgroundJobs and live Job.get.
    const remainingListed = [...snap.listedJobs]
    for (const row of snap.tableRows) {
      const matchIdx = remainingListed.findIndex(
        (item) =>
          item.id === row.id &&
          item.sessionID === row.sessionID &&
          item.kind === row.kind &&
          item.status === row.status,
      )
      assert(
        matchIdx !== -1,
        "jobs-subagents.detailed.table-status-matches-list",
        JSON.stringify({ row, listedJobs: snap.listedJobs }),
      )
      if (matchIdx !== -1) remainingListed.splice(matchIdx, 1)
      const live = snap.liveJobs[row.id]
      if (live && live.notificationID === row.notificationID) {
        assert(
          live.status === row.status,
          "jobs-subagents.detailed.table-status-matches-live",
          JSON.stringify({ row, live }),
        )
      }
    }

    // 3. After restart recovery, no stranded running job_js_* or ses_js_* rows remain in JobTable.
    if (state.justRestarted) {
      const stranded = snap.tableRows.filter((row) => row.status === "running")
      assert(
        stranded.length === 0,
        "jobs-subagents.detailed.no-stranded-running-after-restart",
        JSON.stringify(stranded),
      )
    }

    // 4. Every delivered subagent report appears exactly once in parent (no duplicates across restarts!).
    const parentSnap = snap.sessions[JS_PARENT_ID]
    if (parentSnap?.exists) {
      for (const notifID of state.deliveredSubagentNotifIds) {
        const inInbox = parentSnap.inboxIds.filter((id) => id === notifID).length
        const inMessages = parentSnap.messageIds.filter((id) => id === notifID).length
        assert(
          inInbox + inMessages === 1,
          "jobs-subagents.detailed.subagent-report-exact-once",
          JSON.stringify({ notifID, inInbox, inMessages }),
        )
      }
    }

    // 5. At quiet, no js session is active or holding a suspended claim.
    for (const sessionID of JS_ALL_SESSION_IDS) {
      const s = snap.sessions[sessionID]
      if (!s || !s.exists) continue
      assert(!s.active && !s.claimed, "jobs-subagents.detailed.idle-at-quiet", JSON.stringify(s))
    }
  },
  onRestart: (state) => {
    state.jobs = {}
    state.justRestarted = true
  },
}
