import { describe, expect, test } from "bun:test"
import { explore, model } from "@anomaly/tear/mbt"
import { runnerModel, type RunnerAction, type RunnerObs, type RunnerState } from "./runner.model.js"
import {
  boundaryReach,
  coalesceWake,
  planBoundary,
  runnerDetailedModel,
  type DetailedInboxItem,
  type DetailedRunnerAction,
  type DetailedRunnerObs,
  type DetailedRunnerState,
} from "./runner-detailed.model.js"

describe("core session runner models", () => {
  test("runnerModel exhausts 100% with 0 violations, 0 deadlocks, and all liveness properties satisfied", () => {
    const result = explore(runnerModel, { maxStates: 50_000, maxDepth: 64 })

    expect(result.status).toBe("exhausted")
    expect(result.ok).toBe(true)
    expect(result.violations).toEqual([])
    expect(result.deadlocks).toBe(0)
    expect(result.livenessStatus).toBe("exhausted")
    expect(result.liveness.every((prop) => prop.ok)).toBe(true)
  })

  describe("planBoundary & boundaryReach (1-to-1 with SessionInbox.plan & SessionRunner.reach)", () => {
    const item = (
      id: string,
      type: DetailedInboxItem["type"],
      delivery: DetailedInboxItem["delivery"],
      seq: number,
    ): DetailedInboxItem => ({
      id,
      type,
      delivery,
      seq,
      wakeOnRestart: false,
    })

    test("boundaryReach matches packages/core/src/session/runner/index.ts", () => {
      expect(boundaryReach("continue", false, "input")).toBe("steer")
      expect(boundaryReach("continue", false, "steer")).toBe("steer")
      expect(boundaryReach("continue", true, "input")).toBe("control")
      expect(boundaryReach("continue", true, "steer")).toBe("control")
      expect(boundaryReach("fresh", true, "input")).toBe("input")
      expect(boundaryReach("fresh", true, "steer")).toBe("control")
      expect(boundaryReach("betweenTurns", false, "input")).toBe("input")
      expect(boundaryReach("betweenTurns", false, "steer")).toBe("control")
    })

    test("steered compaction hoists ahead of earlier steered prompts", () => {
      const pending = [
        item("u1", "user", "steer", 1),
        item("u2", "user", "steer", 2),
        item("c1", "compaction", "steer", 3),
      ]
      const decision = planBoundary(pending, "steer")
      expect(decision).toEqual({ _tag: "Control", item: pending[2]! })
    })

    test("steered move is never crossed by a later steered compaction", () => {
      const pending = [
        item("u1", "user", "steer", 1),
        item("m1", "move", "steer", 2),
        item("c1", "compaction", "steer", 3),
      ]
      // Step 1: prompts before the steered move promote first.
      expect(planBoundary(pending, "steer")).toEqual({ _tag: "Promote", items: [pending[0]!] })
      // Step 2: once prompts before move are gone, the move control runs next.
      expect(planBoundary(pending.slice(1), "steer")).toEqual({
        _tag: "Control",
        item: pending[1]!,
      })
      // Step 3: only after the move runs does the compaction run.
      expect(planBoundary(pending.slice(2), "steer")).toEqual({
        _tag: "Control",
        item: pending[2]!,
      })
    })

    test("leading steered prompts batch-promote together in admission order", () => {
      const pending = [
        item("q1", "user", "queue", 1),
        item("s1", "user", "steer", 2),
        item("s2", "synthetic", "steer", 3),
        item("m1", "move", "steer", 4),
        item("s3", "user", "steer", 5),
      ]
      const decision = planBoundary(pending, "steer")
      expect(decision).toEqual({ _tag: "Promote", items: [pending[1]!, pending[2]!] })
    })

    test("queued prompt promotes only at input reach, else Parked", () => {
      const pending = [item("q1", "user", "queue", 1)]
      expect(planBoundary(pending, "input")).toEqual({ _tag: "Promote", items: [pending[0]!] })
      expect(planBoundary(pending, "control")).toEqual({ _tag: "Parked" })
      expect(planBoundary(pending, "steer")).toEqual({ _tag: "Parked" })
    })

    test("queued control runs at control/input reach when at head, but stays parked behind queued prompt", () => {
      const controlFirst = [
        item("c1", "compaction", "queue", 1),
        item("q1", "user", "queue", 2),
      ]
      expect(planBoundary(controlFirst, "steer")).toEqual({ _tag: "Parked" })
      expect(planBoundary(controlFirst, "control")).toEqual({
        _tag: "Control",
        item: controlFirst[0]!,
      })
      expect(planBoundary(controlFirst, "input")).toEqual({
        _tag: "Control",
        item: controlFirst[0]!,
      })

      const promptFirst = [
        item("q1", "user", "queue", 1),
        item("c1", "compaction", "queue", 2),
      ]
      expect(planBoundary(promptFirst, "control")).toEqual({ _tag: "Parked" })
      expect(planBoundary(promptFirst, "steer")).toEqual({ _tag: "Parked" })
      expect(planBoundary(promptFirst, "input")).toEqual({
        _tag: "Promote",
        items: [promptFirst[0]!],
      })
    })

    test("coalesceWake never downgrades input to steer", () => {
      expect(coalesceWake(null, "steer")).toBe("steer")
      expect(coalesceWake(null, "input")).toBe("input")
      expect(coalesceWake("steer", "input")).toBe("input")
      expect(coalesceWake("input", "steer")).toBe("input")
    })
  })

  test("runnerDetailedModel explores cleanly with 0 safety violations and 0 unexpected deadlocks", () => {
    const result = explore(runnerDetailedModel, { maxStates: 20_000, maxDepth: 32 })

    expect(result.violations).toEqual([])
    expect(result.deadlocks).toBe(0)
    expect(result.counterexample).toBeNull()
    expect(result.deadlock).toBeNull()
    expect(result.states).toBeGreaterThan(1_000)
  })

  describe("planted-bug negative checks (every check must be seen to fail)", () => {
    test("catches forgetting to release durable claim on user interrupt", () => {
      const buggyClaimModel = model<RunnerState, RunnerAction, RunnerObs>({
        ...runnerModel,
        id: "core-session-runner-buggy-claim",
        step(s, action) {
          const res = runnerModel.step(s, action)
          if (action.kind === "interrupt" && !action.resume) {
            // Planted bug: transitions to idle while leaving durable claim=true.
            return { ...res, next: { ...res.next, claim: true } }
          }
          return res
        },
      })

      const result = explore(buggyClaimModel, { maxStates: 5_000, maxDepth: 16 })

      expect(result.status).toBe("counterexample")
      expect(result.ok).toBe(false)
      expect(result.counterexample).not.toBeNull()
      expect(result.counterexample!.trace.length).toBeGreaterThan(0)
      expect(result.counterexample!.violations.some((v) => v.includes("claim invariant"))).toBe(
        true,
      )
    })

    test("catches downgrading pendingWake from input to steer", () => {
      type WakeWitnessState = DetailedRunnerState & { readonly wakeDowngraded: boolean }

      const buggyWakeModel = model<WakeWitnessState, DetailedRunnerAction, DetailedRunnerObs>({
        ...runnerDetailedModel,
        id: "core-session-runner-buggy-wake",
        initial() {
          return { ...runnerDetailedModel.initial(), wakeDowngraded: false }
        },
        choices(s) {
          const base = runnerDetailedModel.choices(s)
          // Also offer wake("steer") even when pendingWake === "input" so the planted bug can trigger.
          if (
            (s.phase === "draining" || s.phase === "stopping" || s.phase === "settling") &&
            s.pendingWake === "input"
          ) {
            return [...base, { action: { kind: "wake", scope: "steer" } }]
          }
          return base
        },
        step(s, action) {
          const res = runnerDetailedModel.step(s, action)
          if (action.kind === "wake" && s.pendingWake === "input" && action.scope === "steer") {
            // Planted bug: overwrites pendingWake="input" with "steer".
            return {
              ...res,
              next: { ...res.next, pendingWake: "steer", wakeDowngraded: true },
            }
          }
          return { ...res, next: { ...res.next, wakeDowngraded: s.wakeDowngraded } }
        },
        check(s) {
          const base = runnerDetailedModel.check ? runnerDetailedModel.check(s) : []
          if (s.wakeDowngraded) {
            return [...base, "pendingWake downgraded from input to steer"]
          }
          return base
        },
      })

      const result = explore(buggyWakeModel, { maxStates: 5_000, maxDepth: 16 })

      expect(result.status).toBe("counterexample")
      expect(result.ok).toBe(false)
      expect(result.counterexample).not.toBeNull()
      expect(result.counterexample!.trace.length).toBeGreaterThan(0)
      expect(
        result.counterexample!.violations.some((v) =>
          v.includes("pendingWake downgraded from input to steer"),
        ),
      ).toBe(true)
    })
  })
})
