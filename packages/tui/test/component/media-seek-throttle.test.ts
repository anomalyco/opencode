import { ManualClock } from "@opentui/core/testing"
import { expect, test } from "bun:test"
import FastCheck from "fast-check"
import { createRoot } from "solid-js"
import { createSeekThrottle } from "../../src/component/media/seek-bar"

const INTERVAL_MS = 120
const time = FastCheck.integer({ min: 0, max: 3 })
const operation = FastCheck.oneof(
  { weight: 4, arbitrary: FastCheck.record({ type: FastCheck.constant("push"), time }) },
  { weight: 1, arbitrary: FastCheck.record({ type: FastCheck.constant("flush"), time }) },
  { weight: 1, arbitrary: FastCheck.record({ type: FastCheck.constant("reset") }) },
  { weight: 3, arbitrary: FastCheck.record({ type: FastCheck.constant("advance"), ms: FastCheck.nat(300) }) },
)
const costs = FastCheck.array(FastCheck.nat(150), { minLength: 1, maxLength: 4 })

test("the seek throttle runs the latest time once its interval allows, skips a repeat, and ends on the last time", () =>
  FastCheck.assert(
    FastCheck.property(FastCheck.array(operation, { maxLength: 40 }), costs, (operations, costs) => {
      // The nth run takes a cost from `costs` on the clock, as a slow decode does.
      const cost = (run: number) => costs[run % costs.length]!
      const clock = new ManualClock()
      const runs: { time: number; at: number }[] = []
      const throttle = createRoot(() =>
        createSeekThrottle(clock, (time) => {
          runs.push({ time, at: clock.now() })
          clock.advance(cost(runs.length))
        }),
      )
      // The model: the clock, when the next run may start, the time waiting for it, and the last time run.
      const model: { now: number; next: number; waiting?: number; last?: number } = { now: 0, next: -Infinity }
      const expected: typeof runs = []
      // A run starts `at` the clock's time, or when its turn came.
      const run = (time: number, at = model.now) => {
        model.waiting = undefined
        if (time === model.last) return
        expected.push({ time, at })
        model.next = at + Math.max(INTERVAL_MS, 2 * cost(expected.length))
        model.now = at + cost(expected.length)
        model.last = time
      }
      // A last long advance lets a waiting run happen.
      for (const operation of [...operations, { type: "advance", ms: 10_000 } as const]) {
        if (operation.type === "advance") clock.advance(operation.ms)
        else if (operation.type === "reset") throttle.reset()
        else throttle[operation.type](operation.time)
        if (operation.type === "push" && (model.waiting !== undefined || model.now < model.next))
          model.waiting = operation.time
        else if (operation.type === "push" || operation.type === "flush") run(operation.time)
        if (operation.type === "reset") model.last = undefined
        if (operation.type === "advance") {
          const end = model.now + operation.ms
          if (model.waiting !== undefined && model.next <= end) run(model.waiting, model.next)
          // ManualClock ends an advance where it aimed, even when a run inside it moved the clock further.
          model.now = end
        }
        expect(runs).toEqual(expected)
        expect(throttle.pending()).toBe(model.waiting)
        expect(clock.now()).toBe(model.now)
      }
      const requested = operations.findLast((operation) => operation.type === "push" || operation.type === "flush")
      if (requested) expect(runs.at(-1)?.time).toBe(requested.time)
    }),
    { numRuns: 300 },
  ))
