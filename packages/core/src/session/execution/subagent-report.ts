export * as SubagentReport from "./subagent-report.js"

import { Automation } from "@opencode/schema/automation"
import { CodeModeAgents } from "../../codemode/agents.js"
import { Cause, Effect, Result } from "effect"
import type { Job } from "../../job.js"
import { SessionBackground } from "../background.js"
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
    "get" | "lastAssistantAfter" | "turnFinalAssistantsAfter" | "release"
  >
  readonly jobs: Job.Interface
  readonly inbox: Inbox
  readonly wake: (sessionID: SessionSchema.ID) => Effect.Effect<void>
  readonly draining: Effect.Effect<ReadonlySet<SessionSchema.ID>>
  /** Location-provided flag predicate; omitted in tests defaults to false. */
  readonly subagentJoinEnabled?: (sessionID: SessionSchema.ID) => Effect.Effect<boolean>
  /** Pending promotable inbox prompts in a Session's subtree; omitted in tests defaults to empty. */
  readonly pending?: (sessionID: SessionSchema.ID) => Effect.Effect<ReadonlyArray<SessionBackground.PendingInbox>>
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
  }) => Effect.Effect<unknown, SessionInbox.LifecycleConflict>
}

type SettleOutcome = Exclude<Outcome, { readonly type: "interrupted"; readonly reason: "shutdown" }>

type Held = {
  readonly startedSeq: number | undefined
  readonly boundGeneration: number | undefined
  readonly outcome: SettleOutcome
}

type PostCommit =
  | { readonly type: "none" }
  | { readonly type: "cleanup"; readonly notificationID: SessionMessage.ID }
  | { readonly type: "deliver"; readonly report: Job.SubagentOutboxReport }

