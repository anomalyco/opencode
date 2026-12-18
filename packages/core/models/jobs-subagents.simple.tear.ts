import { assert, choice, host, test, type Choice, type HostCtx } from "@anomaly/tear/mbt"
import { Database } from "@opencode/core/database/database"
import { Job } from "@opencode/core/job"
import { JobTable } from "@opencode/core/job/sql"
import { Location } from "@opencode/core/location"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionExecution } from "@opencode/core/session/execution"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionSchema } from "@opencode/core/session/schema"
import { SessionInboxTable } from "@opencode/core/session/sql"
import { SessionStopTree } from "@opencode/core/session/stop-tree"
import { SessionStore } from "@opencode/core/session/store"
import { SubagentJob } from "@opencode/core/session/subagent-job"
import type { LayerNode } from "@opencode/util/effect/layer-node"
import { asc, eq, like } from "drizzle-orm"
import { Deferred, Effect, Exit, Layer } from "effect"
import type { CoreApp, CoreAppCtx } from "./harness"
import sessionExecutionSimple, {
  buildSessionExecutionLayer,
  createSeLlmControl,
  getSeLlm,
  isSessionExecutionAction,
  openSessionExecutionApp,
  sessionExecutionAct,
  sessionExecutionCheck,
  sessionExecutionChoices,
  sessionExecutionObserve,
  sessionExecutionReply,
  sessionExecutionState,
  type SeLlmControl,
  type SessionExecutionAction,
  type SessionExecutionServices,
  type SessionExecutionSnap,
  type SessionExecutionState,
} from "./session-execution.simple.tear"

export const JS_DIR = "js-dir-0",
  JS_JOB_SLOTS = [0, 1, 2] as const,
  JS_CHILD_SLOTS = [0, 1] as const
export type JsJobSlot = (typeof JS_JOB_SLOTS)[number]
export type JsChildSlot = (typeof JS_CHILD_SLOTS)[number]
export const JS_PARENT_ID = SessionSchema.ID.make("ses_js_p0"),
  JS_CHILD_0_ID = SessionSchema.ID.make("ses_js_c0"),
  JS_CHILD_1_ID = SessionSchema.ID.make("ses_js_c1")
export const JS_SIMPLE_SESSIONS = [JS_PARENT_ID, JS_CHILD_0_ID, JS_CHILD_1_ID] as const

export const jsJobId = (slot: JsJobSlot) => `job_js_${slot}`
export const jsChildId = (slot: JsChildSlot) => (slot === 0 ? JS_CHILD_0_ID : JS_CHILD_1_ID)
export const jsRef = (app: { readonly dir: (name: string) => string }) =>
  Location.Ref.make({ directory: AbsolutePath.make(app.dir(JS_DIR)) })

export type JobsSubagentsServices = SessionExecutionServices | Job.Service
export const buildJobsSubagentsLayer = (
  ctx: CoreAppCtx,
  llm: SeLlmControl,
  extra: LayerNode.Replacements = [],
): Layer.Layer<JobsSubagentsServices> => buildSessionExecutionLayer(ctx, llm, extra)
export const openJobsSubagentsApp = (
  prefix = "jobs-subagents",
  llm = createSeLlmControl(),
): Promise<CoreApp<JobsSubagentsServices>> => openSessionExecutionApp(prefix, llm)

const controlsByApp = new WeakMap<
  object,
  { gen: number; readonly controls: Map<string, Deferred.Deferred<string, Error>> }
>()
export function getJsControls(app: CoreApp<JobsSubagentsServices>): Map<string, Deferred.Deferred<string, Error>> {
  const existing = controlsByApp.get(app)
  if (existing && existing.gen === app.generation) return existing.controls
  const entry = { gen: app.generation, controls: new Map<string, Deferred.Deferred<string, Error>>() }
  controlsByApp.set(app, entry)
  return entry.controls
}

