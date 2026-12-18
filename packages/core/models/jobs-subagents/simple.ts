import { assert, choice, type Choice } from "@anomaly/tear/mbt"
import { Database } from "@opencode/core/database/database"
import { Job } from "@opencode/core/job"
import { JobTable } from "@opencode/core/job/sql"
import { Session } from "@opencode/core/session"
import { SessionBackground } from "@opencode/core/session/background"
import { SessionExecution } from "@opencode/core/session/execution"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionSchema } from "@opencode/core/session/schema"
import { SessionInboxTable } from "@opencode/core/session/sql"
import { SessionStopTree } from "@opencode/core/session/stop-tree"
import { SessionStore } from "@opencode/core/session/store"
import { SubagentJob } from "@opencode/core/session/subagent-job"
import { asc, eq, like } from "drizzle-orm"
import { Effect } from "effect"
import type { ModelSlice } from "../compose"
import { eventBusSimpleSlice } from "../event-bus/simple"
import { sessionExecutionSimpleSlice } from "../session-execution/simple"
import { sessionHistorySimpleSlice } from "../session-history/simple"
import {
  JS_CHILD_0_ID,
  JS_CHILD_1_ID,
  JS_JOB_SLOTS,
  JS_PARENT_ID,
  jsJobId,
  jsNotifId,
  type JobsSubagentsApp,
  type JsJobSlot,
} from "./app"

export type JsChildSlot = 0 | 1

export type JobsSubagentsSimpleAction =
  | { readonly op: "ensureTree" }
  | { readonly op: "createJob"; readonly slot: JsJobSlot; readonly seq: number }
  | { readonly op: "completeJob"; readonly slot: JsJobSlot }
  | { readonly op: "failJob"; readonly slot: JsJobSlot }
  | { readonly op: "cancelJob"; readonly slot: JsJobSlot }
  | { readonly op: "listJobs" }
  | { readonly op: "spawnSubagent"; readonly child: JsChildSlot; readonly seq: number }
  | { readonly op: "stopTree"; readonly seq: number }

interface TrackedSimpleJob {
  readonly id: string
  readonly notificationID: string
  readonly ownerID: string
  status: Job.Status
  terminalOutput: string | null
  terminalError: string | null
}

export interface JobsSubagentsSimpleState {
  treeReady: boolean
  jobSeq: number
  subagentSeq: number
  stopSeq: number
  jobs: Partial<Record<JsJobSlot, TrackedSimpleJob>>
  deliveredSubagentNotifIds: string[]
  lastStoppedTree: boolean
}

export interface JobRowSnap {
  readonly id: string
  readonly notificationID: string
  readonly sessionID: string
  readonly childSessionID: string | null
  readonly kind: string
  readonly status: Job.Status
}

export interface LiveJobSnap {
  readonly id: string
  readonly notificationID: string | null
  readonly status: Job.Status
  readonly output: string | null
  readonly error: string | null
}

export interface ListedJobSnap {
  readonly id: string
  readonly sessionID: string
  readonly kind: string
  readonly status: Job.Status
}

export interface JsSessionSnap {
  readonly id: string
  readonly exists: boolean
  readonly active: boolean
  readonly inboxIds: string[]
  readonly messageIds: string[]
}

export interface JobsSubagentsSimpleSnap {
  readonly tableRows: JobRowSnap[]
  readonly liveJobs: Record<string, LiveJobSnap>
  readonly listedJobs: ListedJobSnap[]
  readonly sessions: Record<string, JsSessionSnap>
}

type SimpleReply =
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
      readonly op: "completeJob"
      readonly slot: JsJobSlot
      readonly resolved: boolean
      readonly status: Job.Status | null
      readonly output: string | null
    }
  | {
      readonly op: "failJob"
      readonly slot: JsJobSlot
      readonly failed: boolean
      readonly status: Job.Status | null
      readonly error: string | null
    }
  | {
      readonly op: "cancelJob"
      readonly slot: JsJobSlot
      readonly status: Job.Status | null
      readonly output: string | null
      readonly error: string | null
    }
  | {
      readonly op: "listJobs"
      readonly backgroundCount: number
      readonly treeCount: number
    }
  | {
      readonly op: "spawnSubagent"
      readonly child: JsChildSlot
      readonly notificationID: string
      readonly ok: boolean
    }
  | { readonly op: "stopTree"; readonly ok: boolean }

const SIMPLE_SESSIONS = [JS_PARENT_ID, JS_CHILD_0_ID, JS_CHILD_1_ID] as const

