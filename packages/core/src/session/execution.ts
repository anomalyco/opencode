export * as SessionExecution from "./execution.js"

import { Cause, Clock, Context, Deferred, Effect, Exit, Layer } from "effect"
import { Bus } from "../bus.js"
import { CodeModeJob } from "../codemode/job.js"
import { Database } from "../database/database.js"
import { OwnershipLost } from "../database/write-fence.js"
import { ExecutionLease } from "./execution/lease.js"
import { Job } from "../job.js"
import { Instance } from "../instance/service.js"
import { SessionBackground } from "./background.js"
import { SessionCompaction } from "./compaction.js"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { SessionDoorbell } from "./doorbell.js"
import { SessionEvent } from "./event.js"
import { SessionInbox } from "./inbox.js"
import { SubagentReport } from "./execution/subagent-report.js"
import { SessionProjector } from "./projector.js"
import { SessionRunCoordinator } from "./run-coordinator.js"
import { SessionRunner } from "./runner/index.js"
import { SessionSchema } from "./schema.js"
import { SessionStopTree } from "./stop-tree.js"
import { SessionStore } from "./store.js"
import { SessionSynthetic } from "./synthetic.js"
import { toSessionError } from "./to-session-error.js"

export interface Interface {
  /** Snapshots active execution owned by this process. */
  readonly active: Effect.Effect<ReadonlySet<SessionSchema.ID>>
  /** Checks process-local ownership, including interruption cleanup and terminal settlement. */
  readonly isActive: (sessionID: SessionSchema.ID) => Effect.Effect<boolean>
  /**
   * Starts execution while idle or joins the active execution. `continued` picks up a turn a
   * restart interrupted, so queued prompts keep waiting until that turn ends.
   */
  readonly resume: (
    sessionID: SessionSchema.ID,
    options?: { readonly continued?: boolean },
  ) => Effect.Effect<void, SessionRunner.RunError>
  /**
   * Rings the Session's doorbell for newly recorded work, then pokes it. Repeated wakeups may
   * coalesce. Callers whose admission already rang the doorbell in its own transaction poke instead.
   */
  readonly wake: (sessionID: SessionSchema.ID) => Effect.Effect<void>
  /** Starts a drain if the Session's doorbell rings and nothing is draining it. Never rings. */
  readonly poke: (sessionID: SessionSchema.ID) => Effect.Effect<void>
  /**
   * Interrupt active work owned by this process, silencing its doorbell even when idle. Nothing
   * revives afterwards unless `resume` finds control work to continue and rings the doorbell; once
   * rung, queued prompts drain in normal order after that work finishes. Resolves once the interruption
   * is accepted; cleanup settles asynchronously in the execution fiber. Returns whether an active
   * execution was interrupted. Compose with `awaitIdle` when settlement matters.
   */
  readonly interrupt: (
    sessionID: SessionSchema.ID,
    options?: {
      readonly resume?: boolean
    },
  ) => Effect.Effect<boolean>
  /** Resolves once this process owns no active execution for the Session. Returns immediately when idle and never starts work. */
  readonly awaitIdle: (sessionID: SessionSchema.ID) => Effect.Effect<void>
  /** Rechecks a held subagent report after blocking work settles or is cancelled. */
  readonly recheckSubagent?: (
    sessionID: SessionSchema.ID,
    options?: { readonly restart?: boolean; readonly poke?: () => boolean },
  ) => Effect.Effect<void>
  /** Clears a ringing doorbell when the inbox has nothing drainable left. */
  readonly silenceIdle?: (sessionID: SessionSchema.ID) => Effect.Effect<boolean>
  /** Rechecks every held subagent report after blocking inbox work is cancelled. */
  readonly recheckSubagentReports?: () => Effect.Effect<void>
  /**
   * Restores held-report bookkeeping for a rehydrated unclaimed subagent row after restart.
   * Global rechecks skip the entry until `recheckSubagent(sessionID, { restart: true })` runs.
   */
  readonly restoreHeldSubagent?: (sessionID: SessionSchema.ID, afterSeq?: number) => Effect.Effect<void>
  /** Stops a cancelled idle held subagent's tree and optionally delivers its cancelled report. */
  readonly cancelIdleSubagent?: (
    sessionID: SessionSchema.ID,
    stop: Effect.Effect<void>,
    options: { readonly report: boolean },
  ) => Effect.Effect<void>
}

/** Routes execution from a Session ID to its selected instance's runner. */
export class Service extends Context.Service<Service, Interface>()("@opencode/SessionExecution") {}