export async function startControlledJob(
  app: CoreApp<JobsSubagentsServices>,
  id: string,
  sessionID: SessionSchema.ID,
  notificationID: SessionMessage.ID,
  title: string,
): Promise<Job.Info> {
  const deferred = Deferred.makeUnsafe<string, Error>()
  const info = await app.run(
    Job.Service.use((jobs) =>
      jobs.start({
        id,
        type: "image",
        title,
        notificationID,
        background: true,
        recovery: { kind: "image", sessionID, path: `/tmp/${id}.png`, model: "js-test-image" },
        run: Deferred.await(deferred),
      }),
    ),
  )
  if (info.status === "running" && info.notificationID === notificationID) getJsControls(app).set(id, deferred)
  return info
}

export type JobsSubagentsAction =
  | SessionExecutionAction
  | { readonly op: "js:ensureTree" }
  | { readonly op: "js:stopTree" }
  | { readonly op: "js:createJob" | "js:completeJob" | "js:failJob"; readonly slot: JsJobSlot }
  | { readonly op: "js:cancelJob"; readonly slot: JsJobSlot; readonly quiet?: boolean }
  | { readonly op: "js:spawnSubagent"; readonly child: JsChildSlot }

const JS_OPS = new Set([
  "js:ensureTree",
  "js:createJob",
  "js:completeJob",
  "js:failJob",
  "js:cancelJob",
  "js:spawnSubagent",
  "js:stopTree",
])
export const isJobsSubagentsAction = (action: { readonly op: string }): action is JobsSubagentsAction =>
  isSessionExecutionAction(action) || JS_OPS.has(action.op)

export interface JsTerminalJob {
  readonly id: string
  readonly notificationID: string
  readonly status: Job.Status
  readonly output: string | null
  readonly error: string | null
}
export interface JobsSubagentsState extends SessionExecutionState {
  jsTerminal: Record<string, JsTerminalJob>
  jsSubagentNotifs: Record<string, true>
  jsJustStoppedTree: boolean
}
export interface JsJobRowSnap {
  readonly id: string
  readonly notificationID: string
  readonly sessionID: string
  readonly kind: string
  readonly status: Job.Status
}
export interface JsLiveJobSnap {
  readonly id: string
  readonly notificationID: string | null
  readonly status: Job.Status
  readonly output: string | null
  readonly error: string | null
}
export interface JsListedJobSnap {
  readonly id: string
  readonly sessionID: string
  readonly kind: string
  readonly status: Job.Status
}
export interface JsSessionSnap {
  readonly exists: boolean
  readonly active: boolean
  readonly inboxIds: string[]
  readonly messageIds: string[]
}
export interface JobsSubagentsSnap extends SessionExecutionSnap {
  readonly jsTableRows: JsJobRowSnap[]
  readonly jsLiveJobs: Record<string, JsLiveJobSnap>
  readonly jsListedJobs: JsListedJobSnap[]
  readonly jsSessions: Record<string, JsSessionSnap>
}

export const jobsSubagentsState = (): JobsSubagentsState => ({
  ...sessionExecutionState(),
  jsTerminal: {},
  jsSubagentNotifs: {},
  jsJustStoppedTree: false,
})

