export * as CodeModeJob from "./job.js"

import { Identifier } from "@opencode/schema/identifier"
import { Cause, Context, Deferred, Duration, Effect, Exit, Option, type Scope, Semaphore } from "effect"
import { extension } from "mime-types"
import { Flag } from "../flag.js"
import { Job } from "../job.js"
import { Permission } from "../permission.js"
import { CodeModeAgents } from "./agents.js"
import { CodeModeJobRun } from "./job-run.js"
import { CodeModeRepl } from "./repl.js"
import { CodeModeTool } from "./tool.js"
import { BackgroundResult } from "../session/background-result.js"
import type { Session } from "../session.js"
import { SessionMessage } from "../session/message.js"
import type { SessionSchema } from "../session/schema.js"
import type { Tool } from "../tool.js"
import { ToolOutput } from "../tool-output.js"

export function notice(job: Pick<Job.Info, "id" | "status" | "output" | "error">) {
  const state = job.status === "running" ? "cancelled" : job.status
  const body = job.status === "running" ? "Interrupted by server restart." : (job.output ?? job.error ?? state)
  return {
    description: "Script",
    text: BackgroundResult.render(`kind="codemode" id="${job.id}" state="${state}"`, body),
    metadata: { source: "codemode", jobID: job.id, state },
  }
}

/** What a script that moved to the background reports on its call, before its result arrives as a notice. */
export const backgrounded = (id: string) => `Script ${id} is still running; its result will arrive in this session.`

/**
 * The notice ID for a run that no restart can resume: the run's own ascending ID behind `msg_`, so it sorts with the
 * session's messages and a later boot reuses it. A job's run ID is `cm_` or `cmr_` + `Identifier.ascending()`.
 */
export const noticeID = (runID: string) => SessionMessage.ID.make(`msg_${runID.replace(/^cmr?_/, "")}`)

type Execute = (context: Tool.Context) => Effect.Effect<Tool.NormalizedResult, Tool.Error>
/** The execute call's own `timeout` and `background` inputs. */
export type Options = { readonly timeout?: number; readonly background?: boolean }
type Run = (context: Tool.Context, execute: Execute, options?: Options) => ReturnType<Execute>

/** Only a session drain can hand off work and report its result. */
export const Current = Context.Reference<Run | undefined>("@opencode/CodeModeJob", { defaultValue: () => undefined })

const RunID = CodeModeJobRun.RunID

// A result's files cannot reach the model as text, so each is saved and named in the output, where its notice
// passes the paths on.
const saveFiles = (output: ToolOutput.Interface, content: ReadonlyArray<Tool.Content>) =>
  Effect.forEach(
    content.filter((part) => part.type === "file"),
    (file) => {
      const prefix = `data:${file.mime};base64,`
      if (!file.uri.startsWith(prefix)) return Effect.succeed(file.uri)
      const ext = extension(file.mime)
      return output
        .save(Buffer.from(file.uri.slice(prefix.length), "base64"), ext ? `.${ext}` : "")
        .pipe(Effect.catchDefect(() => Effect.succeed(`Could not save ${file.mime} attachment.`)))
    },
  )

