export * as SessionExecution from "./execution.js"

import { Cause, Clock, Context, Effect, Exit, Layer, Option, Schedule } from "effect"
import { Bus } from "../bus.js"
import { CodeModeJob } from "../codemode/job.js"
import { Database } from "../database/database.js"
import { Job } from "../job.js"
import { Instance } from "../instance/service.js"
import { SessionBackground } from "./background.js"
import { SessionCompaction } from "./compaction.js"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { SessionDoorbell } from "./doorbell.js"
import { SessionEvent } from "./event.js"
import { ExecutionPlane } from "./execution-plane.js"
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
    const plane = yield* Effect.serviceOption(ExecutionPlane.Service).pipe(
      Effect.map(Option.getOrElse(ExecutionPlane.fallback)),
    )
    yield* store.registerOwner(plane)
    if (plane.heartbeat !== false) {
      yield* store
        .heartbeatOwner(plane)
        .pipe(Effect.repeat(Schedule.spaced(Math.max(100, plane.heartbeatTtlMs / 3))), Effect.forkScoped)
    }
    const instances = yield* Instance.Service
    const bus = yield* Bus.Service
    const jobs = yield* Job.Service
    const inbox = yield* SessionInbox.Service
    const scope = yield* Effect.scope
    const db = (yield* Database.Service).db
    const logLifecycle = <A, E>(sessionID: SessionSchema.ID, effect: Effect.Effect<A, E>) =>
      effect.pipe(
        Effect.tapCause((cause) =>
          Cause.hasInterruptsOnly(cause) || Cause.squash(cause) instanceof SessionStore.OwnerUnavailable
            ? Effect.void
            : Effect.logError("Failed to publish Session execution lifecycle", cause).pipe(
                Effect.annotateLogs({ sessionID }),
              ),
        ),
      )
    const reportLifecycle = <A, E>(sessionID: SessionSchema.ID, effect: Effect.Effect<A, E>) =>
      logLifecycle(sessionID, effect).pipe(Effect.asVoid)
    const generations = new Map<SessionSchema.ID, number>()
    const acquisitionFailures = new Map<SessionSchema.ID, number | undefined>()
    const ownershipConflict = (
      sessionID: SessionSchema.ID,
      error: SessionStore.OwnerUnavailable,
      generation = generations.get(sessionID),
    ) => {
      acquisitionFailures.set(sessionID, generation)
      return Effect.fail(error)
    }
    const claim = (sessionID: SessionSchema.ID) =>
      (plane.heartbeat === false ? store.heartbeatOwner(plane) : Effect.void).pipe(
        Effect.andThen(store.claimOwned(sessionID, plane)),
        Effect.tap((generation) =>
          Effect.sync(() => {
            acquisitionFailures.delete(sessionID)
            generations.set(sessionID, generation)
          }),
        ),
        Effect.catchTag("Session.OwnerUnavailable", (error) => ownershipConflict(sessionID, error)),
      )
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
            yield* claim(sessionID)
            return
          }
          if (!live()) {
            if (!force) return yield* Effect.fail(new Silenced())
            yield* claim(sessionID)
            return
          }
          const ringing = yield* SessionDoorbell.peek(db, sessionID)
          if (!force && !ringing) return yield* Effect.fail(new Silenced())
          // Acquire fenced ownership before taking the doorbell so a foreign live owner rejects
          // without losing its doorbell or mutating its claim.
          yield* claim(sessionID)
          if (ringing) yield* SessionDoorbell.take(db, sessionID)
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
    } = {}
    const poke = (sessionID: SessionSchema.ID) =>
      Effect.suspend(() => (holder.coordinator ? holder.coordinator.poke(sessionID) : Effect.void))
    const background = CodeModeJob.make(jobs, SessionSynthetic.make(store, inbox, poke), scope)
    const releaseCurrent = (sessionID: SessionSchema.ID) => {
      const generation = generations.get(sessionID)
      const released =
        generation === undefined
          ? store
              .claimOwned(sessionID, plane)
              .pipe(Effect.andThen((claimed) => store.releaseOwned(sessionID, plane, claimed)))
          : store.releaseOwned(sessionID, plane, generation)
      return released.pipe(
        Effect.flatMap((released) =>
          released ? Effect.void : Effect.fail(new SessionStore.OwnerUnavailable({ sessionID, ownerID: plane.id })),
        ),
        Effect.catchTag("Session.OwnerUnavailable", (error) => ownershipConflict(sessionID, error, generation)),
      )
    }
    const ownedStore = {
      ...store,
      release: releaseCurrent,
    }
    const subagentReport = SubagentReport.make({
      store: ownedStore,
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
      awaitIdle: (sessionID) =>
        Effect.suspend<void, never, never>(() =>
          holder.coordinator ? holder.coordinator.awaitIdle(sessionID) : Effect.void,
        ),
      pending: (sessionID) => SessionBackground.pendingInbox(db, store, sessionID, { skipIdleNotices: true }),
    })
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
    // Stops a running execution as a user's stop, silencing its doorbell without resuming control work.
    const stop = (sessionID: SessionSchema.ID, reason: InterruptReason) =>
      db
        .transaction(() =>
          Effect.gen(function* () {
            yield* SessionDoorbell.silence(db, sessionID)
            return yield* coordinator.interrupt(sessionID, reason)
          }),
        )
        .pipe(Effect.orDie)
    const assertOwned = (sessionID: SessionSchema.ID) => {
      const generation = generations.get(sessionID)
      return store
        .assertOwned(sessionID, plane, generation)
        .pipe(Effect.catchTag("Session.OwnerUnavailable", (error) => ownershipConflict(sessionID, error, generation)))
    }
    const assertBackgroundOwned = (sessionID: SessionSchema.ID) => {
      const generation = generations.get(sessionID)
      return store
        .assertOwnedOrIdle(sessionID, plane, generation)
        .pipe(Effect.catchTag("Session.OwnerUnavailable", (error) => ownershipConflict(sessionID, error, generation)))
    }
    const drain = Effect.fnUntraced(function* (
      sessionID: SessionSchema.ID,
      at: SessionRunner.Position,
    ): Effect.fn.Return<void, SessionRunner.RunError> {
      const session = yield* store.get(sessionID)
      if (!session) return yield* Effect.die(new Error(`Session not found: ${sessionID}`))
      yield* assertOwned(sessionID)
      const result = yield* Effect.gen(function* () {
        return yield* SessionRunner.Service.use((runner) =>
          runner.drain({
            sessionID,
            at,
            promotable: "input",
            interruption: () => interruption(sessionID),
            stopReason: (reason) => stop(sessionID, reason),
            assertOwned: assertOwned(sessionID),
            assertBackgroundOwned: assertBackgroundOwned(sessionID),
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
    const coordinator = yield* SessionRunCoordinator.make<SessionSchema.ID, SessionRunner.RunError, InterruptReason>({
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
          if (
            Exit.isFailure(exit) &&
            !Cause.hasInterrupts(exit.cause) &&
            !(Cause.squash(exit.cause) instanceof SessionStore.OwnerUnavailable)
          ) {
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
      shouldRecheck: (exit) =>
        !(Exit.isFailure(exit) && Cause.squash(exit.cause) instanceof SessionStore.OwnerUnavailable),
      // One terminal observation per busy period, covering every coalesced drain.
      settled: (sessionID, exit, reason) =>
        Effect.gen(function* () {
          const generation = generations.get(sessionID)
          if (acquisitionFailures.has(sessionID)) {
            const failedGeneration = acquisitionFailures.get(sessionID)
            acquisitionFailures.delete(sessionID)
            if (failedGeneration === generation) return
          }
          const outcome = terminal(exit, reason)
          yield* reportLifecycle(
            sessionID,
            Effect.gen(function* () {
              if (outcome.type === "interrupted" && outcome.reason === "shutdown") {
                subagentReport.clear(sessionID)
                // Shutdown keeps the claim and the running Job row for restart continuity.
                yield* bus.publish(
                  SessionEvent.Execution.Interrupted,
                  { sessionID, reason: "shutdown" },
                  { commit: () => assertOwned(sessionID) },
                )
                return
              }
              // The claim-token release gates the terminal and its outbox. Cancel local work only after that commit.
              const settlement = yield* subagentReport.prepare(sessionID, outcome)
              const publish: Effect.Effect<unknown, SessionStore.OwnerUnavailable> = publishTerminal(
                bus,
                sessionID,
                outcome,
                settlement.commit,
              )
              // A claimed Job skips its own persistence. If both publications roll back, save
              // the idle summary, claim release and outbox together without the event.
              const fallback = Effect.fnUntraced(function* (error: unknown) {
                yield* Effect.logError("Failed to publish subagent terminal event", { sessionID, error })
                const time = yield* Clock.currentTimeMillis
                yield* db
                  .transaction(
                    () =>
                      settlement
                        .commit()
                        .pipe(Effect.andThen(SessionProjector.setIdle(db, sessionID, { outcome: outcome.type, time }))),
                    { behavior: "immediate" },
                  )
                  .pipe(
                    Effect.catchIf(
                      (error): error is Exclude<typeof error, SessionStore.OwnerUnavailable> =>
                        !(error instanceof SessionStore.OwnerUnavailable),
                      Effect.die,
                    ),
                  )
              })
              yield* settlement.mode === "background"
                ? publish.pipe(
                    Effect.catchDefect(() => publish.pipe(Effect.delay("100 millis"))),
                    Effect.catchDefect(fallback),
                  )
                : publish
              if (outcome.type === "interrupted") yield* jobs.cancel(sessionID)
              // Post-commit delivery is best effort: a retained outbox marker is recovered on the
              // next restart, and a delivery defect must not fail the settled hook.
              yield* settlement.deliver.pipe(
                Effect.ignoreCause({ log: "Error", message: "Subagent report delivery failed" }),
              )
            }),
          )
        }).pipe(Effect.catchTag("Session.OwnerUnavailable", () => Effect.void)),
    })
    holder.coordinator = coordinator

    interruption = coordinator.interruption
    return Service.of({
      active: coordinator.active,
      isActive: coordinator.isActive,
      interrupt: (sessionID, options) =>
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
        }),
      resume: coordinator.run,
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
  commit: (seq: number) => Effect.Effect<void, SessionStore.OwnerUnavailable>,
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