export const make = (deps: Deps) => {
  const periods = new Map<SessionSchema.ID, Period>()
  const held = new Map<SessionSchema.ID, Held>()
  const finishing = new Set<SessionSchema.ID>()
  const joinEnabled = (sessionID: SessionSchema.ID) =>
    deps.subagentJoinEnabled ? deps.subagentJoinEnabled(sessionID) : Effect.succeed(false)
  const pendingFor = (sessionID: SessionSchema.ID) =>
    deps.pending ? deps.pending(sessionID) : Effect.succeed([] as ReadonlyArray<SessionBackground.PendingInbox>)
  const blockingFor = (sessionID: SessionSchema.ID) =>
    Effect.flatMap(deps.draining, (active) =>
      SessionBackground.blocking(deps.jobs, deps.store, sessionID, active, pendingFor),
    )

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
    join: boolean,
  ): Effect.fn.Return<{ readonly status: Exclude<Job.Status, "running">; readonly body: string } | undefined> {
    if (outcome.type === "failed") return { status: "error", body: outcome.error.message }
    if (outcome.type === "interrupted") return { status: "cancelled", body: "Subagent cancelled" }
    if (join) {
      // A corrupt message row must not abort the release or skip the outbox row.
      const assistants = yield* deps.store.turnFinalAssistantsAfter({ sessionID, afterSeq: startedSeq }).pipe(Effect.result)
      if (Result.isFailure(assistants)) return { status: "error", body: assistants.failure.message }
      if (assistants.success.length > 0) {
        return { status: "completed", body: SubagentCompletion.texts(assistants.success) }
      }
      if (mode === "background") return { status: "completed", body: SubagentCompletion.NO_TEXT }
      return undefined
    }
    // A corrupt message row must not abort the release or skip the outbox row.
    const assistant = yield* deps.store.lastAssistantAfter({ sessionID, afterSeq: startedSeq }).pipe(Effect.result)
    if (Result.isFailure(assistant)) return { status: "error", body: assistant.failure.message }
    if (assistant.success !== undefined) {
      return { status: "completed", body: SubagentCompletion.text(assistant.success) }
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

  const deliverReport = Effect.fnUntraced(function* (report: Job.SubagentOutboxReport) {
    const parentID = report.recovery.parentSessionID
    if (
      !(yield* deps.store.get(parentID)) ||
      CodeModeAgents.isStopping(report.recovery.childSessionID) ||
      (yield* hasInactiveWorkerAncestor(parentID))
    ) {
      yield* deps.jobs.completeBackground(report.notificationID)
      return
    }
    const join = yield* joinEnabled(report.recovery.childSessionID)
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
          }),
      },
      deps.jobs,
      report,
      { join },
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
      // The parent may be deleted in the microsecond after the read above, which surfaces as a
      // foreign-key defect from admission. Treat a missing parent as acknowledged work.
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
    if (!delivered) {
      // Retained outbox row: release held work so it does not hang in this process.
      const info = yield* deps.jobs.get(report.recovery.childSessionID)
      if (info?.status === "running") yield* deps.jobs.unhold(report.recovery.childSessionID)
      return
    }
    const parent = yield* deps.store.get(parentID)
    if (parent && !parent.revert && !(yield* hasInactiveWorkerAncestor(parentID))) yield* deps.wake(parentID)
  })

  const finishHeld = Effect.fnUntraced(function* (sessionID: SessionSchema.ID, record: Held) {
    if (finishing.has(sessionID)) return
    finishing.add(sessionID)
    yield* Effect.gen(function* () {
      const jobState = yield* deps.jobs.prepareSubagentReport(sessionID, record.boundGeneration)
      const child = yield* deps.store.get(sessionID)
      const parent = child?.parentID ? yield* deps.store.get(child.parentID) : undefined
      if (
        !child?.parentID ||
        !parent ||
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
      const resolved = yield* resolveBody(sessionID, record.outcome, record.startedSeq, jobState.mode, true)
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
      const report: Job.SubagentOutboxReport = {
        notificationID: jobState.mode === "background" ? jobState.notificationID : SessionMessage.ID.create(),
        recovery: { ...recovery, outstanding: [] },
        status: resolved.status,
        ...(resolved.status === "completed" ? { output: resolved.body } : { error: resolved.body }),
        ...(jobState.mode === "background" ? { startedAt: jobState.startedAt } : {}),
      }
      yield* deps.jobs.recordSubagentReport(report)
      held.delete(sessionID)
      yield* deliverReport(report)
    }).pipe(Effect.ensuring(Effect.sync(() => void finishing.delete(sessionID))))
  })

  const recheck = Effect.fnUntraced(function* (sessionID: SessionSchema.ID) {
    const record = held.get(sessionID)
    if (!record) return
    const active = yield* deps.draining
    if (active.has(sessionID)) return
    const pending = yield* pendingFor(sessionID)
    if (pending.length > 0) {
      yield* deps.wake(sessionID)
      return
    }
    const blocking = yield* blockingFor(sessionID)
    if (blocking.length > 0) return
    yield* finishHeld(sessionID, record)
  })

  const recheckAll = Effect.fn("SubagentReport.recheckAll")(function* () {
    for (const sessionID of [...held.keys()]) {
      yield* recheck(sessionID).pipe(
        Effect.catchCause((cause) =>
          Cause.hasInterruptsOnly(cause)
            ? Effect.failCause(cause)
            : Effect.logWarning("Failed to recheck held subagent report", { sessionID, cause }).pipe(Effect.asVoid),
        ),
      )
    }
  })

  const restoreHeld = Effect.fnUntraced(function* (sessionID: SessionSchema.ID) {
    if (held.has(sessionID)) return
    held.set(sessionID, { startedSeq: undefined, boundGeneration: undefined, outcome: { type: "succeeded" } })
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
    if (finishing.has(sessionID)) {
      yield* stopTree
      return
    }
    finishing.add(sessionID)
    yield* Effect.gen(function* () {
      const jobState = yield* deps.jobs.prepareSubagentReport(sessionID, record.boundGeneration)
      const child = yield* deps.store.get(sessionID)
      const parent = child?.parentID ? yield* deps.store.get(child.parentID) : undefined
      if (
        jobState.mode === "none" ||
        !child?.parentID ||
        !parent ||
        CodeModeAgents.isStopping(sessionID) ||
        (yield* hasInactiveWorkerAncestor(parent.id))
      ) {
        if (jobState.mode === "background") {
          yield* deps.jobs.deleteBackgroundRow(jobState.notificationID)
          yield* deps.jobs.completeBackground(jobState.notificationID)
        }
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
      const report: Job.SubagentOutboxReport = {
        notificationID: jobState.mode === "background" ? jobState.notificationID : SessionMessage.ID.create(),
        recovery: { ...recovery, outstanding: [] },
        status: "cancelled",
        error: "Subagent cancelled",
        ...(jobState.mode === "background" ? { startedAt: jobState.startedAt } : {}),
      }
      yield* deps.jobs.recordSubagentReport(report)
      yield* deliverReport(report)
    }).pipe(Effect.ensuring(Effect.sync(() => void finishing.delete(sessionID))))
    // Stop the child's tree after delivering the cancelled report: stopTree wipes the child's rows
    // (including its own job record), which would otherwise make the report unclaimable.
    yield* stopTree
  })

  const prepare = Effect.fnUntraced(function* (sessionID: SessionSchema.ID, outcome: SettleOutcome) {
    const period = periods.get(sessionID)
    periods.delete(sessionID)
    const priorHeld = held.get(sessionID)
    const initial = yield* deps.store.get(sessionID)
    const marker = initial ? CodeModeAgents.sessionMarker(sessionID, initial.metadata) : undefined
    const liveJob = (yield* deps.jobs.get(sessionID))?.status === "running"
    const reportEligible =
      initial?.parentID !== undefined &&
      !Automation.isRunSession(sessionID) &&
      (marker === undefined || liveJob)
    // joinEnabled acquires the Session's Location instance; root sessions and non-reporting
    // children must not acquire it here or they can deadlock with a concurrent move probe.
    const join = priorHeld !== undefined || reportEligible ? yield* joinEnabled(sessionID) : false
    const holdEligible = join && shouldHoldOutcome(outcome) && reportEligible
    if (holdEligible) {
      const blocking = yield* blockingFor(sessionID)
      if (blocking.length > 0) {
        const startedSeq = priorHeld ? priorHeld.startedSeq : period?.startedSeq
        const boundGeneration = period?.boundGeneration ?? priorHeld?.boundGeneration
        held.set(sessionID, { startedSeq, boundGeneration, outcome })
        yield* deps.jobs.hold(sessionID)
        return {
          mode: liveJob ? ("background" as const) : ("none" as const),
          commit: () => deps.store.release(sessionID, period?.startedSeq),
          deliver: Effect.void,
        }
      }
    }
    const cursor = priorHeld ? priorHeld.startedSeq : period?.startedSeq
    const boundGeneration = period?.boundGeneration ?? priorHeld?.boundGeneration
    if (priorHeld) held.delete(sessionID)
    const jobState = yield* deps.jobs.prepareSubagentReport(sessionID, boundGeneration)
    // An automation run's child or a Code Mode agent() child finishes quietly; only a follow-up the parent sent through a Job reports back.
    if (
      (!initial?.parentID ||
        Automation.isRunSession(sessionID) ||
        marker !== undefined) &&
      jobState.mode === "none"
    ) {
      return {
        mode: jobState.mode,
        commit: () => deps.store.release(sessionID, period?.startedSeq),
        deliver: Effect.void,
      }
    }
    // Under subagent_join the report lists nothing: never build or store an outstanding list.
    const running =
      !join && initial?.parentID
        ? yield* SessionBackground.outstanding(deps.jobs, deps.store, sessionID, yield* deps.draining)
        : []

    const box: { postCommit: PostCommit } = { postCommit: { type: "none" } }

    // Runs inside Bus.publish's BEGIN IMMEDIATE transaction: pure flat db.* + Clock only.
    // Never touch Job's SynchronizedRef or open a nested transaction here.
    const commit = () =>
      Effect.gen(function* () {
        box.postCommit = { type: "none" }
        yield* deps.store.release(sessionID, period?.startedSeq)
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
        const resolved = yield* resolveBody(sessionID, outcome, cursor, jobState.mode, join)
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
        const report: Job.SubagentOutboxReport = {
          notificationID: jobState.mode === "background" ? jobState.notificationID : SessionMessage.ID.create(),
          recovery: { ...recovery, outstanding: running },
          status: resolved.status,
          ...(resolved.status === "completed" ? { output: resolved.body } : { error: resolved.body }),
          ...(jobState.mode === "background" ? { startedAt: jobState.startedAt } : {}),
        }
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