function ownerForSlot(slot: JsJobSlot): SessionSchema.ID {
  if (slot === 0) return JS_PARENT_ID
  if (slot === 1) return JS_CHILD_0_ID
  return JS_CHILD_1_ID
}

function childIdForSlot(child: JsChildSlot): SessionSchema.ID {
  return child === 0 ? JS_CHILD_0_ID : JS_CHILD_1_ID
}

export const jobsSubagentsSimpleSlice: ModelSlice<
  JobsSubagentsApp,
  JobsSubagentsSimpleAction,
  JobsSubagentsSimpleState,
  JobsSubagentsSimpleSnap,
  "simple"
> = {
  name: "jobs-subagents",
  tier: "simple",
  deps: [eventBusSimpleSlice, sessionHistorySimpleSlice, sessionExecutionSimpleSlice],
  state: () => ({
    treeReady: false,
    jobSeq: 1,
    subagentSeq: 1,
    stopSeq: 1,
    jobs: {},
    deliveredSubagentNotifIds: [],
    lastStoppedTree: false,
  }),
  choices: ({ state }) => {
    const out: Choice<JobsSubagentsSimpleAction>[] = []
    if (!state.treeReady) {
      out.push(choice({ op: "ensureTree" }, 8))
      return out
    }

    for (const slot of JS_JOB_SLOTS) {
      const tracked = state.jobs[slot]
      if (!tracked) {
        out.push(choice({ op: "createJob", slot, seq: state.jobSeq }, 4))
        continue
      }
      if (tracked.status === "running") {
        out.push(choice({ op: "completeJob", slot }, 3))
        out.push(choice({ op: "failJob", slot }, 2))
        out.push(choice({ op: "cancelJob", slot }, 3))
      } else {
        // Cancelling an already-terminal job must be a safe no-op.
        out.push(choice({ op: "cancelJob", slot }, 2))
      }
    }

    out.push(choice({ op: "listJobs" }, 2))

    if (state.subagentSeq <= 4) {
      out.push(choice({ op: "spawnSubagent", child: 0, seq: state.subagentSeq }, 3))
      out.push(choice({ op: "spawnSubagent", child: 1, seq: state.subagentSeq }, 2))
    }

    out.push(choice({ op: "stopTree", seq: state.stopSeq }, 3))
    return out
  },
  act: async (app, action): Promise<SimpleReply> => {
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
        }),
      )
      return { op: "ensureTree", ok: true }
    }

    if (action.op === "createJob") {
      const id = jsJobId(action.slot)
      const ownerID = ownerForSlot(action.slot)
      const notificationID = jsNotifId(`job_${action.slot}_${action.seq}`)
      const info = await app.createControlledJob({
        id,
        sessionID: ownerID,
        notificationID,
        title: `js-job-${action.slot}-${action.seq}`,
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

    if (action.op === "completeJob") {
      const id = jsJobId(action.slot)
      const resolved = await app.resolveControlledJob(id, `js-output-${action.slot}`)
      const info = await app.runJobsSubagents(Job.Service.use((jobs) => jobs.get(id)))
      return {
        op: "completeJob",
        slot: action.slot,
        resolved,
        status: info?.status ?? null,
        output: info?.output ?? null,
      }
    }

    if (action.op === "failJob") {
      const id = jsJobId(action.slot)
      const failed = await app.failControlledJob(id, `js-error-${action.slot}`)
      const info = await app.runJobsSubagents(Job.Service.use((jobs) => jobs.get(id)))
      return {
        op: "failJob",
        slot: action.slot,
        failed,
        status: info?.status ?? null,
        error: info?.error ?? null,
      }
    }

    if (action.op === "cancelJob") {
      const id = jsJobId(action.slot)
      const info = await app.runJobsSubagents(Job.Service.use((jobs) => jobs.cancel(id)))
      return {
        op: "cancelJob",
        slot: action.slot,
        status: info?.status ?? null,
        output: info?.output ?? null,
        error: info?.error ?? null,
      }
    }

    if (action.op === "listJobs") {
      const [allBg, treeBg] = await app.runJobsSubagents(
        Effect.gen(function* () {
          const jobs = yield* Job.Service
          const store = yield* SessionStore.Service
          const all = yield* jobs.backgroundJobs
          const tree = yield* SessionBackground.list(jobs, store, {
            sessionID: JS_PARENT_ID,
            descendants: true,
          })
          return [all, tree] as const
        }),
      )
      return {
        op: "listJobs",
        backgroundCount: allBg.filter((item) => item.id.startsWith("job_js_")).length,
        treeCount: treeBg.filter((item) => item.id.startsWith("job_js_")).length,
      }
    }

    if (action.op === "spawnSubagent") {
      const childID = childIdForSlot(action.child)
      const promptID = jsNotifId(`sub_prompt_${action.child}_${action.seq}`)
      const notificationID = jsNotifId(`sub_notif_${action.child}_${action.seq}`)
      await app.withLlmLock(async () => {
        app.setLlmOutcome("ok")
        await app.runJobsSubagents(
          Effect.gen(function* () {
            const sessions = yield* Session.Service
            const jobs = yield* Job.Service
            const exec = yield* SessionExecution.Service
            yield* sessions.prompt({
              sessionID: childID,
              id: promptID,
              text: `js-subagent-task-${action.child}-${action.seq}`,
              delivery: "steer",
              resume: false,
            })
            yield* SubagentJob.start(
              jobs,
              exec,
              {
                kind: "subagent",
                parentSessionID: JS_PARENT_ID,
                childSessionID: childID,
                agent: "build",
                description: `js-subagent-${action.child}-${action.seq}`,
              },
              { notificationID },
            )
            yield* jobs.wait({ id: childID, timeout: 5_000 })
            yield* exec.awaitIdle(childID)
            yield* exec.awaitIdle(JS_PARENT_ID)
          }),
        )
      })
      return {
        op: "spawnSubagent",
        child: action.child,
        notificationID,
        ok: true,
      }
    }

    // stopTree
    const inboxID = jsNotifId(`stop_inbox_${action.seq}`)
    await app.runJobsSubagents(
      Effect.gen(function* () {
        const sessions = yield* Session.Service
        const jobs = yield* Job.Service
        yield* sessions
          .prompt({
            sessionID: JS_PARENT_ID,
            id: inboxID,
            text: `js-pending-before-stop-${action.seq}`,
            delivery: "queue",
            resume: false,
          })
          .pipe(Effect.ignore)
        const { stopTree } = SessionStopTree.make(sessions, jobs)
        yield* stopTree(JS_PARENT_ID)
      }),
    )
    return { op: "stopTree", ok: true }
  },
  reply: ({ state, reply, emit }) => {
    const r = reply as SimpleReply
    if (r.op === "ensureTree") {
      state.treeReady = true
      emit("tree-ready")
      return
    }

    if (r.op === "createJob") {
      state.jobSeq += 1
      state.lastStoppedTree = false
      assert(r.status === "running", "jobs-subagents.create-running", JSON.stringify(r))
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

    if (r.op === "completeJob") {
      state.lastStoppedTree = false
      const tracked = state.jobs[r.slot]
      if (!tracked) return
      assert(r.status === "completed", "jobs-subagents.complete-status", JSON.stringify(r))
      tracked.status = "completed"
      tracked.terminalOutput = r.output
      emit("job-completed", { slot: r.slot })
      return
    }

    if (r.op === "failJob") {
      state.lastStoppedTree = false
      const tracked = state.jobs[r.slot]
      if (!tracked) return
      assert(r.status === "error", "jobs-subagents.fail-status", JSON.stringify(r))
      tracked.status = "error"
      tracked.terminalError = r.error
      emit("job-failed", { slot: r.slot })
      return
    }

    if (r.op === "cancelJob") {
      state.lastStoppedTree = false
      const tracked = state.jobs[r.slot]
      if (!tracked) return
      if (tracked.status === "running") {
        assert(r.status === "cancelled", "jobs-subagents.cancel-running-status", JSON.stringify(r))
        tracked.status = "cancelled"
        emit("job-cancelled", { slot: r.slot })
      } else {
        // Cancelling an already-terminal job is a safe no-op.
        assert(
          r.status === tracked.status,
          "jobs-subagents.terminal-cancel-noop",
          JSON.stringify({ expected: tracked.status, actual: r.status, slot: r.slot }),
        )
        assert(
          r.output === tracked.terminalOutput && r.error === tracked.terminalError,
          "jobs-subagents.terminal-cancel-preserves-result",
          JSON.stringify({ tracked, actual: r }),
        )
        emit("job-cancel-terminal-noop", { slot: r.slot })
      }
      return
    }

    if (r.op === "listJobs") {
      assert(r.backgroundCount === r.treeCount, "jobs-subagents.list-tree-matches-background", JSON.stringify(r))
      emit("jobs-listed")
      return
    }

    if (r.op === "spawnSubagent") {
      state.subagentSeq += 1
      state.lastStoppedTree = false
      state.deliveredSubagentNotifIds.push(r.notificationID)
      emit("subagent-spawned", { child: r.child })
      return
    }

    if (r.op === "stopTree") {
      state.stopSeq += 1
      state.jobs = {}
      state.lastStoppedTree = true
      emit("tree-stopped")
    }
  },
  observe: async (app): Promise<JobsSubagentsSimpleSnap> => {
    return app.runJobsSubagents(
      Effect.gen(function* () {
        const db = (yield* Database.Service).db
        const jobs = yield* Job.Service
        const store = yield* SessionStore.Service
        const exec = yield* SessionExecution.Service

        const rows = yield* db
          .select()
          .from(JobTable)
          .where(like(JobTable.id, "job_js_%"))
          .orderBy(asc(JobTable.id), asc(JobTable.notification_id))
          .all()
          .pipe(Effect.orDie)

        const tableRows: JobRowSnap[] = rows.map((row) => ({
          id: row.id,
          notificationID: row.notification_id,
          sessionID: row.session_id,
          childSessionID: row.child_session_id,
          kind: row.kind,
          status: row.status,
        }))

        const liveJobs: Record<string, LiveJobSnap> = {}
        for (const slot of JS_JOB_SLOTS) {
          const id = jsJobId(slot)
          const info = yield* jobs.get(id)
          if (info) {
            liveJobs[id] = {
              id: info.id,
              notificationID: info.notificationID ?? null,
              status: info.status,
              output: info.output ?? null,
              error: info.error ?? null,
            }
          }
        }

        const allListed = yield* jobs.backgroundJobs
        const listedJobs: ListedJobSnap[] = allListed
          .filter((item) => item.id.startsWith("job_js_"))
          .map((item) => ({
            id: item.id,
            sessionID: item.sessionID,
            kind: item.kind,
            status: item.status,
          }))

        const sessions: Record<string, JsSessionSnap> = {}
        for (const sessionID of SIMPLE_SESSIONS) {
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
          "jobs-subagents.terminal-never-reverts-live",
          JSON.stringify({ tracked, live }),
        )
      }
      const row = snap.tableRows.find(
        (item) => item.id === tracked.id && item.notificationID === tracked.notificationID,
      )
      if (row) {
        assert(
          row.status === tracked.status,
          "jobs-subagents.terminal-never-reverts-table",
          JSON.stringify({ tracked, row }),
        )
      }
    }

    // 2. Every job_js_* row in JobTable matches the live Job.Service list/get view.
    for (const row of snap.tableRows) {
      const listed = snap.listedJobs.find(
        (item) => item.id === row.id && item.sessionID === row.sessionID && item.kind === row.kind,
      )
      assert(
        listed !== undefined,
        "jobs-subagents.table-row-in-list",
        JSON.stringify({ row, listedJobs: snap.listedJobs }),
      )
      if (listed) {
        assert(
          listed.status === row.status,
          "jobs-subagents.table-status-matches-list",
          JSON.stringify({ row, listed }),
        )
      }
      const live = snap.liveJobs[row.id]
      if (live && live.notificationID === row.notificationID) {
        assert(live.status === row.status, "jobs-subagents.table-status-matches-live", JSON.stringify({ row, live }))
      }
    }

    // 3. After SessionStopTree stops the parent, no pending inbox items, no active executions,
    //    and no running job_js_* jobs remain in parent or children.
    if (state.lastStoppedTree) {
      for (const sessionID of SIMPLE_SESSIONS) {
        const s = snap.sessions[sessionID]
        if (!s || !s.exists) continue
        assert(!s.active && s.inboxIds.length === 0, "jobs-subagents.stop-tree-sessions-clean", JSON.stringify(s))
      }
      const runningLive = Object.values(snap.liveJobs).filter((job) => job.status === "running")
      assert(
        runningLive.length === 0 && snap.tableRows.length === 0,
        "jobs-subagents.stop-tree-jobs-clean",
        JSON.stringify({ runningLive, tableRows: snap.tableRows }),
      )
    }

    // 4. Every completed subagent report was delivered to parent exactly once (no duplicates).
    const parentSnap = snap.sessions[JS_PARENT_ID]
    if (parentSnap?.exists) {
      for (const notifID of state.deliveredSubagentNotifIds) {
        const inInbox = parentSnap.inboxIds.filter((id) => id === notifID).length
        const inMessages = parentSnap.messageIds.filter((id) => id === notifID).length
        assert(
          inInbox + inMessages === 1,
          "jobs-subagents.subagent-report-exact-once",
          JSON.stringify({ notifID, inInbox, inMessages }),
        )
      }
    }
  },
  onRestart: (state) => {
    // On restart, SessionRestart recovers image jobs from JobTable (delivering notices and
    // acknowledging their rows), and the in-memory Job registry starts fresh.
    state.jobs = {}
    state.lastStoppedTree = false
  },
}
