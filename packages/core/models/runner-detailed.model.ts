/**
 * Detailed stress-test Tear model of OpenCode's core session runner.
 *
 * Models the real subtle mechanics and race windows across:
 * - packages/core/src/session/session.ts (prompt, synthetic, compact, move, steerInbox, queueInbox, cancelInbox, interrupt, revert)
 * - packages/core/src/session/inbox.ts (plan, reconcile, admit, admitCompaction, retireWakes)
 * - packages/core/src/session/run-coordinator.ts (wake doorbell coalescing, loop, interrupt during draining/settling, settle)
 * - packages/core/src/session/runner/index.ts (reach)
 * - packages/core/src/session/runner/llm.ts (drain, advanceToStep, runStep, compaction, move handoff, retry)
 * - packages/core/src/session/execution.ts (write-ahead claim, shutdown vs user interrupt, resume steering)
 * - packages/core/src/session/execution/restart.ts (resumeAttempts budget, wakeOnRestart, revert guard)
 */
import { choice, exact, fair, live, model, type Choice, type Model } from "@anomaly/tear/mbt"

export type Delivery = "steer" | "queue"
export type Promotable = "input" | "steer"
export type Reach = "steer" | "control" | "input"
export type PositionTag = "fresh" | "continue" | "betweenTurns"
export type InboxItemType = "user" | "synthetic" | "compaction" | "move"
export type DetailedPhase = "idle" | "draining" | "stopping" | "settling" | "suspended"
export type InterruptReason = "user" | "shutdown"
export type DetailedOutcome = "none" | "succeeded" | "failed" | "interrupted"

export interface DetailedInboxItem {
  readonly id: string
  readonly type: InboxItemType
  readonly delivery: Delivery
  readonly seq: number
  readonly wakeOnRestart: boolean
}

export interface DetailedMessage {
  readonly id: string
  readonly type: InboxItemType
  readonly seq: number
}

export type BoundaryDecision =
  | { readonly _tag: "Control"; readonly item: DetailedInboxItem }
  | { readonly _tag: "Promote"; readonly items: readonly DetailedInboxItem[] }
  | { readonly _tag: "Parked" }
  | { readonly _tag: "Empty" }

export interface DetailedRunnerState {
  readonly phase: DetailedPhase
  /** Active drain's promotable scope (`RunCoordinator` `execution.scope`). */
  readonly scope: Promotable
  /** Whether the initial fresh drain is forced (`Fresh(forced)`). */
  readonly force: boolean
  /** Coalesced doorbell (`RunCoordinator` `execution.pendingWake`). */
  readonly pendingWake: Promotable | null
  readonly interruptionReason: InterruptReason | null
  /** Terminal outcome waiting to be committed by `settle`. */
  readonly pendingTerminal: Exclude<DetailedOutcome, "none"> | null
  /** Runner position (`SessionRunner.Position`). */
  readonly at: PositionTag
  readonly entering: boolean
  readonly step: number
  readonly stepActive: boolean
  /** Durable execution claim (`time_suspended != null`). */
  readonly claim: boolean
  /** Durable per-turn restart attempt counter (`SessionRestart`). */
  readonly resumeAttempts: number
  /** Pending-only inbox ordered by admission `seq`. */
  readonly inbox: readonly DetailedInboxItem[]
  /** Durable delivered messages/controls ordered by `seq`. */
  readonly messages: readonly DetailedMessage[]
  readonly revert: { readonly boundarySeq: number } | null
  readonly compactionRunning: boolean
  readonly retrying: boolean
  /** Monotonic idle settlement counter (strictly incremented on non-shutdown settle). */
  readonly timeIdle: number
  readonly outcome: DetailedOutcome
  readonly nextSeq: number
  readonly nextPromptId: number
  /** Ghost witnesses for structural invariants verified in `check(s)`. */
  readonly queuedPromotedDuringContinue: boolean
  readonly compactionCrossedSteeredMove: boolean
}