// Runs an execute call and turns its exit into the job's output, bounding what the step itself would.
const finish = (
  id: string,
  execute: Effect.Effect<Tool.NormalizedResult, Tool.Error>,
  output: ToolOutput.Interface,
  result: Deferred.Deferred<Tool.NormalizedResult, Tool.Error>,
  background: boolean,
) =>
  // Uninterruptible so closing the job's scope always settles `result`: a blocked call must never wait on a value its
  // interrupted run can no longer report. Only the step itself is interruptible.
  Effect.uninterruptibleMask((restore) =>
    Effect.gen(function* () {
      const exit = yield* restore(execute).pipe(
        Effect.provideService(Job.BlockingParent, id),
        Effect.provideService(RunID, id),
        Effect.provideService(CodeModeJobRun.Background, background),
        Effect.interruptible,
        Effect.exit,
      )
      // With one text part, bounding the result gives the same text as bounding the body, so the full output
      // is saved once and the step's own truncation keeps the bounded result.
      const single =
        Exit.isSuccess(exit) &&
        exit.value.metadata?.truncated === undefined &&
        exit.value.content.filter((part) => part.type === "text").length === 1
      const bounded = single ? Exit.succeed(yield* output.truncate(exit.value)) : exit
      yield* Deferred.done(result, bounded)
      if (Exit.isFailure(exit) && Cause.hasInterruptsOnly(exit.cause)) {
        // A handoff that saved this script leaves it to the next server, which resumes it and reports how it ended.
        // Settling the job here would publish it as cancelled while this server is still up. Parking only returns when
        // a failed handoff released the job, since a stop of this server's own interrupts the parking fiber; no next
        // server will report this script, so settle it as failed rather than leaving its notice to a restart.
        yield* restore(CodeModeTool.parkSaved(id))
        return yield* Effect.fail(new Error("Interrupted by server restart."))
      }
      const text = Exit.isFailure(bounded) ? Cause.pretty(bounded.cause) : ToolOutput.textOf(bounded.value.content)
      const body = single ? text : yield* ToolOutput.truncateText(output, text)
      const paths = Exit.isSuccess(bounded) ? yield* saveFiles(output, bounded.value.content) : []
      const reported = paths.length === 0 ? body : `${body}\n${paths.join("\n")}`
      if (Exit.isFailure(exit) || exit.value.metadata?.error === true) return yield* Effect.fail(new Error(reported))
      return reported
    }),
  )

/** The deliveries a session's settled jobs are writing, so a wait sees a notice without polling the job table. */
const deliveries = new Map<SessionSchema.ID, Set<Deferred.Deferred<void>>>()

/**
 * Waits for a script's notice to be admitted, and says whether the session had a delivery to wait for. A job settles
 * before its delivery runs, so the outbox row alone cannot tell an `agent()` wait that the script's result reached
 * the child.
 */
export const waitBackground = (sessionID: SessionSchema.ID): Effect.Effect<boolean> =>
  Effect.suspend(() => {
    const active = deliveries.get(sessionID)
    if (!active || active.size === 0) return Effect.succeed(false)
    return Effect.forEach([...active], (done) => Deferred.await(done), {
      concurrency: "unbounded",
      discard: true,
    }).pipe(Effect.as(true))
  })

// Waits for a background job to settle and tells the session how its script ended.
const deliver = (input: {
  readonly id: string
  readonly jobs: Job.Interface
  readonly synthetic: Session.Interface["synthetic"]
  readonly sessionID: SessionSchema.ID
  readonly notificationID: SessionMessage.ID
  readonly worker: boolean
  /**
   * Whether the session this script ran for was torn down, so its notice must not wake anything. A resumed job reads
   * the persisted marker: no worker is open yet at boot, so the in-process handle set cannot tell a torn-down worker
   * from one waiting for this notice.
   */
  readonly closed: Effect.Effect<boolean>
  readonly scope: Scope.Scope
  readonly repl?: CodeModeRepl.Interface
}) => {
  // Registered before the fork: a job that already settled, or was cancelled, completes synchronously inside
  // forkIn, so an entry added after it would leave a dead one that waitBackground waits on forever.
  const done = Deferred.makeUnsafe<void>()
  const active = deliveries.get(input.sessionID) ?? new Set<Deferred.Deferred<void>>()
  active.add(done)
  deliveries.set(input.sessionID, active)
  return Effect.gen(function* () {
    const { info } = yield* input.jobs.wait({ id: input.id })
    // Session removal or worker teardown cancels the job and removes its outbox row. A quiet cancel maps its info to
    // none; a caller cancel is reported here like any other outcome, while a teardown cancel stays silent so it does
    // not wake the session it interrupted.
    if (!info || (info.status === "cancelled" && !(yield* input.jobs.isCancelled(input.id)))) return
    if (CodeModeAgents.isStopping(input.sessionID) || (yield* input.closed)) {
      yield* input.jobs.completeBackground(input.notificationID)
      return
    }
    const message = notice(info)
    yield* input
      .synthetic({
        id: input.notificationID,
        sessionID: input.sessionID,
        ...message,
        ...(input.worker ? { resume: false } : {}),
      })
      .pipe(Effect.catchTag("Session.NotFoundError", () => Effect.void))
    yield* input.jobs.completeBackground(input.notificationID)
  }).pipe(
    Effect.interruptible,
    Effect.ensuring(
      Effect.sync(() => {
        input.repl?.unmarkBackground(input.id)
        active.delete(done)
        if (active.size === 0 && deliveries.get(input.sessionID) === active) deliveries.delete(input.sessionID)
        Deferred.doneUnsafe(done, Exit.void)
      }),
    ),
    Effect.forkIn(input.scope, { startImmediately: true }),
    Effect.asVoid,
  )
}