export async function jobsSubagentsAct(
  app: CoreApp<JobsSubagentsServices>,
  action: JobsSubagentsAction,
): Promise<unknown> {
  if (!JS_OPS.has(action.op)) return sessionExecutionAct(app, action as SessionExecutionAction)

  if (action.op === "js:ensureTree") {
    const location = jsRef(app)
    await app.run(
      Effect.gen(function* () {
        const sessions = yield* Session.Service,
          store = yield* SessionStore.Service
        if (!(yield* store.get(JS_PARENT_ID)))
          yield* sessions.create({ id: JS_PARENT_ID, location, title: "js-parent" })
        for (const id of [JS_CHILD_0_ID, JS_CHILD_1_ID] as const)
          if (!(yield* store.get(id))) yield* sessions.create({ id, parentID: JS_PARENT_ID, title: id })
      }),
    )
    return { op: action.op }
  }

  if (action.op === "js:createJob") {
    const id = jsJobId(action.slot),
      notificationID = SessionMessage.ID.make(app.nextId(`msg_js_j${action.slot}`))
    const info = await startControlledJob(app, id, JS_PARENT_ID, notificationID, app.nextId(`js-job-${action.slot}`))
    return { op: action.op, id, notificationID: info.notificationID ?? null, status: info.status }
  }

  if (action.op === "js:completeJob" || action.op === "js:failJob") {
    const id = jsJobId(action.slot),
      controls = getJsControls(app),
      deferred = controls.get(id)
    if (!deferred) return { op: action.op, id, skipped: true }
    controls.delete(id)
    Deferred.doneUnsafe(
      deferred,
      action.op === "js:completeJob" ? Exit.succeed(`out-${id}`) : Exit.fail(new Error(`err-${id}`)),
    )
    const info = await app.run(
      Job.Service.use((jobs) => jobs.wait({ id, timeout: 5_000 }).pipe(Effect.andThen(jobs.get(id)))),
    )
    return {
      op: action.op,
      id,
      skipped: false,
      notificationID: info?.notificationID ?? null,
      status: info?.status ?? null,
      output: info?.output ?? null,
      error: info?.error ?? null,
    }
  }

  if (action.op === "js:cancelJob") {
    const id = jsJobId(action.slot)
    return app.run(
      Job.Service.use((jobs) =>
        Effect.gen(function* () {
          const before = yield* jobs.get(id)
          yield* jobs.cancel(id, action.quiet ? { quiet: true } : undefined)
          yield* jobs.wait({ id, timeout: 5_000 })
          const after = yield* jobs.get(id)
          getJsControls(app).delete(id)
          return {
            op: action.op,
            id,
            notificationID: after?.notificationID ?? before?.notificationID ?? null,
            beforeStatus: before?.status ?? null,
            beforeOutput: before?.output ?? null,
            beforeError: before?.error ?? null,
            afterStatus: after?.status ?? null,
            afterOutput: after?.output ?? null,
            afterError: after?.error ?? null,
          }
        }),
      ),
    )
  }

  if (action.op === "js:spawnSubagent") {
    const llm = getSeLlm(app),
      childID = jsChildId(action.child)
    const promptID = SessionMessage.ID.make(app.nextId(`msg_js_sp${action.child}`)),
      notificationID = SessionMessage.ID.make(app.nextId(`msg_js_sn${action.child}`)),
      desc = app.nextId(`js-sub-${action.child}`)
    return llm.withLock(async () => {
      llm.setOutcome("ok")
      return app.run(
        Effect.gen(function* () {
          const sessions = yield* Session.Service,
            jobs = yield* Job.Service,
            exec = yield* SessionExecution.Service
          yield* sessions.prompt({ sessionID: childID, id: promptID, text: desc, delivery: "steer", resume: false })
          yield* SubagentJob.start(
            jobs,
            exec,
            {
              kind: "subagent",
              parentSessionID: JS_PARENT_ID,
              childSessionID: childID,
              agent: "build",
              description: desc,
            },
            { notificationID },
          )
          yield* jobs.wait({ id: childID, timeout: 5_000 })
          yield* exec.awaitIdle(childID)
          yield* exec.awaitIdle(JS_PARENT_ID)
          return { op: action.op, child: action.child, notificationID }
        }),
      )
    })
  }

  return getSeLlm(app).withLock(async () => {
    const seedID = SessionMessage.ID.make(app.nextId("msg_js_stop"))
    await app.run(
      Effect.gen(function* () {
        const sessions = yield* Session.Service,
          jobs = yield* Job.Service
        yield* sessions
          .prompt({ sessionID: JS_CHILD_0_ID, id: seedID, text: "js-stop-pending", delivery: "queue", resume: false })
          .pipe(Effect.ignore)
        yield* SessionStopTree.make(sessions, jobs).stopTree(JS_PARENT_ID)
      }),
    )
    getJsControls(app).clear()
    return { op: action.op }
  })
}