export type DetailedRunnerAction =
  | {
      readonly kind: "prompt"
      readonly delivery: Delivery
      readonly resume: boolean
      readonly duplicateId: string | null
    }
  | { readonly kind: "synthetic" }
  | { readonly kind: "compact"; readonly delivery: Delivery }
  | { readonly kind: "move"; readonly delivery: Delivery }
  | { readonly kind: "steerInbox"; readonly id: string }
  | { readonly kind: "queueInbox"; readonly id: string }
  | { readonly kind: "cancelInbox"; readonly id: string }
  | { readonly kind: "drainBoundary" }
  | { readonly kind: "compactionDone" }
  | { readonly kind: "stepComplete" }
  | { readonly kind: "stepContinue" }
  | { readonly kind: "stepRetry" }
  | { readonly kind: "retryDone" }
  | { readonly kind: "stepFail" }
  | { readonly kind: "interrupt"; readonly reason: InterruptReason; readonly resume: boolean }
  | { readonly kind: "finishStopping" }
  | { readonly kind: "wake"; readonly scope: Promotable }
  | { readonly kind: "settle" }
  | { readonly kind: "revertStage"; readonly boundarySeq: number }
  | { readonly kind: "revertClear" }
  | { readonly kind: "revertCommit" }
  | { readonly kind: "crash" }
  | { readonly kind: "restart" }
  | { readonly kind: "restartWake" }

export interface DetailedRunnerObs {
  readonly phase: DetailedPhase
  readonly claim: boolean
  readonly inboxCount: number
  readonly messageCount: number
  readonly outcome: DetailedOutcome
  readonly timeIdle: number
}

export const MAX_RESUME_ATTEMPTS = 2
export const MAX_ADMISSIONS = 3
export const MAX_STEPS = 2
export const MAX_TIME_IDLE = 5

function isPromptItem(item: DetailedInboxItem): boolean {
  return item.type === "user" || item.type === "synthetic"
}

function isControlItem(item: DetailedInboxItem): boolean {
  return item.type === "compaction" || item.type === "move"
}

/**
 * Mirrors `SessionRunner.reach` in `packages/core/src/session/runner/index.ts`.
 *
 * A step boundary mid-turn (`continue`, not entering) takes steers only. Entry and idle
 * boundaries also take a queued control at the queue head, and a queued prompt there unless
 * the drain only settles steered intent. A continued turn never takes queued prompts.
 */
export function boundaryReach(at: PositionTag, entering: boolean, promotable: Promotable): Reach {
  if (at === "continue") return entering ? "control" : "steer"
  return promotable === "steer" ? "control" : "input"
}

/**
 * Mirrors `SessionInbox.plan` in `packages/core/src/session/inbox.ts`.
 *
 * Plans one boundary over the pending items in admission order:
 * 1. Leading steered prompts (`takeWhile(steers, isPrompt)`).
 * 2. First steered control (`compaction | move`) among steers:
 *    - Steered compaction hoists ahead of earlier steered prompts.
 *    - Steered move is never crossed: prompts before it promote first.
 * 3. Otherwise leading steered prompts batch-promote together in admission order.
 * 4. With no steers, the head queued item goes alone if `reach` allows its kind:
 *    - Queued prompt promotes only at `reach === "input"`, else `Parked`.
 *    - Queued control runs at `reach !== "steer"`, else `Parked`.
 *    - A queued control behind a queued prompt stays parked behind it.
 */
export function planBoundary(
  pending: readonly DetailedInboxItem[],
  reach: Reach,
): BoundaryDecision {
  const steers = pending.filter((item) => item.delivery === "steer")
  const prompts: DetailedInboxItem[] = []
  for (const item of steers) {
    if (isPromptItem(item)) prompts.push(item)
    else break
  }
  const control = steers.find(isControlItem)
  if (control && (prompts.length === 0 || control.type === "compaction")) {
    return { _tag: "Control", item: control }
  }
  if (prompts.length > 0) {
    return { _tag: "Promote", items: prompts }
  }
  const queued = pending.find((item) => item.delivery === "queue")
  if (!queued) return { _tag: "Empty" }
  if (isPromptItem(queued)) {
    return reach === "input" ? { _tag: "Promote", items: [queued] } : { _tag: "Parked" }
  }
  return reach === "steer" ? { _tag: "Parked" } : { _tag: "Control", item: queued }
}