type InterruptReason = "user" | "shutdown"

/** Rolls back `Execution.Started` when a stop silenced the doorbell before the start could take it. */
class Silenced {
  readonly _tag = "Silenced" as const
}

export function terminal(exit: Exit.Exit<void, SessionRunner.RunError>, reason?: InterruptReason) {
  if (Exit.isSuccess(exit)) return { type: "succeeded" as const }
  if (Cause.hasInterrupts(exit.cause)) return { type: "interrupted" as const, reason: reason ?? "shutdown" }
  return { type: "failed" as const, error: toSessionError(Cause.squash(exit.cause)) }
}

/** Process-local execution: drains run in this process using the selected instance. */
export const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const store = yield* SessionStore.Service
    const instances = yield* Instance.Service
    const bus = yield* Bus.Service
    const jobs = yield* Job.Service
    const inbox = yield* SessionInbox.Service
    const scope = yield* Effect.scope
    const db = (yield* Database.Service).db
    const logLifecycle = <A>(sessionID: SessionSchema.ID, effect: Effect.Effect<A>) =>
      effect.pipe(
        Effect.tapCause((cause) =>
          Cause.hasInterruptsOnly(cause)
            ? Effect.void
            : Effect.logError("Failed to publish Session execution lifecycle", cause).pipe(
                Effect.annotateLogs({ sessionID }),
              ),
        ),
      )
    const reportLifecycle = <A>(sessionID: SessionSchema.ID, effect: Effect.Effect<A>) =>
      logLifecycle(sessionID, effect).pipe(Effect.asVoid)
    // Write-ahead claim: starting records the durable intent that a turn is in flight, in the same
    // transaction as the started event, and moves the doorbell into it. Terminals release it —
    // except shutdown interruption, which preserves the claim so the next server start resumes the
    // turn. A claim that survives with no terminal is the signature of a process that died without
    // teardown (crash, SIGKILL, eviction); recovery is a property of the database, never of a
    // shutdown hook that may not run. An unforced start with nothing to take was silenced by a
    // stop: it rolls back and publishes nothing.
    // A start that a stop overtook (`live` is false) takes nothing: the doorbell belongs to the
    // stop, and settlement reads it for any successor.
    const claimOnCommit = (sessionID: SessionSchema.ID, force: boolean, live: () => boolean, continued: boolean) => ({
      commit: () =>
        Effect.gen(function* () {
          // Continuing an interrupted turn keeps any doorbell admitted after the crash so a failed
          // Continue does not strand queued work behind a parked prompt.
          if (continued) {
            yield* store.claim(sessionID)
            return
          }
          if (!live()) {
            if (!force) return yield* Effect.fail(new Silenced())
            yield* store.claim(sessionID)
            return
          }
          const taken = yield* SessionDoorbell.claimAndTake(db, sessionID, Date.now())
          if (!force && !taken) return yield* Effect.fail(new Silenced())
          if (!taken) yield* store.claim(sessionID)
        }),
    })
    // Clears a ringing doorbell when the inbox has nothing for it to drain, in one transaction so an
    // admission either lands before the check (and keeps it ringing) or rings again after it.
    const silenceIdle = (sessionID: SessionSchema.ID) =>
      db
        .transaction(() =>
          Effect.gen(function* () {
            if (!(yield* SessionDoorbell.peek(db, sessionID))) return false
            const boundary = yield* SessionInbox.boundary(db, sessionID, "input")
            if (boundary._tag !== "Empty") return false
            yield* SessionDoorbell.silence(db, sessionID)
            return true
          }),
        )
        .pipe(Effect.orDie)
    // The report coordinator is built first so the run coordinator's hooks can use it, while its
    // poke and draining dependencies bind late to the coordinator the hooks belong to.
    const holder: {
      coordinator?: SessionRunCoordinator.Coordinator<SessionSchema.ID, SessionRunner.RunError, InterruptReason>
      interrupt?: (sessionID: SessionSchema.ID) => Effect.Effect<boolean>
      recheckAll?: () => Effect.Effect<void>
    } = {}
    const poke = (sessionID: SessionSchema.ID) =>
      Effect.suspend(() => (holder.coordinator ? holder.coordinator.poke(sessionID) : Effect.void))
    const awaitIdle = (sessionID: SessionSchema.ID) =>
      Effect.suspend<void, never, never>(() =>
        holder.coordinator ? holder.coordinator.awaitIdle(sessionID) : Effect.void,
      )
    const interruptHeld = (sessionID: SessionSchema.ID) =>
      Effect.suspend<boolean, never, never>(() =>
        holder.interrupt ? holder.interrupt(sessionID) : Effect.succeed(false),
      )
    const { stopTree } = SessionStopTree.make(
      {
        inbox: (sessionID) => inbox.list(sessionID),
        cancelInbox: ({ sessionID, inboxID }) =>
          inbox
            .cancel({ sessionID, id: inboxID })
            .pipe(Effect.tap(() => (holder.recheckAll ? holder.recheckAll() : Effect.void))),
        list: (filter) => store.list(filter).pipe(Effect.map((data) => ({ data }))),
        interrupt: interruptHeld,
        wait: awaitIdle,
        active: Effect.suspend<ReadonlySet<SessionSchema.ID>, never, never>(() =>
          holder.coordinator ? holder.coordinator.active : Effect.succeed(new Set<SessionSchema.ID>()),
        ),
      },
      jobs,
    )
    const background = CodeModeJob.make(jobs, SessionSynthetic.make(store, inbox, poke), scope)
    const subagentReport = SubagentReport.make({
      store,
      jobs,
      inbox,
      poke,
      ring: (sessionID) => SessionDoorbell.ring(db, sessionID),
      draining: Effect.suspend<ReadonlySet<SessionSchema.ID>, never, never>(() =>
        holder.coordinator ? holder.coordinator.draining : Effect.succeed(new Set<SessionSchema.ID>()),
      ),
      active: Effect.suspend<ReadonlySet<SessionSchema.ID>, never, never>(() =>
        holder.coordinator ? holder.coordinator.activeNonStopping : Effect.succeed(new Set<SessionSchema.ID>()),
      ),
      isActive: (sessionID) =>
        Effect.suspend<boolean, never, never>(() =>
          holder.coordinator ? holder.coordinator.isActive(sessionID) : Effect.succeed(false),
        ),
      awaitIdle,
      pending: (sessionID) => SessionBackground.pendingInbox(db, store, sessionID, { skipIdleNotices: true }),
      stopTree,
      interrupt: interruptHeld,
    })
    holder.recheckAll = () => subagentReport.recheckAll()
    yield* Effect.acquireRelease(
      jobs.onSettled(() => subagentReport.recheckAll()),
      (unsubscribe) => unsubscribe,
    )
    // Stops the Session's background summary without booting an instance that holds none. Forked, so an interrupt
    // never waits on an instance still booting, but only after reading the Session: a removal deletes it next.
    const cancelCompaction = (sessionID: SessionSchema.ID) =>
      Effect.gen(function* () {
        const session = yield* store.get(sessionID)
        if (!session) return
        yield* Effect.gen(function* () {
          if (instances.live && !(yield* instances.live(session))) return
          yield* SessionCompaction.Service.use((compaction) => compaction.cancel(sessionID)).pipe(
            instances.provide(session),
          )
        }).pipe(
          Effect.ignoreCause({ log: "Warn", message: "Failed to stop background compaction" }),
          Effect.forkIn(scope),
        )
      })
    // Why a Session's execution is being interrupted, read from the coordinator once it exists.
    let interruption: (sessionID: SessionSchema.ID) => InterruptReason | undefined = () => undefined
    const owners = new Map<SessionSchema.ID, ExecutionLease.Lease>()
    const acquiring = new Map<SessionSchema.ID, Deferred.Deferred<ExecutionLease.Lease | undefined>>()
    const retrying = new Set<SessionSchema.ID>()
    const own =
      (sessionID: SessionSchema.ID, force: boolean, recovered?: ExecutionLease.Lease, handoff?: Effect.Effect<void>) =>
      (work: Effect.Effect<void, SessionRunner.RunError>) => {
        const ready = Deferred.makeUnsafe<ExecutionLease.Lease | undefined>()
        acquiring.set(sessionID, ready)
        return Effect.gen(function* () {
          const key = ExecutionLease.sessionKey(sessionID)
          const currentScope = yield* Effect.scope
          const lease = recovered ?? (yield* ExecutionLease.reserve(db, key, force ? undefined : sessionID))
          if (!lease) {
            yield* Deferred.succeed(ready, undefined)
            // Recheck durable input after a foreign drain's last inbox check.
            // Keep this timer outside the local busy period so recovery can adopt the Session.
            if (!retrying.has(sessionID)) {
              retrying.add(sessionID)
              yield* Effect.sleep("250 millis").pipe(
                Effect.andThen(
                  Effect.gen(function* () {
                    retrying.delete(sessionID)
                    if (yield* SessionInbox.has(db, sessionID, "input")) yield* coordinator.wake(sessionID)
                  }),
                ),
                Effect.forkIn(scope),
              )
            }
            return
          }
          if (recovered) yield* ExecutionLease.retain(recovered, currentScope)
          if (handoff) yield* handoff
          owners.set(sessionID, lease)
          Deferred.doneUnsafe(ready, Exit.succeed(lease))
          yield* ExecutionLease.run(new Map([[key, lease]]), work).pipe(
            Effect.ensuring(Effect.sync(() => void owners.delete(sessionID))),
          )
        }).pipe(
          Effect.scoped,
          Effect.ensuring(
            Effect.sync(() => {
              acquiring.delete(sessionID)
              Deferred.doneUnsafe(ready, Exit.succeed(undefined))
            }),
          ),
          Effect.catchDefect((defect) => (defect instanceof OwnershipLost ? Effect.interrupt : Effect.die(defect))),
        )
      }
    // Stops a running execution as a user's stop, silencing its doorbell without resuming control work.
    const stop = (sessionID: SessionSchema.ID, reason: InterruptReason) =>
      Effect.gen(function* () {
        const starting = acquiring.get(sessionID)
        const lease = starting ? yield* Deferred.await(starting) : owners.get(sessionID)
        if (!lease)
          return yield* db
            .transaction(() =>
              Effect.gen(function* () {
                yield* SessionDoorbell.silence(db, sessionID)
                return yield* coordinator.interrupt(sessionID, reason)
              }),
            )
            .pipe(Effect.orDie)
        return yield* ExecutionLease.under(
          new Map([[lease.key, lease]]),
          db
            .transaction(() =>
              Effect.gen(function* () {
                if (!(yield* coordinator.isActive(sessionID)) || coordinator.interruption(sessionID)) return false
                yield* SessionDoorbell.silence(db, sessionID)
                return yield* coordinator.interrupt(sessionID, reason)
              }),
            )
            .pipe(
              Effect.orDie,
              Effect.catchDefect((defect) =>
                defect instanceof OwnershipLost ? Effect.succeed(false) : Effect.die(defect),
              ),
            ),
        )
      })
    const drain = Effect.fnUntraced(function* (
      sessionID: SessionSchema.ID,
      at: SessionRunner.Position,
    ): Effect.fn.Return<void, SessionRunner.RunError> {
      const session = yield* store.get(sessionID)
      if (!session) return yield* Effect.die(new Error(`Session not found: ${sessionID}`))
      const result = yield* Effect.gen(function* () {
        return yield* SessionRunner.Service.use((runner) =>
          runner.drain({
            sessionID,
            at,
            promotable: "input",
            interruption: () => interruption(sessionID),
            stopReason: (reason) => stop(sessionID, reason).pipe(Effect.asVoid),
          }),
        )
      }).pipe(
        Effect.provideServiceEffect(CodeModeJob.Current, background),
        instances.provide(session),
        Effect.tapCause((cause) =>
          Cause.hasInterruptsOnly(cause)
            ? Effect.void
            : Effect.logError("Failed to drain Session", cause).pipe(Effect.annotateLogs({ sessionID })),
        ),
      )
      return yield* SessionRunner.DrainResult.$match(result, {
        Complete: () => Effect.void,
        Moved: (result) => drain(sessionID, result.at),
        Reloaded: (result) => drain(sessionID, result.at),
      })
    })
    const coordinator: SessionRunCoordinator.Coordinator<SessionSchema.ID, SessionRunner.RunError, InterruptReason> =
      yield* SessionRunCoordinator.make<SessionSchema.ID, SessionRunner.RunError, InterruptReason>({
        scope: own,
        doorbell: {
          ring: (sessionID) => SessionDoorbell.ring(db, sessionID),
          peek: (sessionID) => SessionDoorbell.peek(db, sessionID),
          // Serialized with `interrupt`'s transaction, so a stop either precedes the take (and the
          // doorbell is the stop's) or follows it (and the taken work belongs to the stopped intent).
          take: (sessionID, live) =>
            db
              .transaction(() =>
                Effect.suspend(() => (live() ? SessionDoorbell.take(db, sessionID) : Effect.succeed(false))),
              )
              .pipe(Effect.orDie),
        },
        started: (sessionID, force, live, continued) =>
          Effect.gen(function* () {
            // Bind before the started publication yields to SQLite so a cancel arriving during
            // that window still matches this generation.
            const before = yield* jobs.currentGeneration(sessionID)
            const event = yield* bus
              .publish(SessionEvent.Execution.Started, { sessionID }, claimOnCommit(sessionID, force, live, continued))
              .pipe(Effect.catchTag("Silenced", () => Effect.succeed(undefined)))
            if (event === undefined) return "silenced" as const
            const bound = before?.running ? before : yield* jobs.currentGeneration(sessionID)
            subagentReport.started(sessionID, {
              startedSeq: event.durable.seq,
              boundGeneration: bound?.running ? bound.generation : undefined,
            })
            return true
          }).pipe((effect) => logLifecycle(sessionID, effect)),
        drain: (sessionID, force, continued) =>
          Effect.gen(function* () {
            const at: SessionRunner.Position = continued
              ? { _tag: "Continue", step: 1 }
              : { _tag: "Fresh", forced: force }
            const reach = SessionRunner.reach(at, true, "input")
            const before = yield* SessionInbox.boundary(db, sessionID, reach)
            const exit = yield* drain(sessionID, at).pipe(Effect.exit)
            if (Exit.isFailure(exit) && !Cause.hasInterrupts(exit.cause)) {
              // A failed drain that consumed work can leave a control item or a queued prompt behind
              // with no ring of its own, so settlement would end the busy period and strand it. Ring
              // for it; an untouched head would only repeat what just failed. Serialized with stop
              // in one transaction so a user interrupt that raced the failure cannot be re-rung.
              yield* db
                .transaction(() =>
                  Effect.gen(function* () {
                    if (interruption(sessionID) !== undefined) return
                    const after = yield* SessionInbox.boundary(db, sessionID, reach)
                    if (SessionInbox.head(before)?.id !== SessionInbox.head(after)?.id && SessionInbox.drainable(after))
                      yield* SessionDoorbell.ring(db, sessionID)
                  }),
                )
                .pipe(Effect.orDie)
            }
            return yield* exit
          }),
        silenceIdle,
        // Recheck once a session leaves activeNonStopping so held ancestors waiting on a descendant
        // that emitted no report (e.g. compaction-only or empty wake) do not stay held.
        idle: () => subagentReport.recheckAll(),
        // One terminal observation per busy period, covering every coalesced drain.
        settled: (sessionID, exit, reason) =>
          reportLifecycle(
            sessionID,
            Effect.gen(function* () {
              yield* ExecutionLease.checkCurrent(db)
              const outcome = terminal(exit, reason)
              if (outcome.type === "interrupted" && outcome.reason === "shutdown") {
                subagentReport.clear(sessionID)
                // Shutdown keeps the claim and the running Job row for restart continuity.
                yield* bus.publish(SessionEvent.Execution.Interrupted, { sessionID, reason: "shutdown" })
                return
              }
              // Claim the Job generation before cancelling it so the settlement commit owns its outbox row.
              const settlement = yield* subagentReport.prepare(sessionID, outcome)
              if (outcome.type === "interrupted") yield* jobs.cancel(sessionID)
              const publish: Effect.Effect<unknown> = publishTerminal(bus, sessionID, outcome, settlement.commit)
              // A claimed Job skips its own persistence. If both publications roll back, save
              // the idle summary, claim release and outbox together without the event.
              const fallback = Effect.fnUntraced(function* (error: unknown) {
                yield* Effect.logError("Failed to publish subagent terminal event", { sessionID, error })
                const time = yield* Clock.currentTimeMillis
                yield* db
                  .transaction(
                    () =>
                      SessionProjector.setIdle(db, sessionID, { outcome: outcome.type, time }).pipe(
                        Effect.andThen(settlement.commit),
                      ),
                    { behavior: "immediate" },
                  )
                  .pipe(Effect.orDie)
              })
              yield* settlement.mode === "background"
                ? publish.pipe(
                    Effect.catchDefect(() => publish.pipe(Effect.delay("100 millis"))),
                    Effect.catchDefect(fallback),
                  )
                : publish
              // Post-commit delivery is best effort: a retained outbox marker is recovered on the
              // next restart, and a delivery defect must not fail the settled hook.
              yield* settlement.deliver.pipe(
                Effect.ignoreCause({ log: "Error", message: "Subagent report delivery failed" }),
              )
            }),
          ),
      })
    holder.coordinator = coordinator

    interruption = coordinator.interruption
    const interrupt: Interface["interrupt"] = (sessionID, options) =>
      Effect.gen(function* () {
        const { interrupted, resumable } = yield* db
          .transaction(() =>
            Effect.gen(function* () {
              // `resume` checks the control boundary to decide whether to ring. Once rung, the
              // boolean doorbell drains queued prompts in order after the control work finishes.
              const next = options?.resume ? yield* SessionInbox.boundary(db, sessionID, "control") : undefined
              const resumable = next?._tag === "Control" || next?._tag === "Promote"
              yield* SessionDoorbell.silence(db, sessionID)
              if (resumable) yield* SessionDoorbell.ring(db, sessionID)
              return { interrupted: yield* coordinator.interrupt(sessionID, "user"), resumable }
            }),
          )
          .pipe(Effect.orDie)
        // An interrupted execution starts the successor when it settles. Otherwise the Session
        // was idle, settling or already stopping: poke it so the ring is heard.
        if (resumable) yield* coordinator.poke(sessionID)
        // A background summary outlives the turn that started it, so stop it even when the Session is idle.
        yield* cancelCompaction(sessionID)
        return interrupted
      })
    holder.interrupt = (sessionID) => interrupt(sessionID)
    return Service.of({
      active: coordinator.active,
      isActive: coordinator.isActive,
      interrupt,
      resume: (sessionID, options) =>
        Effect.gen(function* () {
          const key = ExecutionLease.sessionKey(sessionID)
          const child = yield* ExecutionLease.RecoveredChild
          const lease = (yield* ExecutionLease.Current).get(key) ?? (child?.lease.key === key ? child.lease : undefined)
          if (lease && !owners.has(sessionID)) yield* coordinator.awaitIdle(sessionID)
          return yield* coordinator.run(sessionID, {
            ...options,
            ...(lease ? { scope: own(sessionID, true, lease, child?.release) } : {}),
          })
        }),

      wake: coordinator.wake,
      poke: coordinator.poke,
      awaitIdle: coordinator.awaitIdle,
      silenceIdle,
      recheckSubagent: (sessionID, options) =>
        subagentReport
          .recheck(sessionID, options)
          .pipe(
            Effect.catchCause((cause) =>
              Cause.hasInterruptsOnly(cause)
                ? Effect.failCause(cause)
                : Effect.logWarning("Failed to recheck held subagent", { sessionID, cause }).pipe(Effect.asVoid),
            ),
          ),
      recheckSubagentReports: () => subagentReport.recheckAll(),
      restoreHeldSubagent: (sessionID, afterSeq) => subagentReport.restoreHeld(sessionID, afterSeq),
      cancelIdleSubagent: (sessionID, stop, options) =>
        subagentReport
          .cancelIdle(sessionID, stop, options.report)
          .pipe(
            Effect.catchCause((cause) =>
              Cause.hasInterruptsOnly(cause)
                ? Effect.failCause(cause)
                : Effect.logWarning("Failed to cancel held subagent", { sessionID, cause }).pipe(Effect.asVoid),
            ),
          ),
    })
  }),
)