/**
 * Resumes a suspended execute call after a restart as the job that was running it. The job keeps its ID and outbox row,
 * so its result arrives as the script's normal background notice. `started` marks the call as moved to the background
 * before any result can be delivered. `worker` comes from the session's persisted marker, since no worker is open yet
 * at boot.
 */
export const resume = Effect.fnUntraced(function* (input: {
  readonly jobs: Job.Interface
  readonly notices: Pick<Session.Interface, "synthetic">
  readonly output: ToolOutput.Interface
  readonly scope: Scope.Scope
  readonly background: Job.Background
  readonly sessionID: SessionSchema.ID
  readonly worker: boolean
  /** Whether the session's persisted marker says its worker was torn down; see `deliver`. */
  readonly closed: Effect.Effect<boolean>
  readonly execute: Effect.Effect<Tool.NormalizedResult, Tool.Error>
  readonly started: Effect.Effect<void>
  readonly repl?: CodeModeRepl.Interface
}) {
  const result = yield* Deferred.make<Tool.NormalizedResult, Tool.Error>()
  input.repl?.markBackground(input.sessionID, input.background.id)
  yield* input.jobs.start({
    id: input.background.id,
    type: "codemode",
    title: "Code Mode script",
    recovery: input.background.recovery,
    notificationID: input.background.notificationID,
    background: true,
    run: finish(
      input.background.id,
      input.execute,
      input.output,
      result,
      input.background.recovery.kind === "codemode" && input.background.recovery.background === true,
    ),
  })
  yield* input.started
  yield* deliver({
    id: input.background.id,
    jobs: input.jobs,
    synthetic: input.notices.synthetic,
    sessionID: input.sessionID,
    notificationID: input.background.notificationID,
    worker: input.worker,
    closed: input.closed,
    scope: input.scope,
    repl: input.repl,
  })
})