/** Coalesces doorbells: `"input"` subsumes `"steer"` (`RunCoordinator.wake` in `run-coordinator.ts`). */
export function coalesceWake(current: Promotable | null, incoming: Promotable): Promotable {
  return current === "input" ? "input" : incoming
}

function applyWake(s: DetailedRunnerState, scope: Promotable): DetailedRunnerState {
  if (s.phase === "idle") {
    return {
      ...s,
      phase: "draining",
      claim: true,
      scope,
      force: false,
      pendingWake: null,
      interruptionReason: null,
      pendingTerminal: null,
      at: "fresh",
      entering: true,
      step: 1,
      stepActive: false,
      compactionRunning: false,
      retrying: false,
    }
  }
  if (s.phase === "draining" || s.phase === "stopping" || s.phase === "settling") {
    return {
      ...s,
      pendingWake: coalesceWake(s.pendingWake, scope),
    }
  }
  return s
}

function applyRevertCommit(s: DetailedRunnerState): DetailedRunnerState {
  if (s.revert === null) return s
  const boundarySeq = s.revert.boundarySeq
  return {
    ...s,
    messages: s.messages.filter((m) => m.seq < boundarySeq),
    inbox: s.inbox.filter((i) => i.seq < boundarySeq),
    revert: null,
  }
}

function observe(s: DetailedRunnerState): DetailedRunnerObs {
  return {
    phase: s.phase,
    claim: s.claim,
    inboxCount: s.inbox.length,
    messageCount: s.messages.length,
    outcome: s.outcome,
    timeIdle: s.timeIdle,
  }
}

function isActivePhase(phase: DetailedPhase): boolean {
  return phase === "draining" || phase === "stopping" || phase === "settling"
}

export const runnerDetailedModel: Model<
  DetailedRunnerState,
  DetailedRunnerAction,
  DetailedRunnerObs
