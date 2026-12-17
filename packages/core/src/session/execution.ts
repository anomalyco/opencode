export * as SessionExecution from "./execution.js"

import { Cause, Clock, Context, Deferred, Effect, Exit, Layer, Option } from "effect"
import { OwnershipLost } from "../database/write-fence.js"
import { ExecutionLease } from "./execution/lease.js"
import { Bus } from "../bus.js"
import { CodeModeJob } from "../codemode/job.js"
import { Database } from "../database/database.js"
import { Flag } from "../flag.js"
import { Job } from "../job.js"
import { Instance } from "../instance/service.js"
import { SessionBackground } from "./background.js"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { SessionEvent } from "./event.js"
import { SessionInbox } from "./inbox.js"
import { SubagentReport } from "./execution/subagent-report.js"
import { SessionProjector } from "./projector.js"
import { SessionRunCoordinator } from "./run-coordinator.js"
import { SessionRunner } from "./runner/index.js"
import { SessionSchema } from "./schema.js"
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
  /** Registers newly recorded work. Repeated wakeups may coalesce. */
  readonly wake: (sessionID: SessionSchema.ID) => Effect.Effect<void>
  /**
   * Interrupt active work owned by this process. Idle interruption is a no-op. Resolves once
   * the interruption is accepted; cleanup settles asynchronously in the execution fiber.
   * Returns whether an active execution was interrupted. Compose with `awaitIdle` when
   * settlement matters.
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
    wake?: (sessionID: SessionSchema.ID) => Effect.Effect<void>,
  ) => Effect.Effect<void>
  /** Rechecks every held subagent report after blocking inbox work is cancelled. */
  readonly recheckSubagentReports?: () => Effect.Effect<void>
  /** Restores held-report bookkeeping for a rehydrated unclaimed subagent row after restart. */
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
    const reportLifecycle = <A>(sessionID: SessionSchema.ID, effect: Effect.Effect<A>) =>
      effect.pipe(
        Effect.tapCause((cause) =>
          Cause.hasInterruptsOnly(cause)
            ? Effect.void
            : Effect.logError("Failed to publish Session execution lifecycle", cause).pipe(
                Effect.annotateLogs({ sessionID }),
              ),
        ),
        Effect.asVoid,
      )
    // Write-ahead claim: starting records the durable intent that a turn is in flight, in the same
    // transaction as the started event. Terminals release it — except shutdown interruption, which
    // preserves the claim so the next server start resumes the turn. A claim that survives with no
    // terminal is the signature of a process that died without teardown (crash, SIGKILL, eviction);
    // recovery is a property of the database, never of a shutdown hook that may not run.
    const claimOnCommit = (sessionID: SessionSchema.ID) => ({
      commit: () => store.claim(sessionID),
    })
    // The report coordinator is built first so the run coordinator's hooks can use it, while its
    // wake and draining dependencies bind late to the coordinator the hooks belong to.
    const holder: {
      coordinator?: SessionRunCoordinator.Coordinator<SessionSchema.ID, SessionRunner.RunError, InterruptReason>
    } = {}
    const wake = (sessionID: SessionSchema.ID) =>
      Effect.suspend(() => (holder.coordinator ? holder.coordinator.wake(sessionID) : Effect.void))
    const background = CodeModeJob.make(jobs, yield* SessionSynthetic.make(wake), scope)
    const subagentReport = SubagentReport.make({
      store,
      jobs,
      inbox,
      wake,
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
      awaitIdle: (sessionID) =>
        Effect.suspend<void, never, never>(() =>
          holder.coordinator ? holder.coordinator.awaitIdle(sessionID) : Effect.void,
        ),
      // SessionExecution is Global-scoped while Flag.Service is Location-scoped; resolve the predicate
      // through the Session's Location. Tests without a Flag location default to the flag off.
      subagentJoinEnabled: SubagentReport.subagentJoinEnabledFor(store, instances),
      pending: (sessionID) => SessionBackground.pendingInbox(db, store, sessionID),
    })
    yield* Effect.acquireRelease(
      jobs.onSettled(() => subagentReport.recheckAll()),
      (unsubscribe) => unsubscribe,
    )
    // Why a Session's execution is being interrupted, read from the coordinator once it exists.
    let interruption: (sessionID: SessionSchema.ID) => InterruptReason | undefined = () => undefined
    // Stops a running execution as a user's stop, retiring its doorbells without resuming steering.
    const stop = (sessionID: SessionSchema.ID, reason: InterruptReason) =>
      Effect.gen(function* () {
        const starting = acquiring.get(sessionID)
        const lease = starting ? yield* Deferred.await(starting) : owners.get(sessionID)
        if (!lease) return yield* coordinator.interrupt(sessionID, reason)
        return yield* ExecutionLease.under(
          new Map([[lease.key, lease]]),
          db
            .transaction(() =>
              Effect.gen(function* () {
                if (!(yield* coordinator.isActive(sessionID)) || coordinator.interruption(sessionID)) return false
                yield* SessionInbox.retireWakes(db, sessionID)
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
      promotable: SessionInbox.Promotable,
    ): Effect.fn.Return<void, SessionRunner.RunError> {
      const session = yield* store.get(sessionID)
      if (!session) return yield* Effect.die(new Error(`Session not found: ${sessionID}`))
      const result = yield* Effect.gen(function* () {
        const subagentJoin = Option.match(yield* Effect.serviceOption(Flag.Service), {
          onNone: () => false,
          onSome: (flags) => flags.current().subagent_join.enabled,
        })
        subagentReport.setJoin(sessionID, subagentJoin)
        return yield* SessionRunner.Service.use((runner) =>
          runner.drain({
            sessionID,
            at,
            promotable,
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
        Moved: (result) => drain(sessionID, result.at, promotable),
        Reloaded: (result) => drain(sessionID, result.at, promotable),
      })
    })
    const owners = new Map<SessionSchema.ID, ExecutionLease.Lease>()
    const acquiring = new Map<SessionSchema.ID, Deferred.Deferred<ExecutionLease.Lease | undefined>>()
    const retrying = new Map<SessionSchema.ID, SessionInbox.Promotable>()
    const own =
      (
        sessionID: SessionSchema.ID,
        force: boolean,
        promotable: SessionInbox.Promotable,
        recovered?: ExecutionLease.Lease,
        handoff?: Effect.Effect<void>,
      ) =>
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
            const current = retrying.get(sessionID)
            retrying.set(sessionID, current === "input" ? current : promotable)
            if (current === undefined) {
              yield* Effect.sleep("250 millis").pipe(
                Effect.andThen(
                  Effect.gen(function* () {
                    const reach = retrying.get(sessionID) ?? promotable
                    retrying.delete(sessionID)
                    if (yield* SessionInbox.has(db, sessionID, reach)) yield* coordinator.wake(sessionID, reach)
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
    const coordinator: SessionRunCoordinator.Coordinator<SessionSchema.ID, SessionRunner.RunError, InterruptReason> =
      yield* SessionRunCoordinator.make<SessionSchema.ID, SessionRunner.RunError, InterruptReason>({
        scope: own,
        started: (sessionID) =>
          reportLifecycle(
            sessionID,
            Effect.gen(function* () {
              // Bind before the started publication yields to SQLite so a cancel arriving during
              // that window still matches this generation.
              const before = yield* jobs.currentGeneration(sessionID)
              const event = yield* bus.publish(SessionEvent.Execution.Started, { sessionID }, claimOnCommit(sessionID))
              const bound = before?.running ? before : yield* jobs.currentGeneration(sessionID)
              subagentReport.started(sessionID, {
                startedSeq: event.durable.seq,
                boundGeneration: bound?.running ? bound.generation : undefined,
              })
            }),
          ),
        drain: (sessionID, force, promotable, continued) =>
          drain(sessionID, continued ? { _tag: "Continue", step: 1 } : { _tag: "Fresh", forced: force }, promotable),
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
    return Service.of({
      active: coordinator.active,
      isActive: coordinator.isActive,
      interrupt: (sessionID, options) =>
        Effect.gen(function* () {
          // The user stops pending doorbells along with the current execution. Serialize
          // their retirement with report acknowledgement; later notices get fresh wakes.
          const interrupted = yield* stop(sessionID, "user")
          if (!options?.resume) return interrupted
          // Resume steering input and between-turn control work from the interrupted
          // intent. Queued next-turn prompts stay parked: a steer-scoped drain never
          // promotes them, and a control item behind a queued prompt waits its turn.
          // Interruption acknowledges before cleanup settles, so this wake usually lands
          // on the stopping execution's doorbell and starts the successor at settle.
          // Reading the inbox concurrently with the dying drain is safe: delivery consumes
          // rows inside uninterruptible publications, so a steer row is either still
          // promotable here or was fully delivered and needs no resumption.
          const next = yield* SessionInbox.boundary(db, sessionID, "control")
          if (next._tag === "Control" || next._tag === "Promote") yield* coordinator.wake(sessionID, "steer")
          return interrupted
        }),
      resume: (sessionID, options) =>
        Effect.gen(function* () {
          const key = ExecutionLease.sessionKey(sessionID)
          const child = yield* ExecutionLease.RecoveredChild
          const lease = (yield* ExecutionLease.Current).get(key) ?? (child?.lease.key === key ? child.lease : undefined)
          if (lease && !owners.has(sessionID)) yield* coordinator.awaitIdle(sessionID)
          return yield* coordinator.run(sessionID, {
            ...options,
            ...(lease ? { scope: own(sessionID, true, "input", lease, child?.release) } : {}),
          })
        }),
      wake: coordinator.wake,
      awaitIdle: coordinator.awaitIdle,
      recheckSubagent: (sessionID, wake) =>
        subagentReport
          .recheck(sessionID, wake)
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
    interrupt: () => Effect.succeed(false),
    awaitIdle: () => Effect.void,
  }),
)
