export * as SubagentReport from "./subagent-report.js"

import { Automation } from "@opencode/schema/automation"
import { CodeModeAgents } from "../../codemode/agents.js"
import { Cause, Effect, Result } from "effect"
import { Flag } from "../../flag.js"
import type { Instance } from "../../instance/service.js"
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
  readonly subagentJoin?: boolean
}

export type Deps = {
  readonly store: Pick<
    SessionStore.Interface,
    "get" | "lastAssistantAfter" | "completedAssistantsAfter" | "turnFinalAssistantsAfter" | "release"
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
  /** Location-provided flag predicate; omitted in tests defaults to false. */
  readonly subagentJoinEnabled?: (
    session: SessionSchema.ID | SessionSchema.Info,
    options?: { readonly requireLive?: boolean },
  ) => Effect.Effect<boolean>
  /** Pending promotable inbox prompts in a Session's subtree; omitted in tests defaults to empty. */
  readonly pending?: (sessionID: SessionSchema.ID) => Effect.Effect<ReadonlyArray<SessionBackground.PendingInbox>>
}

/** Resolves the subagent_join flag through the Session's Location. */
export const subagentJoinEnabledFor = (
  store: Pick<SessionStore.Interface, "get">,
  instances: Pick<Instance.Interface, "provide" | "live">,
) =>
  Effect.fnUntraced(function* (
    sessionOrID: SessionSchema.ID | SessionSchema.Info,
    options?: { readonly requireLive?: boolean },
  ) {
    const session = typeof sessionOrID === "string" ? yield* store.get(sessionOrID) : sessionOrID
    if (!session) return false
    if (options?.requireLive && instances.live) {
      const live = yield* instances.live(session).pipe(Effect.catchDefect(() => Effect.succeed(false)))
      if (!live) return false
    }
    return yield* Flag.Service.use((flags) => Effect.succeed(flags.current().subagent_join.enabled)).pipe(
      instances.provide(session),
      Effect.catchTag("FileSystem.DirectoryNotFoundError", () => Effect.succeed(false)),
      Effect.catchDefect(() => Effect.succeed(false)),
    )
  })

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
}

type PostCommit =
  | { readonly type: "none" }
  | { readonly type: "cleanup"; readonly notificationID: SessionMessage.ID }
  | { readonly type: "deliver"; readonly report: Job.SubagentOutboxReport }

