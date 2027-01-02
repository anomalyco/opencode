export * as SubagentReport from "./subagent-report.js"

import { Automation } from "@opencode/schema/automation"
import { CodeModeAgents } from "../../codemode/agents.js"
import { Cause, Effect, Option, Ref, Result, Semaphore } from "effect"
import type { Job } from "../../job.js"
import { SessionBackground } from "../background.js"
import { NotFoundError } from "../error.js"
import { SessionInbox } from "../inbox.js"
import { SessionMessage } from "../message.js"
import type { SessionSchema } from "../schema.js"
import type { SessionStore } from "../store.js"
import { SubagentCompletion } from "../subagent-completion.js"

export type Outcome =
  | { readonly type: "succeeded" }
  | { readonly type: "failed"; readonly error: { readonly message: string } }
  | { readonly type: "interrupted"; readonly reason: "user" | "shutdown" }

export type Period = {
  readonly startedSeq: number
  readonly boundGeneration?: number
}

export type Deps = {
  readonly store: Pick<
    SessionStore.Interface,
    "get" | "turnFinalAssistantsAfter" | "heldReportAssistantsAfter" | "release"
  >
  readonly jobs: Job.Interface
  readonly inbox: Inbox
  /** Starts the parent's drain if its doorbell rings; the report's admission already rang it. */
  readonly poke: (sessionID: SessionSchema.ID) => Effect.Effect<void>
  /** Rings the Session's durable doorbell for its own pending inbox work. */
  readonly ring?: (sessionID: SessionSchema.ID) => Effect.Effect<void>
  /** Sessions genuinely draining: owned and not stopping, excluding settlement windows. */
  readonly draining: Effect.Effect<ReadonlySet<SessionSchema.ID>>
  /** Non-stopping active executions, including their settlement window; defaults to draining. */
  readonly active?: Effect.Effect<ReadonlySet<SessionSchema.ID>>
  /** Whether this process still owns an execution (including settlement) for the Session. */
  readonly isActive: (sessionID: SessionSchema.ID) => Effect.Effect<boolean>
  /** Resolves once this process owns no active execution for the Session. */
  readonly awaitIdle?: (sessionID: SessionSchema.ID) => Effect.Effect<void>
  /** Pending promotable inbox prompts in a Session's subtree; omitted in tests defaults to empty. */
  readonly pending?: (sessionID: SessionSchema.ID) => Effect.Effect<ReadonlyArray<SessionBackground.PendingInbox>>
  /** Stops a held child's owned jobs, pending inbox, and descendants when cancelled. */
  readonly stopTree?: (sessionID: SessionSchema.ID) => Effect.Effect<void>
  /** Interrupts an active execution when a directly-held child's job is cancelled. */
  readonly interrupt?: (sessionID: SessionSchema.ID) => Effect.Effect<boolean>
}

/**
 * The single isolated branch point for failed-turn holding: today only a succeeded turn holds
 * its report, while a failed or cancelled turn reports immediately. Change this predicate to
 * hold those too without touching the rest of the defer/recheck flow.
 */
export const shouldHoldOutcome = (outcome: Outcome): boolean => outcome.type === "succeeded"

/** Narrow inbox admission so delivery does not depend on the full lifecycle service shape. */
export type Inbox = {
  readonly admit: (request: {
    readonly id: SessionMessage.ID
    readonly sessionID: SessionSchema.ID
    readonly item: SessionInbox.Item
    readonly wake?: boolean
  }) => Effect.Effect<unknown, SessionInbox.LifecycleConflict | NotFoundError>
}

type SettleOutcome = Exclude<Outcome, { readonly type: "interrupted"; readonly reason: "shutdown" }>

type Held = {
  readonly startedSeq: number | undefined
  readonly boundGeneration: number | undefined
  readonly outcome: SettleOutcome
  /** True for a record restored on restart until the explicit `{ restart: true }` recheck unlocks it. */
  readonly restoring?: boolean
}

type PostCommit =
  | { readonly type: "none" }
  | { readonly type: "cleanup"; readonly notificationID: SessionMessage.ID }
  | { readonly type: "deliver"; readonly report: Job.SubagentOutboxReport }