> = model<DetailedRunnerState, DetailedRunnerAction, DetailedRunnerObs>({
  id: "core-session-runner-detailed",
  description:
    "Detailed stress-test model of OpenCode's core session runner (inbox planning, RunCoordinator doorbell coalescing, drain/step/retry, revert, compaction, move, interrupt, crash/restart)",

  initial(): DetailedRunnerState {
    return {
      phase: "idle",
      scope: "input",
      force: false,
      pendingWake: null,
      interruptionReason: null,
      pendingTerminal: null,
      at: "fresh",
      entering: true,
      step: 1,
      stepActive: false,
      claim: false,
      resumeAttempts: 0,
      inbox: [],
      messages: [],
      revert: null,
      compactionRunning: false,
      retrying: false,
      timeIdle: 0,
      outcome: "none",
      nextSeq: 1,
      nextPromptId: 0,
      queuedPromotedDuringContinue: false,
      compactionCrossedSteeredMove: false,
    }
  },

  choices(s): Choice<DetailedRunnerAction>[] {
    if (s.phase === "suspended") {
      return [choice({ kind: "restart" })]
    }

    const actions: Choice<DetailedRunnerAction>[] = []

    // Admissions (bounded by MAX_ADMISSIONS for finite-state exploration)
    if (s.nextPromptId < MAX_ADMISSIONS) {
      actions.push(choice({ kind: "prompt", delivery: "steer", resume: true, duplicateId: null }))
      actions.push(choice({ kind: "prompt", delivery: "queue", resume: true, duplicateId: null }))
      actions.push(choice({ kind: "prompt", delivery: "queue", resume: false, duplicateId: null }))
      actions.push(choice({ kind: "synthetic" }))
      actions.push(choice({ kind: "compact", delivery: "steer" }))
      actions.push(choice({ kind: "compact", delivery: "queue" }))
      if (!s.inbox.some((i) => i.type === "move")) {
        actions.push(choice({ kind: "move", delivery: "steer" }))
        actions.push(choice({ kind: "move", delivery: "queue" }))
      }
    }

    // Duplicate-ID prompt retry proving first-admission-wins idempotency (SessionInbox.reconcile)
    if (s.revert === null && s.timeIdle < MAX_TIME_IDLE) {
      const existingUser =
        s.inbox.find((i) => i.type === "user") ?? s.messages.find((m) => m.type === "user")
      if (existingUser) {
        actions.push(
          choice({
            kind: "prompt",
            delivery: "steer",
            resume: true,
            duplicateId: existingUser.id,
          }),
        )
      }
    }

    // Pending inbox mutations (Session.steerInbox / queueInbox / cancelInbox)
    for (const item of s.inbox) {
      if (item.delivery === "queue") {
        actions.push(choice({ kind: "steerInbox", id: item.id }))
      } else {
        actions.push(choice({ kind: "queueInbox", id: item.id }))
      }
      actions.push(choice({ kind: "cancelInbox", id: item.id }))
    }

    // Active coordinator & runner transitions
    if (s.phase === "draining") {
      if (s.compactionRunning) {
        actions.push(choice({ kind: "compactionDone" }))
      } else if (s.stepActive) {
        if (s.retrying) {
          actions.push(choice({ kind: "retryDone" }))
        } else {
          actions.push(choice({ kind: "stepComplete" }))
          if (s.step < MAX_STEPS) {
            actions.push(choice({ kind: "stepContinue" }))
          }
          actions.push(choice({ kind: "stepRetry" }))
          actions.push(choice({ kind: "stepFail" }))
        }
      } else {
        actions.push(choice({ kind: "drainBoundary" }))
      }

      actions.push(choice({ kind: "interrupt", reason: "user", resume: false }))
      actions.push(choice({ kind: "interrupt", reason: "user", resume: true }))
      actions.push(choice({ kind: "interrupt", reason: "shutdown", resume: false }))
    }

    if (s.phase === "stopping") {
      actions.push(choice({ kind: "finishStopping" }))
    }

    if (s.phase === "settling") {
      actions.push(choice({ kind: "settle" }))
      // Interrupt during settling clears pendingWake without changing terminal (`RunCoordinator.interrupt`)
      actions.push(choice({ kind: "interrupt", reason: "user", resume: false }))
    }

    // Doorbell coalescing during active phases (`RunCoordinator.wake`)
    if (isActivePhase(s.phase)) {
      if (s.pendingWake !== "input") {
        actions.push(choice({ kind: "wake", scope: "input" }))
      }
      if (s.pendingWake !== "steer") {
        actions.push(choice({ kind: "wake", scope: "steer" }))
      }
      actions.push(choice({ kind: "crash" }))
    }

    // Idle-only operations: revert & wakeOnRestart recovery
    if (s.phase === "idle" && !s.claim) {
      if (s.revert === null && s.messages.length > 0 && s.timeIdle < MAX_TIME_IDLE) {
        const lastMsg = s.messages[s.messages.length - 1]!
        actions.push(choice({ kind: "revertStage", boundarySeq: lastMsg.seq }))
        if (s.messages.length > 1) {
          actions.push(choice({ kind: "revertStage", boundarySeq: s.messages[0]!.seq }))
        }
      }
      if (s.revert !== null) {
        if (s.timeIdle < MAX_TIME_IDLE) {
          actions.push(choice({ kind: "revertClear" }))
        }
        actions.push(choice({ kind: "revertCommit" }))
      }
      if (s.revert === null && s.inbox.some((i) => i.wakeOnRestart)) {
        actions.push(choice({ kind: "restartWake" }))
      }
    }

    return actions
  },

  step(s, action) {
    let next: DetailedRunnerState = s

    switch (action.kind) {
      case "prompt": {
        if (action.duplicateId !== null) {
          // SessionInbox.reconcile: first-admission-wins idempotency, no duplicate row.
          next = action.resume && s.revert === null ? applyWake(s, "input") : s
          break
        }
        const committed = applyRevertCommit(s)
        const item: DetailedInboxItem = {
          id: `u${committed.nextPromptId}`,
          type: "user",
          delivery: action.delivery,
          seq: committed.nextSeq,
          wakeOnRestart: false,
        }
        const admitted: DetailedRunnerState = {
          ...committed,
          inbox: [...committed.inbox, item],
          nextSeq: committed.nextSeq + 1,
          nextPromptId: committed.nextPromptId + 1,
        }
        next = action.resume ? applyWake(admitted, "input") : admitted
        break
      }

      case "synthetic": {
        // Admits behind staged revert WITHOUT committing revert and WITHOUT waking.
        const item: DetailedInboxItem = {
          id: `s${s.nextPromptId}`,
          type: "synthetic",
          delivery: "steer",
          seq: s.nextSeq,
          wakeOnRestart: true,
        }
        next = {
          ...s,
          inbox: [...s.inbox, item],
          nextSeq: s.nextSeq + 1,
          nextPromptId: s.nextPromptId + 1,
        }
        break
      }

      case "compact": {
        // Session.compact: commits staged revert, dedupes at most 1 pending compaction, wakes.
        const committed = applyRevertCommit(s)
        const alreadyPending = committed.inbox.some((i) => i.type === "compaction")
        const admitted: DetailedRunnerState = alreadyPending
          ? committed
          : {
              ...committed,
              inbox: [
                ...committed.inbox,
                {
                  id: `c${committed.nextPromptId}`,
                  type: "compaction",
                  delivery: action.delivery,
                  seq: committed.nextSeq,
                  wakeOnRestart: false,
                },
              ],
              nextSeq: committed.nextSeq + 1,
              nextPromptId: committed.nextPromptId + 1,
            }
        next = applyWake(admitted, "input")
        break
      }

      case "move": {
        const committed = applyRevertCommit(s)
        const item: DetailedInboxItem = {
          id: `m${committed.nextPromptId}`,
          type: "move",
          delivery: action.delivery,
          seq: committed.nextSeq,
          wakeOnRestart: false,
        }
        const admitted: DetailedRunnerState = {
          ...committed,
          inbox: [...committed.inbox, item],
          nextSeq: committed.nextSeq + 1,
          nextPromptId: committed.nextPromptId + 1,
        }
        next = applyWake(admitted, "input")
        break
      }

      case "steerInbox": {
        const inbox = s.inbox.map((item) =>
          item.id === action.id ? { ...item, delivery: "steer" as const } : item,
        )
        const updated: DetailedRunnerState = { ...s, inbox }
        next = s.revert === null ? applyWake(updated, "input") : updated
        break
      }

      case "queueInbox": {
        const inbox = s.inbox.map((item) =>
          item.id === action.id ? { ...item, delivery: "queue" as const } : item,
        )
        next = { ...s, inbox }
        break
      }

      case "cancelInbox": {
        const inbox = s.inbox.filter((item) => item.id !== action.id)
        next = { ...s, inbox }
        break
      }

      case "drainBoundary": {
        const reach = boundaryReach(s.at, s.entering, s.scope)
        const decision = planBoundary(s.inbox, reach)

        if (decision._tag === "Control") {
          const item = decision.item
          // Check whether compaction illegally crossed an earlier steered move.
          const earlierSteeredMove = s.inbox.some(
            (other) =>
              other.type === "move" && other.delivery === "steer" && other.seq < item.seq,
          )
          const crossed = item.type === "compaction" && earlierSteeredMove

          const remaining = s.inbox.filter((i) => i.id !== item.id)
          const messages: DetailedMessage[] = [
            ...s.messages,
            { id: item.id, type: item.type, seq: item.seq },
          ]
          const steered = item.delivery === "steer"
          const resetTurn = s.at !== "continue" && !steered

          if (item.type === "move") {
            // Move handoff: preserves Continue(step); Fresh becomes unforced; entering becomes true.
            next = {
              ...s,
              inbox: remaining,
              messages,
              force: s.at === "fresh" ? false : s.force,
              entering: true,
              step: resetTurn ? 1 : s.step,
              compactionCrossedSteeredMove: s.compactionCrossedSteeredMove || crossed,
            }
          } else {
            // Manual compaction starts; finishes via compactionDone.
            next = {
              ...s,
              inbox: remaining,
              messages,
              compactionRunning: true,
              entering: resetTurn ? true : s.entering,
              step: resetTurn ? 1 : s.step,
              compactionCrossedSteeredMove: s.compactionCrossedSteeredMove || crossed,
            }
          }
          break
        }

        if (decision._tag === "Promote") {
          const promotedIds = new Set(decision.items.map((i) => i.id))
          const promotedQueued = decision.items.some((i) => i.delivery === "queue")
          const remaining = s.inbox.filter((i) => !promotedIds.has(i.id))
          const appended: DetailedMessage[] = decision.items.map((i) => ({
            id: i.id,
            type: i.type,
            seq: i.seq,
          }))
          next = {
            ...s,
            inbox: remaining,
            messages: [...s.messages, ...appended],
            step: 1,
            stepActive: true,
            queuedPromotedDuringContinue:
              s.queuedPromotedDuringContinue || (s.at === "continue" && promotedQueued),
          }
          break
        }

        // Empty or Parked
        if ((s.at === "fresh" && s.force) || s.at === "continue") {
          next = {
            ...s,
            stepActive: true,
          }
        } else if (s.pendingWake !== null) {
          // RunCoordinator.loop: doorbell rung mid-drain -> loop drains again.
          next = {
            ...s,
            scope: s.pendingWake,
            pendingWake: null,
            force: false,
            at: "fresh",
            entering: true,
            step: 1,
            stepActive: false,
          }
        } else {
          // Drain complete, no doorbell -> enter settling window.
          next = {
            ...s,
            phase: "settling",
            pendingTerminal: "succeeded",
            stepActive: false,
          }
        }
        break
      }

      case "compactionDone": {
        next = {
          ...s,
          compactionRunning: false,
          force: s.at === "fresh" ? false : s.force,
        }
        break
      }

      case "stepComplete": {
        next = {
          ...s,
          stepActive: false,
          at: "betweenTurns",
          entering: false,
          step: s.step + 1,
        }
        break
      }

      case "stepContinue": {
        next = {
          ...s,
          stepActive: false,
          at: "continue",
          entering: false,
          step: s.step + 1,
        }
        break
      }

      case "stepRetry": {
        next = { ...s, retrying: true }
        break
      }

      case "retryDone": {
        next = { ...s, retrying: false }
        break
      }

      case "stepFail": {
        next = {
          ...s,
          phase: "settling",
          stepActive: false,
          retrying: false,
          pendingTerminal: "failed",
        }
        break
      }

      case "interrupt": {
        if (s.phase === "settling") {
          // Settlement window: clear pendingWake, do not change terminal or reason (`RunCoordinator.interrupt`).
          next = { ...s, pendingWake: null }
          break
        }
        if (s.phase !== "draining") {
          next = s
          break
        }
        // User interrupt retires wakeOnRestart flags (`SessionExecution.interrupt`).
        const inbox =
          action.reason === "user"
            ? s.inbox.map((item) =>
                item.wakeOnRestart ? { ...item, wakeOnRestart: false } : item,
              )
            : s.inbox
        // Resume only rings a "steer" doorbell if planBoundary(inbox, "control") is Control or Promote (`SessionExecution.interrupt`).
        let pendingWake: Promotable | null = null
        if (action.reason === "user" && action.resume) {
          const decision = planBoundary(inbox, "control")
          if (decision._tag === "Control" || decision._tag === "Promote") {
            pendingWake = "steer"
          }
        }
        next = {
          ...s,
          phase: "stopping",
          inbox,
          pendingWake,
          interruptionReason: action.reason,
        }
        break
      }

      case "finishStopping": {
        next = {
          ...s,
          phase: "settling",
          compactionRunning: false,
          retrying: false,
          stepActive: false,
          pendingTerminal: "interrupted",
        }
        break
      }

      case "wake": {
        next = applyWake(s, action.scope)
        break
      }

      case "settle": {
        if (s.interruptionReason === "shutdown") {
          // Shutdown preserves claim and leaves timeIdle, outcome, and resumeAttempts untouched (`SessionExecution` settlement).
          next = {
            ...s,
            phase: "suspended",
            pendingWake: null,
            interruptionReason: null,
            pendingTerminal: null,
            at: "fresh",
            entering: true,
            step: 1,
            stepActive: false,
            compactionRunning: false,
            retrying: false,
            force: false,
          }
          break
        }

        const terminalOutcome: Exclude<DetailedOutcome, "none"> =
          s.pendingTerminal ?? "succeeded"

        if (s.pendingWake !== null) {
          // Doorbell survived into settle -> start successor execution (`RunCoordinator.settle`).
          next = {
            ...s,
            phase: "draining",
            claim: true,
            scope: s.pendingWake,
            force: false,
            pendingWake: null,
            interruptionReason: null,
            pendingTerminal: null,
            at: "fresh",
            entering: true,
            step: 1,
            stepActive: false,
            compactionRunning: false,
            retrying: false,
            resumeAttempts: 0,
            timeIdle: s.timeIdle + 1,
            outcome: terminalOutcome,
          }
        } else {
          // Doorbell quiet -> release claim and go idle.
          next = {
            ...s,
            phase: "idle",
            claim: false,
            scope: "input",
            force: false,
            pendingWake: null,
            interruptionReason: null,
            pendingTerminal: null,
            at: "fresh",
            entering: true,
            step: 1,
            stepActive: false,
            compactionRunning: false,
            retrying: false,
            resumeAttempts: 0,
            timeIdle: s.timeIdle + 1,
            outcome: terminalOutcome,
          }
        }
        break
      }

      case "revertStage": {
        next = {
          ...s,
          revert: { boundarySeq: action.boundarySeq },
        }
        break
      }

      case "revertClear": {
        // Session.revert.clear clears staged revert and wakes (`Session.revert.clear`).
        next = applyWake({ ...s, revert: null }, "input")
        break
      }

      case "revertCommit": {
        next = applyRevertCommit(s)
        break
      }

      case "crash": {
        // Drops all process-local state while preserving durable claim, inbox, messages, revert, resumeAttempts.
        next = {
          ...s,
          phase: "suspended",
          pendingWake: null,
          interruptionReason: null,
          pendingTerminal: null,
          at: "fresh",
          entering: true,
          step: 1,
          stepActive: false,
          compactionRunning: false,
          retrying: false,
          force: false,
        }
        break
      }

      case "restart": {
        // SessionRestart.prepareResume (`execution/restart.ts`)
        const attempts = s.resumeAttempts + 1
        if (attempts > MAX_RESUME_ATTEMPTS) {
          // Exhausted budget -> terminalize as failed, release claim, reset counter.
          next = {
            ...s,
            phase: "idle",
            claim: false,
            resumeAttempts: 0,
            outcome: "failed",
            timeIdle: s.timeIdle + 1,
            scope: "input",
            force: false,
            at: "fresh",
            entering: true,
            step: 1,
          }
        } else {
          next = {
            ...s,
            phase: "draining",
            claim: true,
            resumeAttempts: attempts,
            scope: "input",
            force: true,
            at: "fresh",
            entering: true,
            step: 1,
            stepActive: false,
          }
        }
        break
      }

      case "restartWake": {
        // Wakes idle sessions with wakeOnRestart rows only if not reverted (`execution/restart.ts`).
        const inbox = s.inbox.map((i) =>
          i.wakeOnRestart ? { ...i, wakeOnRestart: false } : i,
        )
        next = applyWake({ ...s, inbox }, "input")
        break
      }
    }

    return { next, expect: exact(observe(next)) }
  },

  terminal(s): boolean {
    // Legitimate terminal when idle with admission budget exhausted and no remaining enabled idle actions.
    return (
      s.phase === "idle" &&
      !s.claim &&
      s.inbox.length === 0 &&
      s.revert === null &&
      s.nextPromptId >= MAX_ADMISSIONS &&
      (s.messages.length === 0 || s.timeIdle >= MAX_TIME_IDLE)
    )
  },

  check(s): string[] {
    const violations: string[] = []

    // Claim <-> phase equivalence
    const expectsClaim = s.phase !== "idle"
    if (s.claim !== expectsClaim) {
      violations.push(`claim invariant violated: phase=${s.phase} but claim=${s.claim}`)
    }

    // Disjoint pending-only inbox & messages, unique IDs, strictly increasing seq
    const seenIds = new Set<string>()
    let prevMsgSeq = 0
    for (const msg of s.messages) {
      if (seenIds.has(msg.id)) {
        violations.push(`duplicate message ID: ${msg.id}`)
      }
      seenIds.add(msg.id)
      if (msg.seq <= 0) {
        violations.push(`non-positive message seq: ${msg.seq}`)
      }
      // Note: messages may arrive out of admission seq order when steered compaction hoists ahead of earlier prompts,
      // but seq values themselves must be unique and positive.
      prevMsgSeq = Math.max(prevMsgSeq, msg.seq)
    }

    let prevInboxSeq = 0
    let compactionCount = 0
    for (const item of s.inbox) {
      if (seenIds.has(item.id)) {
        violations.push(`inbox ID overlaps messages or duplicates another inbox item: ${item.id}`)
      }
      seenIds.add(item.id)
      if (item.seq <= prevInboxSeq) {
        violations.push(`inbox seq not strictly increasing: ${item.seq} after ${prevInboxSeq}`)
      }
      prevInboxSeq = item.seq
      if (item.type === "compaction") compactionCount++
    }

    // At most 1 pending compaction at any time
    if (compactionCount > 1) {
      violations.push(`more than one pending compaction in inbox: ${compactionCount}`)
    }

    // pendingWake only exists during active coordinator phases
    if (!isActivePhase(s.phase) && s.pendingWake !== null) {
      violations.push(`pendingWake=${s.pendingWake} while phase=${s.phase}`)
    }

    // compactionRunning and retrying only during draining or stopping
    if ((s.compactionRunning || s.retrying) && s.phase !== "draining" && s.phase !== "stopping") {
      violations.push(
        `compactionRunning=${s.compactionRunning}, retrying=${s.retrying} while phase=${s.phase}`,
      )
    }

    // Revert boundary always points to an existing message seq and never coexists with active execution
    if (s.revert !== null) {
      if (isActivePhase(s.phase)) {
        violations.push(`staged revert exists while phase=${s.phase}`)
      }
      const exists = s.messages.some((m) => m.seq === s.revert!.boundarySeq)
      if (!exists) {
        violations.push(
          `revert boundarySeq=${s.revert.boundarySeq} does not match any existing message`,
        )
      }
    }

    // Bounded restart attempts (never crash-loops)
    if (s.resumeAttempts < 0 || s.resumeAttempts > MAX_RESUME_ATTEMPTS) {
      violations.push(`resumeAttempts=${s.resumeAttempts} out of bounds [0, ${MAX_RESUME_ATTEMPTS}]`)
    }

    // Monotonic non-negative timeIdle
    if (s.timeIdle < 0) {
      violations.push(`negative timeIdle=${s.timeIdle}`)
    }

    // Structural planning witnesses
    if (s.queuedPromotedDuringContinue) {
      violations.push("queued prompt was promoted during a continued turn")
    }
    if (s.compactionCrossedSteeredMove) {
      violations.push("compaction crossed an earlier steered move barrier")
    }

    return violations
  },

  liveness: [
    live.leadsTo(
      "active-reaches-idle-or-suspended",
      (s) => isActivePhase(s.phase),
      (s) => s.phase === "idle" || s.phase === "suspended",
    ),
    live.leadsTo(
      "suspended-recovers",
      (s) => s.phase === "suspended",
      (s) => s.phase !== "suspended",
    ),
  ],

  fairness: [
    fair.strong("drain-boundary", (a) => a.kind === "drainBoundary"),
    fair.strong("compaction-done", (a) => a.kind === "compactionDone"),
    fair.strong("step-complete", (a) => a.kind === "stepComplete"),
    fair.strong("retry-done", (a) => a.kind === "retryDone"),
    fair.strong("finish-stopping", (a) => a.kind === "finishStopping"),
    fair.strong("settle", (a) => a.kind === "settle"),
    fair.weak("restart", (a) => a.kind === "restart"),
  ],
})

export default runnerDetailedModel
