import { assert, choice, host, test, type Choice, type HostCtx } from "@anomaly/tear/mbt"
import { AIError } from "@opencode/ai/effect"
import { TestLLM } from "@opencode/ai/testing"
import { Database } from "@opencode/core/database/database"
import { Job } from "@opencode/core/job"
import { JobTable } from "@opencode/core/job/sql"
import { Session } from "@opencode/core/session"
import { SessionExecution } from "@opencode/core/session/execution"
import { SessionRestart } from "@opencode/core/session/execution/restart"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionSchema } from "@opencode/core/session/schema"
import { SessionInboxTable } from "@opencode/core/session/sql"
import { SessionStopTree } from "@opencode/core/session/stop-tree"
import { SessionStore } from "@opencode/core/session/store"
import { SubagentJob } from "@opencode/core/session/subagent-job"
import { eq } from "drizzle-orm"
import { Deferred, Duration, Effect, Exit, Stream } from "effect"
import type { CoreApp } from "./harness"
import simple, {
  getJsControls,
  isJobsSubagentsAction,
  JS_CHILD_0_ID,
  JS_CHILD_1_ID,
  JS_JOB_SLOTS,
  JS_PARENT_ID,
  JS_SIMPLE_SESSIONS,
  jsChildId,
  jsJobId,
  jobsSubagentsAct,
  jobsSubagentsCheck,
  jobsSubagentsChoices,
  jobsSubagentsObserve,
  jobsSubagentsReply,
  jobsSubagentsState,
  openJobsSubagentsApp,
  startControlledJob,
  type JobsSubagentsAction,
  type JobsSubagentsServices,
  type JobsSubagentsSnap,
  type JobsSubagentsState,
  type JsChildSlot,
  type JsJobSlot,
} from "./jobs-subagents.simple.tear"
import { getSeLlm } from "./session-execution.simple.tear"

const JS_GRANDCHILD_0_ID = SessionSchema.ID.make("ses_js_gc0")
const JS_ALL_SESSIONS = [JS_PARENT_ID, JS_CHILD_0_ID, JS_CHILD_1_ID, JS_GRANDCHILD_0_ID] as const

type SubagentMode = "ok" | "error" | "cancel"

type DetailedAction =
  | JobsSubagentsAction
  | { readonly op: "js:idempotentStart"; readonly slot: JsJobSlot }
  | { readonly op: "js:progress"; readonly slot: JsJobSlot; readonly step: number }
  | { readonly op: "js:concCompleteCancel"; readonly slot: JsJobSlot }
  | { readonly op: "js:subagentOutcome"; readonly child: JsChildSlot; readonly mode: SubagentMode }
  | { readonly op: "js:heldBlockingInbox" }
  | { readonly op: "js:parentStagedRevert" }
  | { readonly op: "js:multiLevelStopTree" }
  | { readonly op: "js:suspendSubagentRestart" }

const errHttp = { url: "https://api.openai.com/v1/chat/completions", status: 400, headers: {} }
const makeNonRetryableErr = () => new AIError({ reason: new AIError.InvalidRequest({ message: "400", http: errHttp }) })

async function ensureGrandchild(app: CoreApp<JobsSubagentsServices>) {
  await app.run(
    Effect.gen(function* () {
      const sessions = yield* Session.Service,
        store = yield* SessionStore.Service
      if (!(yield* store.get(JS_GRANDCHILD_0_ID))) {
        yield* sessions.create({ id: JS_GRANDCHILD_0_ID, parentID: JS_CHILD_0_ID, title: JS_GRANDCHILD_0_ID })
      }
    }),
  )
}

const parentHasNotif = (notificationID: SessionMessage.ID) =>
  Effect.gen(function* () {
    const { db } = yield* Database.Service,
      store = yield* SessionStore.Service
    const inbox = yield* db
      .select({ id: SessionInboxTable.id })
      .from(SessionInboxTable)
      .where(eq(SessionInboxTable.session_id, JS_PARENT_ID))
      .all()
      .pipe(Effect.orDie)
    const msgs = yield* store
      .messages({ sessionID: JS_PARENT_ID })
      .pipe(Effect.orElseSucceed(() => [] as SessionMessage.Info[]))
    return inbox.some((r) => r.id === notificationID) || msgs.some((m) => m.id === notificationID)
  })