export async function jobsSubagentsObserve(app: CoreApp<JobsSubagentsServices>): Promise<JobsSubagentsSnap> {
  const base = await sessionExecutionObserve(app)
  const extra = await app.run(
    Effect.gen(function* () {
      const { db } = yield* Database.Service,
        jobs = yield* Job.Service,
        store = yield* SessionStore.Service,
        exec = yield* SessionExecution.Service
      const rows = yield* db
        .select()
        .from(JobTable)
        .where(like(JobTable.id, "job_js_%"))
        .orderBy(asc(JobTable.id), asc(JobTable.notification_id))
        .all()
        .pipe(Effect.orDie)
      const jsTableRows: JsJobRowSnap[] = rows.map((r) => ({
        id: r.id,
        notificationID: r.notification_id,
        sessionID: r.session_id,
        kind: r.kind,
        status: r.status,
      }))
      const jsLiveJobs: Record<string, JsLiveJobSnap> = {}
      for (const slot of JS_JOB_SLOTS) {
        const id = jsJobId(slot),
          info = yield* jobs.get(id)
        if (info)
          jsLiveJobs[id] = {
            id: info.id,
            notificationID: info.notificationID ?? null,
            status: info.status,
            output: info.output ?? null,
            error: info.error ?? null,
          }
      }
      const jsListedJobs: JsListedJobSnap[] = (yield* jobs.backgroundJobs)
        .filter((i) => i.id.startsWith("job_js_"))
        .map((i) => ({ id: i.id, sessionID: i.sessionID, kind: i.kind, status: i.status }))
      const jsSessions: Record<string, JsSessionSnap> = {}
      for (const id of JS_SIMPLE_SESSIONS) {
        const info = yield* store.get(id),
          active = yield* exec.isActive(id)
        const inbox = yield* db
          .select({ id: SessionInboxTable.id })
          .from(SessionInboxTable)
          .where(eq(SessionInboxTable.session_id, id))
          .orderBy(asc(SessionInboxTable.enqueued_seq))
          .all()
          .pipe(Effect.orDie)
        const msgs = info ? yield* store.messages({ sessionID: id }).pipe(Effect.orElseSucceed(() => [])) : []
        jsSessions[id] = {
          exists: info !== undefined,
          active,
          inboxIds: inbox.map((r) => r.id),
          messageIds: msgs.map((m) => m.id),
        }
      }
      return { jsTableRows, jsLiveJobs, jsListedJobs, jsSessions }
    }),
  )
  return { ...base, ...extra }
}

export function jobsSubagentsChoices(
  state: JobsSubagentsState,
  snap: JobsSubagentsSnap,
  step: number,
): Choice<JobsSubagentsAction>[] {
  const out: Choice<JobsSubagentsAction>[] = [...sessionExecutionChoices(state, snap, step)]
  if (!JS_SIMPLE_SESSIONS.every((id) => snap.jsSessions[id]?.exists)) {
    out.push(choice({ op: "js:ensureTree" }, 8))
    return out
  }
  for (const slot of JS_JOB_SLOTS) {
    const live = snap.jsLiveJobs[jsJobId(slot)]
    if (!live || live.status !== "running") {
      out.push(choice({ op: "js:createJob", slot }, 4))
      if (live) out.push(choice({ op: "js:cancelJob", slot }, 2))
      continue
    }
    out.push(
      choice({ op: "js:completeJob", slot }, 3),
      choice({ op: "js:failJob", slot }, 2),
      choice({ op: "js:cancelJob", slot }, 3),
    )
  }
  out.push(
    choice({ op: "js:spawnSubagent", child: 0 }, 4),
    choice({ op: "js:spawnSubagent", child: 1 }, 3),
    choice({ op: "js:stopTree" }, 2),
  )
  return out
}

export function jobsSubagentsReply(state: JobsSubagentsState, raw: unknown) {
  const r = raw as Record<string, unknown>,
    op = String(r.op)
  if (op === "core:restart") {
    state.jsTerminal = {}
    state.jsJustStoppedTree = false
    sessionExecutionReply(state, raw)
    return
  }
  if (!JS_OPS.has(op)) {
    sessionExecutionReply(state, raw)
    return
  }
  if (op === "js:createJob") {
    state.jsJustStoppedTree = false
    assert(r.status === "running", "js.create-running", JSON.stringify(r))
    return
  }
  if (op === "js:completeJob" || op === "js:failJob") {
    if (r.skipped === true) return
    const status = r.status as Job.Status | null
    assert(
      status === "completed" || status === "error" || status === "cancelled",
      "js.finish-terminal",
      JSON.stringify(r),
    )
    if (typeof r.notificationID === "string" && status)
      state.jsTerminal[r.notificationID] = {
        id: String(r.id),
        notificationID: r.notificationID,
        status,
        output: (r.output as string | null) ?? null,
        error: (r.error as string | null) ?? null,
      }
    return
  }
  if (op === "js:cancelJob") {
    const before = r.beforeStatus as Job.Status | null,
      after = r.afterStatus as Job.Status | null
    if (before && before !== "running")
      assert(
        after === before && r.afterOutput === r.beforeOutput && r.afterError === r.beforeError,
        "js.cancel-terminal-noop",
        JSON.stringify(r),
      )
    if (typeof r.notificationID === "string" && after && after !== "running")
      state.jsTerminal[r.notificationID] = {
        id: String(r.id),
        notificationID: r.notificationID,
        status: after,
        output: (r.afterOutput as string | null) ?? null,
        error: (r.afterError as string | null) ?? null,
      }
    return
  }
  if (op === "js:spawnSubagent") {
    state.jsJustStoppedTree = false
    state.jsSubagentNotifs[String(r.notificationID)] = true
    return
  }
  if (op === "js:stopTree") {
    state.jsTerminal = {}
    state.jsJustStoppedTree = true
  }
}

