/**
 * High-level composable Tear model of OpenCode's core session runner.
 *
 * Designed as the clean contract that feature models (TUI, Desktop, Subagents,
 * Permissions, Move/Fork) can import and compose via `extend(runnerModel, ...)`.
 *
 * Mirrors:
 * - packages/core/src/session/session.ts (prompt, steerInbox, queueInbox, cancelInbox, interrupt, revert)
 * - packages/core/src/session/inbox.ts (pending-only inbox, steer/queue admission order)
 * - packages/core/src/session/run-coordinator.ts (single active execution, idle settlement)
 * - packages/core/src/session/execution.ts & execution/restart.ts (durable claim, crash/restart recovery)
 */
import { choice, exact, fair, live, model, type Choice, type Model } from "@anomaly/tear/mbt"

export type RunnerPhase = "idle" | "running" | "suspended"
export type RunnerDelivery = "steer" | "queue"
export type RunnerOutcome = "none" | "succeeded" | "failed" | "interrupted"

export interface RunnerInboxItem {
  readonly id: string
  readonly delivery: RunnerDelivery
}

export interface RunnerState {
  readonly phase: RunnerPhase
  /** Pending-only inbox: items are removed upon delivery or cancellation. */
  readonly inbox: readonly RunnerInboxItem[]
  /** Ordered list of delivered prompt IDs. */
  readonly delivered: readonly string[]
  /** Index into `delivered` when a revert is staged, or `null`. */
  readonly revertBoundary: number | null
  /** Durable execution claim (`time_suspended != null`). */
  readonly claim: boolean
  readonly outcome: RunnerOutcome
  readonly nextId: number
}

export type RunnerAction =
  | { readonly kind: "prompt"; readonly delivery: RunnerDelivery }
  | { readonly kind: "steerInbox"; readonly id: string }
  | { readonly kind: "queueInbox"; readonly id: string }
  | { readonly kind: "cancelInbox"; readonly id: string }
  | { readonly kind: "deliverSteer" }
  | { readonly kind: "turnFinish" }
  | { readonly kind: "interrupt"; readonly resume: boolean }
  | { readonly kind: "revertStage"; readonly boundary: number }
  | { readonly kind: "revertClear" }
  | { readonly kind: "crash" }
  | { readonly kind: "restart" }

export interface RunnerObs {
  readonly phase: RunnerPhase
  readonly claim: boolean
  readonly inboxCount: number
  readonly deliveredCount: number
  readonly outcome: RunnerOutcome
}

export const MAX_PROMPTS = 3

function observe(state: RunnerState): RunnerObs {
  return {
    phase: state.phase,
    claim: state.claim,
    inboxCount: state.inbox.length,
    deliveredCount: state.delivered.length,
    outcome: state.outcome,
  }
}

function hasSteer(inbox: readonly RunnerInboxItem[]): boolean {
  return inbox.some((item) => item.delivery === "steer")
}

export const runnerModel: Model<RunnerState, RunnerAction, RunnerObs> = model<
  RunnerState,
  RunnerAction,
  RunnerObs