const buildReport = (
  jobState: Job.SubagentReportState,
  recovery: Extract<Job.Recovery, { kind: "subagent" }>,
  resolved: { readonly status: Exclude<Job.Status, "running">; readonly body: string },
): Job.SubagentOutboxReport => ({
  notificationID: jobState.mode === "background" ? jobState.notificationID : SessionMessage.ID.create(),
  recovery: { ...recovery, outstanding: [] },
  status: resolved.status,
  ...(resolved.status === "completed" ? { output: resolved.body } : { error: resolved.body }),
  ...(jobState.mode === "background" ? { startedAt: jobState.startedAt } : {}),
})

export const make = (deps: Deps) => {
  const periods = new Map<SessionSchema.ID, Period>()
  const held = new Map<SessionSchema.ID, Held>()
  const finishing = new Set<SessionSchema.ID>()
  const pendingRechecks = new Set<SessionSchema.ID>()
  const localVersion = Ref.makeUnsafe(0)
  const drainedVersion = Ref.makeUnsafe(0)
  const recheckLock = Semaphore.makeUnsafe(1)
  // Both counters are monotonically non-decreasing, so their sum advances iff either changes.
  const readVersion = Effect.map(deps.jobs.settled, (job) => Ref.getUnsafe(localVersion) + job)
  const pendingFor = (sessionID: SessionSchema.ID) =>
    deps.pending ? deps.pending(sessionID) : Effect.succeed([] as ReadonlyArray<SessionBackground.PendingInbox>)
  const blockingFor = (sessionID: SessionSchema.ID) =>
    SessionBackground.blocking(sessionID, {
      jobs: deps.jobs,
      store: deps.store,
      pending: pendingFor,
      active: deps.active ?? deps.draining,
    })

  const started = (sessionID: SessionSchema.ID, period: Period) => {
    periods.set(sessionID, period)
  }

  const clear = (sessionID: SessionSchema.ID) => {
    periods.delete(sessionID)
    held.delete(sessionID)
  }

  const resolveBody = Effect.fnUntraced(function* (
    sessionID: SessionSchema.ID,
    outcome: SettleOutcome,
    startedSeq: number | undefined,
    mode: "background" | "none",
    wasHeld = false,
  ): Effect.fn.Return<{ readonly status: Exclude<Job.Status, "running">; readonly body: string } | undefined> {
    if (outcome.type !== "succeeded" && !wasHeld) {
      if (outcome.type === "failed") return { status: "error", body: outcome.error.message }
      return { status: "cancelled", body: "Subagent cancelled" }
    }
    // A corrupt message row must not abort the release or skip the outbox row.
    const assistants = yield* (
      outcome.type === "succeeded" && wasHeld && startedSeq !== undefined
        ? deps.store.heldReportAssistantsAfter({ sessionID, afterSeq: startedSeq })
        : deps.store.turnFinalAssistantsAfter({ sessionID, afterSeq: startedSeq })
    ).pipe(Effect.result)
    if (outcome.type !== "succeeded") {
      // Without a start boundary (e.g. a cursorless row restored on restart), avoid replaying the whole session.
      const selected =
        Result.isSuccess(assistants) && assistants.success.length > 0
          ? startedSeq === undefined
            ? assistants.success.slice(-1)
            : assistants.success
          : []
      const hasText = selected.some((message) =>
        message.content.some((part) => part.type === "text" && part.text.trim().length > 0),
      )
      const prior = hasText ? SubagentCompletion.texts(selected) : undefined
      if (outcome.type === "failed") {
        return {
          status: "error",
          body: prior
            ? `Subagent failed before completing its background work: ${outcome.error.message}\n\nPrior output (partial, written before failure):\n${prior}`
            : outcome.error.message,
        }
      }
      return {
        status: "cancelled",
        body: prior
          ? `Subagent cancelled before completing its background work.\n\nPrior output (partial, written before cancellation):\n${prior}`
          : "Subagent cancelled",
      }
    }
    if (Result.isFailure(assistants)) return { status: "error", body: assistants.failure.message }
    if (assistants.success.length > 0) {
      // Without a start boundary (e.g. a cursorless row restored on restart), avoid replaying the whole session.
      const selected = startedSeq === undefined ? assistants.success.slice(-1) : assistants.success
      return { status: "completed", body: SubagentCompletion.texts(selected) }
    }
    // An empty wake or control-only period has no result to report unless a Job promised one.
    if (mode === "background") return { status: "completed", body: SubagentCompletion.NO_TEXT }
    return undefined
  })

  const hasInactiveWorkerAncestor = Effect.fnUntraced(function* (sessionID: SessionSchema.ID) {
    const seen = new Set<SessionSchema.ID>()
    let current: SessionSchema.ID | undefined = sessionID
    while (current !== undefined && !seen.has(current)) {
      seen.add(current)
      if (CodeModeAgents.isStopping(current)) return true
      const session: SessionSchema.Info | undefined = yield* deps.store.get(current)
      if (!session) return false
      if (CodeModeAgents.isClosedWorker(session.id, session.metadata)) return true
      current = session.parentID
    }
    return false
  })

  const deliverReport = Effect.fnUntraced(function* (
    report: Job.SubagentOutboxReport,
    options?: { readonly poke?: boolean },
  ) {
    const parentID = report.recovery.parentSessionID
    if (
      !(yield* deps.store.get(parentID)) ||
      CodeModeAgents.isStopping(report.recovery.childSessionID) ||
      (yield* hasInactiveWorkerAncestor(parentID))
    ) {
      yield* deps.jobs.completeBackground(report.notificationID)
      return
    }
    const unhold = Effect.gen(function* () {
      const info = yield* deps.jobs.get(report.recovery.childSessionID)
      if (info?.status === "running") yield* deps.jobs.unhold(report.recovery.childSessionID)
    })
    yield* Effect.gen(function* () {
      const delivered = yield* SubagentCompletion.deliver(
        {
          synthetic: (notice) =>
            deps.inbox.admit({
              id: notice.id ?? report.notificationID,
              sessionID: notice.sessionID,
              item: {
                type: "synthetic",
                payload: SessionInbox.SyntheticPayload.make({
                  text: notice.text,
                  description: notice.description,
                  metadata: notice.metadata,
                }),
                delivery: "steer",
              },
              wake: true,
            }),
        },
        deps.jobs,
        report,
      ).pipe(
        Effect.as(true),
        // Retain the outbox row: the conflict proves the notification ID is already
        // owned elsewhere, so deleting it would lose the report without admitting anything.
        Effect.catchTag("SessionInbox.LifecycleConflict", (conflict) =>
          Effect.logWarning("Subagent report notification ID conflicted in parent inbox", {
            childSessionID: report.recovery.childSessionID,
            parentSessionID: parentID,
            notificationID: report.notificationID,
            conflict,
          }).pipe(Effect.as(false)),
        ),
        // The parent may be deleted in the microsecond after the read above. Treat a missing parent
        // as acknowledged work (catch both typed NotFoundError from admission and any residual defect).
        Effect.catchTag("Session.NotFoundError", () =>
          deps.jobs.completeBackground(report.notificationID).pipe(Effect.as(false)),
        ),
        Effect.catchDefect((defect) =>
          deps.store
            .get(parentID)
            .pipe(
              Effect.flatMap((parent) =>
                parent === undefined
                  ? deps.jobs.completeBackground(report.notificationID).pipe(Effect.as(false))
                  : Effect.die(defect),
              ),
            ),
        ),
      )
      if (!delivered) return
      // Stateless: a stop that raced the admission silenced the doorbell, so this cannot revive the
      // parent, busy or idle. A reverted parent's doorbell stays muted until the revert clears.
      const parent = yield* deps.store.get(parentID)
      if (parent && !parent.revert && options?.poke !== false && !(yield* hasInactiveWorkerAncestor(parentID)))
        yield* deps.poke(parentID)
    }).pipe(Effect.ensuring(unhold))
  })

  const settleHeldReport = Effect.fnUntraced(function* (
    sessionID: SessionSchema.ID,
    record: Held,
    options: {
      readonly outcome: "held" | "cancelled"
      readonly stopTree?: Effect.Effect<void>
      readonly poke?: boolean
    },
  ) {
    if (finishing.has(sessionID)) {
      if (options.stopTree) yield* options.stopTree
      return
    }
    finishing.add(sessionID)
    yield* Effect.gen(function* () {
      const jobState = yield* deps.jobs.prepareSubagentReport(sessionID, record.boundGeneration)
      if (options.stopTree) yield* options.stopTree
      const child = yield* deps.store.get(sessionID)
      const parent = child?.parentID ? yield* deps.store.get(child.parentID) : undefined
      if (
        !child?.parentID ||
        !parent ||
        (options.outcome === "cancelled" && jobState.mode === "none") ||
        CodeModeAgents.isStopping(sessionID) ||
        (yield* hasInactiveWorkerAncestor(parent.id))
      ) {
        held.delete(sessionID)
        if (jobState.mode === "background") {
          yield* deps.jobs.deleteBackgroundRow(jobState.notificationID)
          yield* deps.jobs.completeBackground(jobState.notificationID)
        }
        return
      }
      const resolved = yield* resolveBody(
        sessionID,
        options.outcome === "cancelled" ? { type: "interrupted", reason: "user" } : record.outcome,
        record.startedSeq,
        jobState.mode,
        true,
      )
      if (!resolved) {
        held.delete(sessionID)
        if (jobState.mode === "background") yield* deps.jobs.completeBackground(jobState.notificationID)
        return
      }
      const recovery =
        jobState.mode === "background"
          ? jobState.recovery
          : {
              kind: "subagent" as const,
              parentSessionID: child.parentID,
              childSessionID: child.id,
              agent: child.agent ?? "subagent",
              description: child.title ?? "Subagent",
            }
      const report = buildReport(jobState, recovery, resolved)
      yield* deps.jobs.recordSubagentReport(report)
      held.delete(sessionID)
      yield* deliverReport(report, options.poke === undefined ? undefined : { poke: options.poke })
    }).pipe(Effect.ensuring(Effect.sync(() => void finishing.delete(sessionID))))
  })

  const finishHeld = Effect.fnUntraced(function* (
    sessionID: SessionSchema.ID,
    record: Held,
    options?: { readonly poke?: boolean },
  ) {
    yield* settleHeldReport(sessionID, record, {
      outcome: "held",
      ...(options?.poke === undefined ? {} : { poke: options.poke }),
    })
  })

  const recheck: (
    sessionID: SessionSchema.ID,
    options?: { readonly restart?: boolean; readonly poke?: () => boolean },
  ) => Effect.Effect<void> = Effect.fnUntraced(function* (
    sessionID: SessionSchema.ID,
    options?: { readonly restart?: boolean; readonly poke?: () => boolean },
  ) {
    const record = held.get(sessionID)
    if (!record || CodeModeAgents.isStopping(sessionID)) return
    if (record.restoring) {
      // Keep restored entries cancellable during recovery, but skip global rechecks until restart
      // has rehydrated every descendant job and resumed Code Mode scripts.
      if (options?.restart !== true) return
      held.set(sessionID, { ...record, restoring: false })
    }
    if (yield* deps.isActive(sessionID)) {
      if (!deps.awaitIdle || pendingRechecks.has(sessionID)) return
      pendingRechecks.add(sessionID)
      yield* deps.awaitIdle(sessionID).pipe(
        Effect.ensuring(Effect.sync(() => void pendingRechecks.delete(sessionID))),
        Effect.andThen(Effect.suspend(() => recheck(sessionID, options))),
        Effect.catchCause((cause) =>
          Cause.hasInterruptsOnly(cause)
            ? Effect.failCause(cause)
            : Effect.logWarning("Failed to recheck held subagent report after settlement", {
                sessionID,
                cause,
              }).pipe(Effect.asVoid),
        ),
        Effect.forkDetach({ startImmediately: true }),
      )
      return
    }
    const poke = options?.poke ? options.poke() : true
    if (options?.restart === true && (yield* pendingFor(sessionID)).some((item) => item.sessionID === sessionID)) {
      if (deps.ring) yield* deps.ring(sessionID)
      if (poke) yield* deps.poke(sessionID)
      return
    }
    while (true) {
      const current = held.get(sessionID)
      if (!current || CodeModeAgents.isStopping(sessionID)) return
      const version = yield* readVersion
      const blocking = yield* blockingFor(sessionID)
      if (blocking.length === 0) {
        if (held.get(sessionID) !== current) return
        yield* finishHeld(sessionID, current, { poke })
        return
      }
      if ((yield* readVersion) === version) return
    }
  })

  const recheckAll = Effect.fn("SubagentReport.recheckAll")(function* () {
    yield* Ref.update(localVersion, (n) => n + 1)
    // Re-entrant calls (such as completeBackground inside deliverReport) bump the version and return
    // without blocking; the active holder drains until caught up and re-checks after releasing the
    // permit so a bump racing release is never lost.
    while (true) {
      const target = yield* readVersion
      if ((yield* Ref.get(drainedVersion)) >= target) return
      const ran = yield* Effect.gen(function* () {
        while (true) {
          const seen = yield* readVersion
          for (const sessionID of [...held.keys()]) {
            yield* recheck(sessionID).pipe(
              Effect.catchCause((cause) =>
                Cause.hasInterruptsOnly(cause)
                  ? Effect.failCause(cause)
                  : Effect.logWarning("Failed to recheck held subagent report", { sessionID, cause }).pipe(
                      Effect.asVoid,
                    ),
              ),
            )
          }
          yield* Ref.set(drainedVersion, seen)
          if ((yield* readVersion) === seen) return
        }
      }).pipe(Semaphore.withPermitsIfAvailable(recheckLock, 1))
      if (Option.isNone(ran)) return
    }
  })

  const restoreHeld = Effect.fnUntraced(function* (sessionID: SessionSchema.ID, afterSeq?: number) {
    if (held.has(sessionID)) return
    held.set(sessionID, {
      startedSeq: afterSeq,
      boundGeneration: undefined,
      outcome: { type: "succeeded" },
      restoring: true,
    })
  })

  const cancelIdle = Effect.fnUntraced(function* (
    sessionID: SessionSchema.ID,
    stop: Effect.Effect<void>,
    report: boolean,
  ) {
    const record = held.get(sessionID)
    if (!record) return
    // Remove held state before stopping the tree so settlement listeners cannot report success.
    held.delete(sessionID)
    const stopTree = stop.pipe(
      Effect.catchCause((cause) =>
        Cause.hasInterruptsOnly(cause)
          ? Effect.failCause(cause)
          : Effect.logWarning("Failed to stop held subagent tree", { sessionID, cause }).pipe(Effect.asVoid),
      ),
    )
    if (!report) {
      yield* stopTree
      return
    }
    yield* settleHeldReport(sessionID, record, { outcome: "cancelled", stopTree })
  })

  // Mirrors SubagentJob's cancel hook for a held job provisioned when a child was prompted directly.
  const cancelHeld = (sessionID: SessionSchema.ID) =>
    Effect.gen(function* () {
      if (yield* deps.isActive(sessionID)) return
      const info = yield* deps.jobs.get(sessionID)
      const quiet = info?.quiet === true
      const caller = !quiet && (yield* deps.jobs.isCancelled(sessionID))
      const stop = CodeModeAgents.isStopping(sessionID)
        ? Effect.void
        : deps.stopTree
          ? deps.stopTree(sessionID)
          : deps.jobs.cancelSession(sessionID, { quiet: true }).pipe(Effect.asVoid)
      yield* cancelIdle(sessionID, stop, caller)
    })

  const prepare = Effect.fnUntraced(function* (sessionID: SessionSchema.ID, outcome: SettleOutcome) {
    const period = periods.get(sessionID)
    periods.delete(sessionID)
    const priorHeld = held.get(sessionID)
    // Detach prior held state while evaluating so a concurrent recheck cannot deliver alongside prepare.
    held.delete(sessionID)
    const initial = yield* deps.store.get(sessionID)
    const marker = initial ? CodeModeAgents.sessionMarker(sessionID, initial.metadata) : undefined
    const liveJob = (yield* deps.jobs.get(sessionID))?.status === "running"
    const reportEligible =
      initial?.parentID !== undefined && !Automation.isRunSession(sessionID) && (marker === undefined || liveJob)
    const savedAfterSeq =
      priorHeld === undefined && reportEligible ? yield* deps.jobs.subagentAfterSeq(sessionID) : undefined
    if (shouldHoldOutcome(outcome) && reportEligible && initial?.parentID !== undefined) {
      const startedSeq = priorHeld ? priorHeld.startedSeq : (savedAfterSeq ?? period?.startedSeq)
      const boundGeneration = liveJob ? (period?.boundGeneration ?? priorHeld?.boundGeneration) : undefined
      const interrupt = deps.interrupt
      let provisioned = false
      while (true) {
        const version = yield* readVersion
        const blocking = yield* blockingFor(sessionID)
        if (blocking.length === 0) break
        if (version !== (yield* readVersion)) continue
        if (!provisioned) {
          if (liveJob) {
            yield* deps.jobs.hold(sessionID, startedSeq)
          }
          if (!liveJob) {
            const recovery = {
              kind: "subagent" as const,
              parentSessionID: initial.parentID,
              childSessionID: sessionID,
              agent: initial.agent ?? "subagent",
              description: initial.title ?? "Subagent",
              ...(startedSeq === undefined ? {} : { afterSeq: startedSeq }),
            }
            const waitHeld = deps.jobs.awaitHeld(sessionID).pipe(Effect.as(""))
            yield* deps.jobs.start({
              id: sessionID,
              type: "subagent",
              title: recovery.description,
              recovery,
              background: true,
              held: true,
              cancel: cancelHeld(sessionID),
              run: interrupt
                ? waitHeld.pipe(
                    Effect.onInterrupt(() =>
                      deps.jobs
                        .isCancelled(sessionID)
                        .pipe(Effect.flatMap((cancelled) => (cancelled ? interrupt(sessionID) : Effect.void))),
                    ),
                  )
                : waitHeld,
            })
          }
          provisioned = true
        }
        if ((yield* readVersion) !== version) continue
        // Publish into `held` before re-reading the version (store-then-load): a concurrent blocker
        // removal either sees this record in `held` or advances the version observed below.
        const record: Held = { startedSeq, boundGeneration, outcome }
        held.set(sessionID, record)
        if ((yield* readVersion) !== version) {
          if (held.get(sessionID) !== record || finishing.has(sessionID)) {
            return {
              mode: liveJob ? ("background" as const) : ("none" as const),
              commit: () => deps.store.release(sessionID),
              deliver: Effect.void,
            }
          }
          held.delete(sessionID)
          continue
        }
        yield* Effect.logInfo("Holding subagent report for blocking work", {
          sessionID,
          blockers: blocking.length,
          summary: blocking.slice(0, 5).map((item) =>
            item.kind === "job"
              ? `job:${item.recovery.kind}:${item.id}`
              : item.kind === "inbox"
                ? `inbox:${item.itemType}:${item.sessionID}`
                : `active:${item.sessionID}`,
          ),
        })
        return {
          mode: liveJob ? ("background" as const) : ("none" as const),
          commit: () => deps.store.release(sessionID),
          deliver: Effect.void,
        }
      }
    }
    const wasHeld = priorHeld !== undefined || savedAfterSeq !== undefined
    const cursor = priorHeld ? priorHeld.startedSeq : (savedAfterSeq ?? period?.startedSeq)
    const boundGeneration = period?.boundGeneration ?? priorHeld?.boundGeneration
    const jobState = yield* deps.jobs.prepareSubagentReport(sessionID, boundGeneration)
    // An automation run's child or a Code Mode agent() child finishes quietly; only a follow-up the parent sent through a Job reports back.
    if (
      (!initial?.parentID || Automation.isRunSession(sessionID) || marker !== undefined) &&
      jobState.mode === "none"
    ) {
      return {
        mode: jobState.mode,
        commit: () => deps.store.release(sessionID),
        deliver: Effect.void,
      }
    }
    const box: { postCommit: PostCommit } = { postCommit: { type: "none" } }

    // Runs inside Bus.publish's BEGIN IMMEDIATE transaction: pure flat db.* + Clock only.
    // Never touch Job's SynchronizedRef or open a nested transaction here.
    const commit = () =>
      Effect.gen(function* () {
        box.postCommit = { type: "none" }
        yield* deps.store.release(sessionID)
        const child = yield* deps.store.get(sessionID)
        const parent = child?.parentID ? yield* deps.store.get(child.parentID) : undefined
        if (
          !child?.parentID ||
          !parent ||
          CodeModeAgents.isStopping(sessionID) ||
          (yield* hasInactiveWorkerAncestor(parent.id))
        ) {
          if (jobState.mode === "background") {
            yield* deps.jobs.deleteBackgroundRow(jobState.notificationID)
            box.postCommit = { type: "cleanup", notificationID: jobState.notificationID }
          }
          return
        }
        const resolved = yield* resolveBody(sessionID, outcome, cursor, jobState.mode, wasHeld)
        if (!resolved) return
        const recovery =
          jobState.mode === "background"
            ? jobState.recovery
            : {
                kind: "subagent" as const,
                parentSessionID: child.parentID,
                childSessionID: child.id,
                agent: child.agent ?? "subagent",
                description: child.title ?? "Subagent",
              }
        const report = buildReport(jobState, recovery, resolved)
        yield* deps.jobs.recordSubagentReport(report)
        box.postCommit = { type: "deliver", report }
      })

    const deliver = Effect.uninterruptible(
      Effect.suspend(() => {
        const current = box.postCommit
        if (current.type === "none") return Effect.void
        if (current.type === "cleanup") return deps.jobs.completeBackground(current.notificationID)
        return deliverReport(current.report)
      }),
    )

    return { mode: jobState.mode, commit, deliver }
  })

  return { started, clear, prepare, recheck, recheckAll, restoreHeld, cancelIdle }
}