export const make = (deps: Deps) => {
  const periods = new Map<SessionSchema.ID, Period>()
  const held = new Map<SessionSchema.ID, Held>()
  const finishing = new Set<SessionSchema.ID>()
  const pendingRechecks = new Set<SessionSchema.ID>()
  let settledVersion = 0
  const joinEnabled = (session: SessionSchema.ID | SessionSchema.Info, options?: { readonly requireLive?: boolean }) =>
    deps.subagentJoinEnabled ? deps.subagentJoinEnabled(session, options) : Effect.succeed(false)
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

  const setJoin = (sessionID: SessionSchema.ID, subagentJoin: boolean) => {
    const period = periods.get(sessionID)
    if (period) periods.set(sessionID, { ...period, subagentJoin })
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
    // A corrupt message row must not abort the release or skip the outbox row.
    const assistants = yield* (
      join
        ? deps.store.turnFinalAssistantsAfter({ sessionID, afterSeq: startedSeq })
        : startedSeq === undefined
          ? deps.store.lastAssistantAfter({ sessionID }).pipe(Effect.map((last) => (last ? [last] : [])))
          : deps.store.completedAssistantsAfter({ sessionID, afterSeq: startedSeq }).pipe(Effect.map(terminalReplies))
    ).pipe(Effect.result)
    if (Result.isFailure(assistants)) return { status: "error", body: assistants.failure.message }
    if (assistants.success.length > 0) {
      return { status: "completed", body: SubagentCompletion.texts(assistants.success) }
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
    join: boolean,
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
      const resolved =
        options.outcome === "cancelled"
          ? ({ status: "cancelled" as const, body: "Subagent cancelled" } as const)
          : yield* resolveBody(sessionID, record.outcome, record.startedSeq, jobState.mode, true)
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
      yield* deliverReport(report, true, options.poke === undefined ? undefined : { poke: options.poke })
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
    if (yield* deps.isActive(sessionID)) {
      if (!deps.awaitIdle || pendingRechecks.has(sessionID)) return
      pendingRechecks.add(sessionID)
      yield* deps.awaitIdle(sessionID).pipe(
        Effect.andThen(
          Effect.suspend(() => {
            pendingRechecks.delete(sessionID)
            return recheck(sessionID, options)
          }),
        ),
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
    const pending = yield* pendingFor(sessionID)
    if (options?.restart === true && pending.length > 0) {
      const own = pending.filter((item) => item.sessionID === sessionID)
      if (own.length === 0) return
      if (deps.ring) yield* deps.ring(sessionID)
      if (poke) yield* deps.poke(sessionID)
      return
    }
    const blocking = yield* blockingFor(sessionID)
    if (blocking.length > 0) return
    yield* finishHeld(sessionID, record, { poke })
  })

  const recheckAll = Effect.fn("SubagentReport.recheckAll")(function* () {
    settledVersion++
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

  const restoreHeld = Effect.fnUntraced(function* (sessionID: SessionSchema.ID, afterSeq?: number) {
    if (held.has(sessionID)) return
    held.set(sessionID, { startedSeq: afterSeq, boundGeneration: undefined, outcome: { type: "succeeded" } })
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

  const prepare = Effect.fnUntraced(function* (sessionID: SessionSchema.ID, outcome: SettleOutcome) {
    const period = periods.get(sessionID)
    periods.delete(sessionID)
    const priorHeld = held.get(sessionID)
    const observedJoin = priorHeld === undefined ? period?.subagentJoin : undefined
    // With subagent_join observed off during the drain, mark the Job settling before reading the
    // Session or touching its Location, matching the flag-off path exactly.
    const flagOffAtDrain = observedJoin === false
    const earlyJobState = flagOffAtDrain
      ? yield* deps.jobs.prepareSubagentReport(sessionID, period?.boundGeneration)
      : undefined
    const initial = yield* deps.store.get(sessionID)
    const marker = initial ? CodeModeAgents.sessionMarker(sessionID, initial.metadata) : undefined
    const liveJob = flagOffAtDrain ? false : (yield* deps.jobs.get(sessionID))?.status === "running"
    const reportEligible =
      initial?.parentID !== undefined && !Automation.isRunSession(sessionID) && (marker === undefined || liveJob)
    // joinEnabled acquires the Session's Location instance; root sessions, non-reporting
    // children, and failed turns whose Location is not already live skip it so a stuck
    // Location cannot deadlock settlement.
    const join =
      priorHeld !== undefined
        ? yield* joinEnabled(initial ?? sessionID)
        : observedJoin !== undefined
          ? observedJoin
          : reportEligible && initial
            ? shouldHoldOutcome(outcome)
              ? yield* joinEnabled(initial)
              : outcome.type === "failed"
                ? yield* joinEnabled(initial, { requireLive: true })
                : false
            : false
    const savedAfterSeq = join && priorHeld === undefined ? yield* deps.jobs.subagentAfterSeq(sessionID) : undefined
    const holdEligible = join && shouldHoldOutcome(outcome) && reportEligible
    if (holdEligible) {
      const startedSeq = priorHeld ? priorHeld.startedSeq : (savedAfterSeq ?? period?.startedSeq)
      const boundGeneration = period?.boundGeneration ?? priorHeld?.boundGeneration
      let provisioned = false
      let heldNow = false
      while (true) {
        const version = settledVersion
        const blocking = yield* blockingFor(sessionID)
        if (blocking.length === 0) {
          held.delete(sessionID)
          break
        }
        if (version !== settledVersion) continue
        if (initial?.parentID === undefined) break
        held.set(sessionID, { startedSeq, boundGeneration, outcome })
        if (!provisioned) {
          if (liveJob) {
            yield* deps.jobs.hold(sessionID, startedSeq)
          } else {
            const recovery = {
              kind: "subagent" as const,
              parentSessionID: initial.parentID,
              childSessionID: sessionID,
              agent: initial.agent ?? "subagent",
              description: initial.title ?? "Subagent",
              ...(startedSeq === undefined ? {} : { afterSeq: startedSeq }),
            }
            yield* deps.jobs.start({
              id: sessionID,
              type: "subagent",
              title: recovery.description,
              recovery,
              background: true,
              held: true,
              run: deps.jobs.awaitHeld(sessionID).pipe(Effect.as("")),
            })
          }
          provisioned = true
        }
        if (version === settledVersion) {
          heldNow = true
          break
        }
      }
      if (heldNow) {
        return {
          mode: liveJob ? ("background" as const) : ("none" as const),
          commit: () => deps.store.release(sessionID),
          deliver: Effect.void,
        }
      }
    }
    const cursor = priorHeld ? priorHeld.startedSeq : (savedAfterSeq ?? period?.startedSeq)
    const boundGeneration = period?.boundGeneration ?? priorHeld?.boundGeneration
    if (priorHeld) held.delete(sessionID)
    const jobState = earlyJobState ?? (yield* deps.jobs.prepareSubagentReport(sessionID, boundGeneration))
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
        return deliverReport(current.report, join)
      }),
    )

    return { mode: jobState.mode, commit, deliver }
  })

  return { started, setJoin, clear, prepare, recheck, recheckAll, restoreHeld, cancelIdle }
}

// Coalesced wakes can produce several replies before idle. Keep client tool narration
// out of the report unless the entire busy period consisted of tool steps.
function terminalReplies(assistants: ReadonlyArray<SessionMessage.Assistant>) {
  const terminal = assistants.filter(
    (message) => !message.content.some((part) => part.type === "tool" && part.executed !== true),
  )
  return terminal.length > 0 ? terminal : assistants.slice(-1)
}