export const make = Effect.fnUntraced(function* (
  jobs: Job.Interface,
  synthetic: Session.Interface["synthetic"],
  scope: Scope.Scope,
) {
  // A custom session runner can drain without installing the Location's tool services.
  const services = Option.all({
    flags: yield* Effect.serviceOption(Flag.Service),
    output: yield* Effect.serviceOption(ToolOutput.Service),
  })
  if (Option.isNone(services)) return
  const { flags, output } = services.value
  const repl = Option.getOrUndefined(yield* Effect.serviceOption(CodeModeRepl.Service))
  const permission = Option.getOrUndefined(yield* Effect.serviceOption(Permission.Service))

  return Effect.fn("CodeModeJob.execute")(function* (context: Tool.Context, execute: Execute, options?: Options) {
    const id = `cm_${Identifier.ascending()}`
    const sessionID = context.sessionID
    const worker = CodeModeAgents.isOpenWorker(sessionID)
    const result = yield* Deferred.make<Tool.NormalizedResult, Tool.Error>()
    const detached = yield* Deferred.make<void>()
    const progress = Semaphore.makeUnsafe(1)
    return yield* Effect.uninterruptibleMask((restore) =>
      Effect.gen(function* () {
        yield* context.progress({ background: true })
        const startedBackground = options?.background === true
        yield* jobs.start({
          id,
          type: "codemode",
          title: "Code Mode script",
          recovery: { kind: "codemode", sessionID, jobID: id, ...(startedBackground ? { background: true } : {}) },
          run: finish(
            id,
            execute({
              ...context,
              // A stop belongs to the step that made the call, so it no longer reaches a script in the background.
              cancel: context.cancel
                ? Effect.raceFirst(
                    // First, so it also wins when the script starts listening only after the stop.
                    Deferred.await(detached).pipe(Effect.as(false)),
                    Effect.as(context.cancel, true),
                  ).pipe(Effect.flatMap((stopped) => (stopped ? Effect.void : Effect.never)))
                : undefined,
              progress: (update) =>
                progress.withPermit(
                  Deferred.isDone(detached).pipe(
                    // The background flag tells clients this script can move to the background.
                    Effect.flatMap((done) => (done ? Effect.void : context.progress({ ...update, background: true }))),
                  ),
                ),
            }),
            output,
            result,
            startedBackground,
          ),
        })
        const timeoutMs = Math.min(options?.timeout ?? CodeModeTool.DEFAULT_TIMEOUT_MS, CodeModeTool.MAX_TIMEOUT_MS)
        const timeout = Duration.millis(timeoutMs)
        const hasPending = () =>
          permission === undefined
            ? Effect.succeed(false)
            : permission
                .forSession(sessionID)
                .pipe(Effect.map((requests) => requests.some((request) => request.source?.id === context.id)))
        // Don't auto-background while this script is waiting on a user permission prompt; check again next window.
        const waitForTimeout = Effect.gen(function* () {
          do {
            yield* Effect.sleep(timeout)
          } while (yield* hasPending())
          return Option.none()
        })
        const blocked = options?.background
          ? Option.none()
          : yield* restore(
              Effect.raceFirst(jobs.block({ id, sessionID }).pipe(Effect.map(Option.some)), waitForTimeout),
            ).pipe(
              // A saved script's job belongs to the next server; only an unsaved one is cancelled with this step.
              Effect.onInterrupt(() => (CodeModeTool.savedRun(id) ? Effect.void : jobs.cancel(id))),
            )
        if (Option.isSome(blocked) && blocked.value?.type === "finished") {
          // A cancelled job's run ends interrupted, so waiting on its result would return work this stop cancelled.
          if (blocked.value.info.status === "cancelled") return yield* Effect.interrupt
          return yield* restore(Deferred.await(result))
        }
        const job = yield* jobs.background(id)
        if (!job?.notificationID) return yield* Effect.interrupt
        if (repl !== undefined && (yield* flags.enabled("codemode_repl"))) repl.markBackground(sessionID, id)
        // Drain the last progress publication before the tool row becomes terminal.
        yield* progress.withPermit(Deferred.succeed(detached, undefined))
        yield* deliver({
          id,
          jobs,
          synthetic,
          sessionID,
          notificationID: job.notificationID,
          worker,
          closed: Effect.sync(() => worker && !CodeModeAgents.isOpenWorker(sessionID)),
          scope,
          repl,
        })
        const status = options?.background
          ? `Script ${id} started in the background.`
          : Option.isSome(blocked)
            ? `Script ${id} was moved to the background.`
            : `Script ${id} is still running after ${CodeModeTool.formatTimeout(timeoutMs)} and moved to the background.`
        const waiting = (yield* hasPending())
          ? " It is waiting for user approval on a pending permission prompt; don't cancel it or work around it."
          : ""
        const text = `${status} You'll be notified when it finishes. Don't poll, sleep, or run it again.${waiting}`
        return {
          content: [{ type: "text" as const, text }],
          output: { output: text, toolCalls: [], files: [] },
          metadata: { jobID: id },
        }
      }),
    )
  }) satisfies Run
})