const jobRowExists = (notificationID: SessionMessage.ID) =>
  Effect.gen(function* () {
    const { db } = yield* Database.Service
    const row = yield* db
      .select({ id: JobTable.notification_id })
      .from(JobTable)
      .where(eq(JobTable.notification_id, notificationID))
      .get()
      .pipe(Effect.orDie)
    return row !== undefined
  })

const detailedHost = host<CoreApp<JobsSubagentsServices>, DetailedAction, unknown, JobsSubagentsSnap>({
  open: (_ctx: HostCtx) => {
    process.env.OPENCODE_FLAGS = "subagent_join"
    return openJobsSubagentsApp("jobs-subagents-det")
  },
  close: (app) => app.close(),
  observe: (app) => jobsSubagentsObserve(app),
  act: async (app, action) => {
    if (isJobsSubagentsAction(action)) return jobsSubagentsAct(app, action)
    const llm = getSeLlm(app)

    if (action.op === "js:idempotentStart") {
      const id = jsJobId(action.slot),
        freshNotif = SessionMessage.ID.make(app.nextId(`msg_js_idem${action.slot}`))
      const deferred = Deferred.makeUnsafe<string, Error>()
      return app.run(
        Job.Service.use((jobs) =>
          Effect.gen(function* () {
            const before = yield* jobs.get(id)
            const info = yield* jobs.start({
              id,
              type: "image",
              title: app.nextId("js-idem"),
              notificationID: freshNotif,
              background: true,
              recovery: { kind: "image", sessionID: JS_PARENT_ID, path: `/tmp/${id}.png`, model: "js-test-image" },
              run: Deferred.await(deferred),
            })
            if (info.status === "running" && info.notificationID === freshNotif) getJsControls(app).set(id, deferred)
            return {
              op: action.op,
              id,
              freshNotif,
              beforeStatus: before?.status ?? null,
              beforeNotif: before?.notificationID ?? null,
              afterStatus: info.status,
              afterNotif: info.notificationID ?? null,
            }
          }),
        ),
      )
    }

    if (action.op === "js:progress") {
      const id = jsJobId(action.slot)
      return app.run(
        Job.Service.use((jobs) =>
          Effect.gen(function* () {
            const before = yield* jobs.get(id)
            const updated = yield* jobs.progress(id, {
              progress: action.step,
              total: 10,
              message: `step-${action.step}`,
            })
            return {
              op: action.op,
              id,
              step: action.step,
              beforeStatus: before?.status ?? null,
              beforeProgress: before?.progress?.progress ?? null,
              afterStatus: updated?.status ?? null,
              afterProgress: updated?.progress?.progress ?? null,
            }
          }),
        ),
      )
    }

    if (action.op === "js:concCompleteCancel") {
      const id = jsJobId(action.slot),
        controls = getJsControls(app),
        deferred = controls.get(id)
      if (!deferred) return { op: action.op, id, skipped: true }
      controls.delete(id)
      await Promise.all([
        Promise.resolve().then(() => Deferred.doneUnsafe(deferred, Exit.succeed(`conc-${id}`))),
        app.run(Job.Service.use((jobs) => jobs.cancel(id))),
      ])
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

    if (action.op === "js:subagentOutcome") {
      const childID = jsChildId(action.child)
      const promptID = SessionMessage.ID.make(app.nextId(`msg_js_do_p${action.child}`))
      const notificationID = SessionMessage.ID.make(app.nextId(`msg_js_do_n${action.child}`))
      const marker = app.nextId(`js-dsub-${action.mode}`)
      return llm.withLock(async () => {
        llm.setOutcome("ok")
        if (action.mode === "error")
          llm.setResponder((req) =>
            JSON.stringify(req.messages).includes(marker)
              ? Stream.fail(makeNonRetryableErr())
              : TestLLM.text("js-ok", "js-ok"),
          )
        if (action.mode === "cancel")
          llm.setResponder((req) =>
            JSON.stringify(req.messages).includes(marker) ? Stream.never : TestLLM.text("js-ok", "js-ok"),
          )
        try {
          return await app.run(
            Effect.gen(function* () {
              const sessions = yield* Session.Service,
                jobs = yield* Job.Service,
                exec = yield* SessionExecution.Service
              yield* sessions.prompt({
                sessionID: childID,
                id: promptID,
                text: marker,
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
                  description: marker,
                },
                { notificationID },
              )
              if (action.mode === "cancel") {
                for (let i = 0; i < 60; i += 1) {
                  if (yield* exec.isActive(childID)) break
                  yield* Effect.sleep(Duration.millis(5))
                }
                llm.setResponder(undefined)
                yield* jobs.cancel(childID)
              }
              yield* jobs.wait({ id: childID, timeout: 5_000 })
              yield* exec.awaitIdle(childID)
              yield* exec.awaitIdle(JS_PARENT_ID)
              return {
                op: action.op,
                mode: action.mode,
                notificationID,
                parentHasReport: yield* parentHasNotif(notificationID),
                jobRowExists: yield* jobRowExists(notificationID),
              }
            }),
          )
        } finally {
          llm.setResponder(undefined)
        }
      })
    }

    if (action.op === "js:heldBlockingInbox") {
      await ensureGrandchild(app)
      const blockingID = SessionMessage.ID.make(app.nextId("msg_js_gc_blk"))
      const childPromptID = SessionMessage.ID.make(app.nextId("msg_js_c0_hp"))
      const notificationID = SessionMessage.ID.make(app.nextId("msg_js_c0_hn"))
      return llm.withLock(async () => {
        llm.setResponder(undefined)
        llm.setOutcome("ok")
        return app.run(
          Effect.gen(function* () {
            const sessions = yield* Session.Service,
              jobs = yield* Job.Service,
              exec = yield* SessionExecution.Service
            yield* sessions.prompt({
              sessionID: JS_GRANDCHILD_0_ID,
              id: blockingID,
              text: "js-gc-block",
              delivery: "queue",
              resume: false,
            })
            yield* sessions.prompt({
              sessionID: JS_CHILD_0_ID,
              id: childPromptID,
              text: "js-c0-held",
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
                description: "js-c0-held",
              },
              { notificationID },
            )
            for (let i = 0; i < 60; i += 1) {
              if ((yield* exec.isActive(JS_CHILD_0_ID)) || (yield* jobs.subagentAfterSeq(JS_CHILD_0_ID)) !== undefined)
                break
              yield* Effect.sleep(Duration.millis(5))
            }
            yield* exec.awaitIdle(JS_CHILD_0_ID)
            const liveWhileBlocked = yield* jobs.get(JS_CHILD_0_ID)
            const afterSeq = yield* jobs.subagentAfterSeq(JS_CHILD_0_ID)
            const sawWhileBlocked = yield* parentHasNotif(notificationID)
            yield* sessions.cancelInbox({ sessionID: JS_GRANDCHILD_0_ID, inboxID: blockingID })
            yield* jobs.wait({ id: JS_CHILD_0_ID, timeout: 5_000 })
            yield* exec.awaitIdle(JS_CHILD_0_ID)
            yield* exec.awaitIdle(JS_PARENT_ID)
            return {
              op: action.op,
              notificationID,
              statusWhileBlocked: liveWhileBlocked?.status ?? null,
              hasAfterSeq: afterSeq !== undefined,
              sawWhileBlocked,
              sawAfterUnblock: yield* parentHasNotif(notificationID),
              jobRowExists: yield* jobRowExists(notificationID),
            }
          }),
        )
      })
    }

    if (action.op === "js:parentStagedRevert") {
      const seedID = SessionMessage.ID.make(app.nextId("msg_js_rev_seed"))
      const childPromptID = SessionMessage.ID.make(app.nextId("msg_js_rev_cp"))
      const notificationID = SessionMessage.ID.make(app.nextId("msg_js_rev_cn"))
      return llm.withLock(async () => {
        llm.setResponder(undefined)
        llm.setOutcome("ok")
        return app.run(
          Effect.gen(function* () {
            const sessions = yield* Session.Service,
              jobs = yield* Job.Service,
              exec = yield* SessionExecution.Service,
              store = yield* SessionStore.Service,
              { db } = yield* Database.Service
            const initialMsgs = yield* store
              .messages({ sessionID: JS_PARENT_ID })
              .pipe(Effect.orElseSucceed(() => [] as SessionMessage.Info[]))
            if (initialMsgs.length === 0) {
              yield* sessions.prompt({
                sessionID: JS_PARENT_ID,
                id: seedID,
                text: "js-rev-seed",
                delivery: "steer",
                resume: true,
              })
              yield* exec.awaitIdle(JS_PARENT_ID)
            }
            const msgs = yield* store
              .messages({ sessionID: JS_PARENT_ID })
              .pipe(Effect.orElseSucceed(() => [] as SessionMessage.Info[]))
            yield* sessions.revert.stage({
              sessionID: JS_PARENT_ID,
              messageID: msgs[msgs.length - 1]!.id,
              files: false,
            })
            yield* sessions.prompt({
              sessionID: JS_CHILD_1_ID,
              id: childPromptID,
              text: "js-c1-rev",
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
                description: "js-c1-rev",
              },
              { notificationID },
            )
            yield* jobs.wait({ id: JS_CHILD_1_ID, timeout: 5_000 })
            yield* exec.awaitIdle(JS_CHILD_1_ID)
            const activeDuring = yield* exec.isActive(JS_PARENT_ID)
            const inboxDuring = yield* db
              .select({ id: SessionInboxTable.id, wake: SessionInboxTable.wake_on_restart })
              .from(SessionInboxTable)
              .where(eq(SessionInboxTable.id, notificationID))
              .get()
              .pipe(Effect.orDie)
            const rowDuring = yield* jobRowExists(notificationID)
            yield* sessions.revert.clear(JS_PARENT_ID)
            yield* sessions.resume(JS_PARENT_ID)
            yield* exec.awaitIdle(JS_PARENT_ID)
            return {
              op: action.op,
              notificationID,
              activeDuring,
              inInboxDuring: inboxDuring !== undefined,
              wakeDuring: inboxDuring?.wake ?? null,
              rowDuring,
              sawAfterClear: yield* parentHasNotif(notificationID),
            }
          }),
        )
      })
    }

    if (action.op === "js:multiLevelStopTree") {
      await ensureGrandchild(app)
      const gcNotif = SessionMessage.ID.make(app.nextId("msg_js_gc_job"))
      return llm.withLock(async () => {
        await startControlledJob(app, jsJobId(2), JS_GRANDCHILD_0_ID, gcNotif, app.nextId("js-gc-stop"))
        const seedIds: SessionMessage.ID[] = []
        const res = await app.run(
          Effect.gen(function* () {
            const sessions = yield* Session.Service,
              jobs = yield* Job.Service,
              exec = yield* SessionExecution.Service,
              { db } = yield* Database.Service
            for (const target of [JS_PARENT_ID, JS_CHILD_0_ID, JS_GRANDCHILD_0_ID] as const) {
              const sid = SessionMessage.ID.make(app.nextId("msg_js_3s"))
              seedIds.push(sid)
              yield* sessions
                .prompt({ sessionID: target, id: sid, text: "js-3stop", delivery: "queue", resume: false })
                .pipe(Effect.ignore)
            }
            yield* SessionStopTree.make(sessions, jobs).stopTree(JS_PARENT_ID)
            let remainingActive = 0,
              remainingSeededInbox = 0
            for (const target of JS_ALL_SESSIONS) {
              if (yield* exec.isActive(target)) remainingActive += 1
              const rows = yield* db
                .select({ id: SessionInboxTable.id })
                .from(SessionInboxTable)
                .where(eq(SessionInboxTable.session_id, target))
                .all()
                .pipe(Effect.orDie)
              remainingSeededInbox += rows.filter((r) => seedIds.includes(r.id)).length
            }
            return {
              op: action.op,
              remainingActive,
              remainingSeededInbox,
              gcJobStillInDb: yield* jobRowExists(gcNotif),
            }
          }),
        )
        getJsControls(app).clear()
        return res
      })
    }

    // js:suspendSubagentRestart
    const promptID = SessionMessage.ID.make(app.nextId("msg_js_sr_p"))
    const notificationID = SessionMessage.ID.make(app.nextId("msg_js_sr_n"))
    const marker = app.nextId("js-susp-sub")
    return llm.withLock(async () => {
      const entered = Deferred.makeUnsafe<void>()
      llm.setResponder((req) =>
        JSON.stringify(req.messages).includes(marker)
          ? Stream.unwrap(Deferred.succeed(entered, undefined).pipe(Effect.ignore, Effect.as(Stream.never)))
          : TestLLM.text("js-ok", "js-ok"),
      )
      const before = await app.run(
        Effect.gen(function* () {
          const sessions = yield* Session.Service,
            jobs = yield* Job.Service,
            exec = yield* SessionExecution.Service,
            store = yield* SessionStore.Service
          yield* sessions.prompt({
            sessionID: JS_CHILD_0_ID,
            id: promptID,
            text: marker,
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
              description: marker,
            },
            { notificationID },
          )
          yield* Deferred.await(entered).pipe(Effect.timeoutOption(Duration.seconds(5)))
          const live = yield* jobs.get(JS_CHILD_0_ID)
          const suspended = yield* store.listSuspended()
          return { jobRunning: live?.status === "running", claimed: suspended.includes(JS_CHILD_0_ID) }
        }),
      )
      await app.restart()
      llm.setResponder(undefined)
      llm.setOutcome("ok")
      const after = await app.run(
        Effect.gen(function* () {
          const restart = yield* SessionRestart.Service,
            exec = yield* SessionExecution.Service,
            store = yield* SessionStore.Service
          yield* restart.resumeSuspendedSessions
          for (const id of [JS_CHILD_0_ID, JS_PARENT_ID] as const) {
            for (let i = 0; i < 80; i += 1) {
              if ((yield* exec.isActive(id)) || !(yield* store.listSuspended()).includes(id)) break
              yield* Effect.sleep(Duration.millis(5))
            }
            yield* exec.awaitIdle(id)
          }
          return {
            childIdle: !(yield* exec.isActive(JS_CHILD_0_ID)),
            parentHasReport: yield* parentHasNotif(notificationID),
            jobRowExists: yield* jobRowExists(notificationID),
          }
        }),
      )
      return { op: action.op, gen: app.generation, notificationID, ...before, ...after }
    })
  },
})

export default test({
  ...simple,
  id: "jobs-subagents-detailed",
  maxSteps: 28,
  concurrency: 2,
  hosts: { app: detailedHost },
  state: (): JobsSubagentsState => jobsSubagentsState(),
  choices: (w): Choice<DetailedAction>[] => {
    const out: Choice<DetailedAction>[] = [...jobsSubagentsChoices(w.state, w.snapshots.app, w.step)]
    if (!JS_SIMPLE_SESSIONS.every((id) => w.snapshots.app.jsSessions[id]?.exists)) return out
    for (const slot of JS_JOB_SLOTS) {
      const live = w.snapshots.app.jsLiveJobs[jsJobId(slot)]
      if (live?.status === "running") {
        out.push(
          choice({ op: "js:idempotentStart", slot }, 3),
          choice({ op: "js:progress", slot, step: (w.step % 9) + 1 }, 3),
          choice({ op: "js:concCompleteCancel", slot }, 3),
        )
      } else if (live) {
        out.push(choice({ op: "js:progress", slot, step: 7 }, 2))
      }
    }
    out.push(
      choice({ op: "js:subagentOutcome", child: 0, mode: "ok" }, 3),
      choice({ op: "js:subagentOutcome", child: 1, mode: "error" }, 3),
      choice({ op: "js:subagentOutcome", child: 0, mode: "cancel" }, 3),
      choice({ op: "js:heldBlockingInbox" }, 3),
      choice({ op: "js:parentStagedRevert" }, 3),
      choice({ op: "js:multiLevelStopTree" }, 2),
      choice({ op: "js:suspendSubagentRestart" }, 2),
    )
    return out
  },
  act: (w, a) => {
    w.hosts.app.send(a)
  },
  reply: (w, sent, raw) => {
    if (isJobsSubagentsAction(sent.action)) {
      jobsSubagentsReply(w.state, raw)
      // Under concurrency: 2, a concurrent createJob can legitimately race with stopTree.
      if (sent.action.op === "js:stopTree") w.state.jsJustStoppedTree = false
      return
    }
    const r = raw as Record<string, unknown>,
      op = String(r.op)
    if (op === "js:idempotentStart") {
      if (r.beforeStatus === "running" && r.afterStatus === "running") {
        assert(r.afterNotif === r.beforeNotif, "js.idempotent-start-preserves-running", JSON.stringify(r))
      }
      return
    }
    if (op === "js:progress") {
      if (r.beforeStatus && r.beforeStatus !== "running") {
        assert(
          r.afterStatus === null || (r.afterStatus === r.beforeStatus && r.afterProgress === r.beforeProgress),
          "js.progress-terminal-noop",
          JSON.stringify(r),
        )
      } else if (r.beforeStatus === "running" && r.afterStatus === "running") {
        assert(r.afterProgress === r.step, "js.progress-updates-running", JSON.stringify(r))
      }
      return
    }
    if (op === "js:concCompleteCancel") {
      if (r.skipped === true) return
      const status = r.status as Job.Status | null
      assert(status === "completed" || status === "cancelled", "js.conc-complete-or-cancel", JSON.stringify(r))
      if (typeof r.notificationID === "string" && status) {
        w.state.jsTerminal[r.notificationID] = {
          id: String(r.id),
          notificationID: r.notificationID,
          status,
          output: (r.output as string | null) ?? null,
          error: (r.error as string | null) ?? null,
        }
      }
      return
    }
    if (op === "js:subagentOutcome") {
      assert(r.parentHasReport === true && r.jobRowExists === false, "js.subagent-outcome-reported", JSON.stringify(r))
      w.state.jsSubagentNotifs[String(r.notificationID)] = true
      return
    }
    if (op === "js:heldBlockingInbox") {
      assert(
        r.statusWhileBlocked === "running" &&
          r.hasAfterSeq === true &&
          r.sawWhileBlocked === false &&
          r.sawAfterUnblock === true &&
          r.jobRowExists === false,
        "js.held-subagent-recheck-on-cancel-inbox",
        JSON.stringify(r),
      )
      w.state.jsSubagentNotifs[String(r.notificationID)] = true
      return
    }
    if (op === "js:parentStagedRevert") {
      assert(
        r.activeDuring === false &&
          r.inInboxDuring === true &&
          r.wakeDuring === false &&
          r.rowDuring === false &&
          r.sawAfterClear === true,
        "js.parent-staged-revert-holds-report",
        JSON.stringify(r),
      )
      w.state.jsSubagentNotifs[String(r.notificationID)] = true
      return
    }
    if (op === "js:multiLevelStopTree") {
      assert(
        r.remainingActive === 0 && r.remainingSeededInbox === 0 && r.gcJobStillInDb === false,
        "js.3level-stop-tree-clean",
        JSON.stringify(r),
      )
      w.state.jsTerminal = {}
      return
    }
    if (op === "js:suspendSubagentRestart") {
      jobsSubagentsReply(w.state, { op: "core:restart", gen: r.gen })
      assert(
        r.jobRunning === true &&
          r.claimed === true &&
          r.childIdle === true &&
          r.parentHasReport === true &&
          r.jobRowExists === false,
        "js.suspend-subagent-restart-recovered",
        JSON.stringify(r),
      )
      w.state.jsSubagentNotifs[String(r.notificationID)] = true
    }
  },
  check: (w) => jobsSubagentsCheck(w.state, w.snapshots.app),
})