/** Publishes the terminal event with the settlement's atomic commit. */
function publishTerminal(
  bus: Bus.Interface,
  sessionID: SessionSchema.ID,
  outcome: ReturnType<typeof terminal>,
  commit: (seq: number) => Effect.Effect<void>,
) {
  if (outcome.type === "succeeded") return bus.publish(SessionEvent.Execution.Succeeded, { sessionID }, { commit })
  if (outcome.type === "interrupted") {
    return bus.publish(SessionEvent.Execution.Interrupted, { sessionID, reason: outcome.reason }, { commit })
  }
  return bus.publish(SessionEvent.Execution.Failed, { sessionID, error: outcome.error }, { commit })
}

export const node = makeGlobalNode({
  service: Service,
  layer,
  deps: [SessionStore.node, Instance.node, Bus.node, Database.node, Job.node, SessionInbox.node],
})

/** Low-level compatibility layer for callers that only need durable Session recording. */
export const noopLayer = Layer.succeed(
  Service,
  Service.of({
    active: Effect.succeed(new Set()),
    isActive: () => Effect.succeed(false),
    resume: () => Effect.void,
    wake: () => Effect.void,
    poke: () => Effect.void,
    interrupt: () => Effect.succeed(false),
    awaitIdle: () => Effect.void,
    silenceIdle: () => Effect.succeed(false),
  }),
)