export function jobsSubagentsCheck(state: JobsSubagentsState, snap: JobsSubagentsSnap) {
  sessionExecutionCheck(state, snap)
  for (const term of Object.values(state.jsTerminal)) {
    const live = snap.jsLiveJobs[term.id]
    if (live && live.notificationID === term.notificationID)
      assert(
        live.status === term.status && live.output === term.output && live.error === term.error,
        "js.terminal-immutable-live",
        JSON.stringify({ term, live }),
      )
    const row = snap.jsTableRows.find((r) => r.id === term.id && r.notificationID === term.notificationID)
    if (row) assert(row.status === term.status, "js.terminal-immutable-table", JSON.stringify({ term, row }))
  }
  for (const row of snap.jsTableRows) {
    const listed = snap.jsListedJobs.find(
      (j) => j.id === row.id && j.sessionID === row.sessionID && j.kind === row.kind && j.status === row.status,
    )
    assert(listed !== undefined, "js.table-matches-list", JSON.stringify({ row, listed: snap.jsListedJobs }))
    const live = snap.jsLiveJobs[row.id]
    if (live && live.notificationID === row.notificationID)
      assert(live.status === row.status, "js.table-matches-live", JSON.stringify({ row, live }))
  }
  if (state.jsJustStoppedTree) {
    for (const id of JS_SIMPLE_SESSIONS) {
      const s = snap.jsSessions[id]
      if (s?.exists)
        assert(!s.active && s.inboxIds.length === 0, "js.stop-tree-sessions-clean", JSON.stringify({ id, s }))
    }
    const runningLive = Object.values(snap.jsLiveJobs).filter((j) => j.status === "running")
    assert(
      runningLive.length === 0 && snap.jsTableRows.length === 0,
      "js.stop-tree-jobs-clean",
      JSON.stringify({ runningLive, rows: snap.jsTableRows }),
    )
  }
  const parent = snap.jsSessions[JS_PARENT_ID]
  if (!parent?.exists) return
  for (const notifID of Object.keys(state.jsSubagentNotifs)) {
    const count =
      parent.inboxIds.filter((x) => x === notifID).length + parent.messageIds.filter((x) => x === notifID).length
    assert(count === 1, "js.subagent-report-exact-once", JSON.stringify({ notifID, count }))
  }
}

export const jobsSubagentsHost = host<CoreApp<JobsSubagentsServices>, JobsSubagentsAction, unknown, JobsSubagentsSnap>({
  open: (_ctx: HostCtx) => openJobsSubagentsApp("jobs-subagents"),
  close: (app) => app.close(),
  act: (app, action) => jobsSubagentsAct(app, action),
  observe: (app) => jobsSubagentsObserve(app),
})

export default test({
  ...sessionExecutionSimple,
  id: "jobs-subagents-simple",
  maxSteps: 16,
  hosts: { app: jobsSubagentsHost },
  state: jobsSubagentsState,
  choices: (w) => jobsSubagentsChoices(w.state, w.snapshots.app, w.step),
  act: (w, a) => {
    w.hosts.app.send(a)
  },
  reply: (w, _sent, r) => jobsSubagentsReply(w.state, r),
  check: (w) => jobsSubagentsCheck(w.state, w.snapshots.app),
})