>({
  id: "core-session-runner",
  description: "High-level composable contract of OpenCode's core session runner",

  initial(): RunnerState {
    return {
      phase: "idle",
      inbox: [],
      delivered: [],
      revertBoundary: null,
      claim: false,
      outcome: "none",
      nextId: 0,
    }
  },

  choices(s): Choice<RunnerAction>[] {
    if (s.phase === "suspended") {
      return [choice({ kind: "restart" })]
    }

    const actions: Choice<RunnerAction>[] = []

    if (s.nextId < MAX_PROMPTS) {
      actions.push(choice({ kind: "prompt", delivery: "steer" }))
      actions.push(choice({ kind: "prompt", delivery: "queue" }))
    }

    for (const item of s.inbox) {
      if (item.delivery === "queue") {
        actions.push(choice({ kind: "steerInbox", id: item.id }))
      } else {
        actions.push(choice({ kind: "queueInbox", id: item.id }))
      }
      actions.push(choice({ kind: "cancelInbox", id: item.id }))
    }

    if (s.phase === "running") {
      if (hasSteer(s.inbox)) {
        actions.push(choice({ kind: "deliverSteer" }))
      } else {
        actions.push(choice({ kind: "turnFinish" }))
      }
      actions.push(choice({ kind: "interrupt", resume: false }))
      actions.push(choice({ kind: "interrupt", resume: true }))
      actions.push(choice({ kind: "crash" }))
    }

    if (s.phase === "idle" && !s.claim) {
      if (s.revertBoundary === null && s.delivered.length > 0) {
        for (let boundary = 0; boundary < s.delivered.length; boundary++) {
          actions.push(choice({ kind: "revertStage", boundary }))
        }
      }
      if (s.revertBoundary !== null) {
        actions.push(choice({ kind: "revertClear" }))
      }
    }

    return actions
  },

  step(s, action) {
    let next: RunnerState

    switch (action.kind) {
      case "prompt": {
        const delivered =
          s.revertBoundary !== null ? s.delivered.slice(0, s.revertBoundary) : s.delivered
        const id = `p${s.nextId}`
        const inbox = [...s.inbox, { id, delivery: action.delivery }]
        const waking = s.phase === "idle"
        next = {
          ...s,
          phase: waking ? "running" : s.phase,
          claim: waking ? true : s.claim,
          delivered,
          revertBoundary: null,
          inbox,
          nextId: s.nextId + 1,
        }
        break
      }

      case "steerInbox": {
        const inbox = s.inbox.map((item) =>
          item.id === action.id ? { ...item, delivery: "steer" as const } : item,
        )
        const shouldWake = s.phase === "idle" && s.revertBoundary === null
        next = {
          ...s,
          inbox,
          phase: shouldWake ? "running" : s.phase,
          claim: shouldWake ? true : s.claim,
        }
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

      case "deliverSteer": {
        const steers: string[] = []
        const remaining: RunnerInboxItem[] = []
        for (const item of s.inbox) {
          if (item.delivery === "steer") steers.push(item.id)
          else remaining.push(item)
        }
        next = {
          ...s,
          inbox: remaining,
          delivered: [...s.delivered, ...steers],
        }
        break
      }

      case "turnFinish": {
        const queuedIdx = s.inbox.findIndex((item) => item.delivery === "queue")
        if (queuedIdx !== -1) {
          const item = s.inbox[queuedIdx]!
          const remaining = [...s.inbox.slice(0, queuedIdx), ...s.inbox.slice(queuedIdx + 1)]
          next = {
            ...s,
            inbox: remaining,
            delivered: [...s.delivered, item.id],
          }
        } else {
          next = {
            ...s,
            phase: "idle",
            claim: false,
            outcome: "succeeded",
          }
        }
        break
      }

      case "interrupt": {
        const shouldResume = action.resume && hasSteer(s.inbox)
        next = {
          ...s,
          phase: shouldResume ? "running" : "idle",
          claim: shouldResume,
          outcome: "interrupted",
        }
        break
      }

      case "revertStage": {
        next = {
          ...s,
          revertBoundary: action.boundary,
        }
        break
      }

      case "revertClear": {
        const waking = s.inbox.length > 0
        next = {
          ...s,
          revertBoundary: null,
          phase: waking ? "running" : "idle",
          claim: waking,
        }
        break
      }

      case "crash": {
        next = {
          ...s,
          phase: "suspended",
        }
        break
      }

      case "restart": {
        next = {
          ...s,
          phase: "running",
        }
        break
      }
    }

    return { next, expect: exact(observe(next)) }
  },

  terminal(s): boolean {
    return (
      s.phase === "idle" &&
      !s.claim &&
      s.inbox.length === 0 &&
      s.delivered.length === 0 &&
      s.revertBoundary === null &&
      s.nextId >= MAX_PROMPTS
    )
  },

  check(s): string[] {
    const violations: string[] = []

    const expectsClaim = s.phase === "running" || s.phase === "suspended"
    if (s.claim !== expectsClaim) {
      violations.push(`claim invariant violated: phase=${s.phase} but claim=${s.claim}`)
    }

    const seen = new Set<string>()
    for (const id of s.delivered) {
      if (seen.has(id)) {
        violations.push(`duplicate delivered prompt ID: ${id}`)
      }
      seen.add(id)
    }
    for (const item of s.inbox) {
      if (seen.has(item.id)) {
        violations.push(`inbox ID overlaps delivered or duplicates another inbox item: ${item.id}`)
      }
      seen.add(item.id)
    }

    if (s.revertBoundary !== null) {
      if (s.phase === "running") {
        violations.push(`revertBoundary=${s.revertBoundary} while phase=running`)
      }
      if (s.revertBoundary < 0 || s.revertBoundary >= s.delivered.length) {
        violations.push(
          `revertBoundary=${s.revertBoundary} out of bounds for delivered.length=${s.delivered.length}`,
        )
      }
    }

    return violations
  },

  liveness: [
    live.leadsTo(
      "running-eventually-settles",
      (s) => s.phase === "running",
      (s) => s.phase === "idle",
    ),
    live.leadsTo(
      "suspended-eventually-recovers",
      (s) => s.phase === "suspended",
      (s) => s.phase !== "suspended",
    ),
    live.leadsTo(
      "steered-prompt-eventually-delivered",
      (s) => s.phase === "running" && hasSteer(s.inbox),
      (s) => !hasSteer(s.inbox) || s.phase === "idle",
    ),
  ],

  fairness: [
    // Strong fairness on deliverSteer and turnFinish rules out infinite crash/restart
    // or steer/queue flip-flop cycles where progress actions are enabled infinitely often.
    fair.strong("deliver-steer", (a) => a.kind === "deliverSteer"),
    fair.strong("turn-finish", (a) => a.kind === "turnFinish"),
    fair.weak("restart", (a) => a.kind === "restart"),
  ],
})

export default runnerModel
