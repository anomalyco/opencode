import { describe, expect, test } from "bun:test"
import {
  createModelTestState,
  modelTestBusy,
  modelTestKey,
  modelTestResult,
  modelTestRunning,
  transitionModelTest,
  type ModelTestEvent,
  type ModelTestState,
} from "./model-test-machine"

const first = { providerID: "provider-a", modelID: "model-1" }
const second = { providerID: "provider-a", modelID: "model-2" }

function run(events: readonly ModelTestEvent[], state: ModelTestState = createModelTestState()) {
  return events.reduce<ModelTestState>((current, event) => transitionModelTest(current, event), state)
}

describe("model tests", () => {
  test("requests queue in order and the driver claims the head", () => {
    const requested = run([{ type: "tests.requested", keys: [first, second] }])
    expect(requested.queue).toEqual([first, second])
    expect(modelTestBusy(requested)).toBe(true)

    const started = run([{ type: "test.started" }], requested)
    expect(started.active).toEqual({ key: first, attempt: 1 })
    expect(started.queue).toEqual([second])
    expect(modelTestRunning(started, first)).toBe(true)
    expect(modelTestRunning(started, second)).toBe(true)
  })

  test("a key already queued or running is not requested twice", () => {
    const state = run([
      { type: "tests.requested", keys: [first] },
      { type: "test.started" },
      { type: "tests.requested", keys: [first, second] },
      { type: "tests.requested", keys: [second] },
    ])

    expect(state.queue).toEqual([second])
    expect(state.active?.key).toEqual(first)
  })

  test("a request drops the previous result so the row shows progress again", () => {
    const started = run([{ type: "tests.requested", keys: [first] }, { type: "test.started" }])
    const settled = run([{ type: "test.settled", attempt: 1, result: { type: "passed" } }], started)
    expect(modelTestResult(settled, first)).toEqual({ type: "passed" })

    const again = run([{ type: "tests.requested", keys: [first] }], settled)
    expect(modelTestResult(again, first)).toBeUndefined()
    expect(again.queue).toEqual([first])
  })

  test("a result for another attempt is ignored", () => {
    const started = run([{ type: "tests.requested", keys: [first] }, { type: "test.started" }])
    const stale = run([{ type: "test.settled", attempt: 2, result: { type: "passed" } }], started)

    expect(stale).toBe(started)
    expect(stale.active?.key).toEqual(first)
    expect(modelTestResult(stale, first)).toBeUndefined()
  })

  test("a failure keeps its message", () => {
    const state = run([
      { type: "tests.requested", keys: [first] },
      { type: "test.started" },
      { type: "test.settled", attempt: 1, result: { type: "failed", message: "HTTP 401" } },
    ])

    expect(modelTestResult(state, first)).toEqual({ type: "failed", message: "HTTP 401" })
    expect(state.active).toBeUndefined()
    expect(modelTestBusy(state)).toBe(false)
  })

  test("disposing drops the queue and the running test", () => {
    const state = run([
      { type: "tests.requested", keys: [first, second] },
      { type: "test.started" },
      { type: "disposed" },
    ])

    expect(state.active).toBeUndefined()
    expect(state.queue).toEqual([])
    expect(modelTestBusy(state)).toBe(false)
  })

  test("the key separates providers even when a model ID contains a slash", () => {
    expect(modelTestKey({ providerID: "a", modelID: "b/c" })).not.toBe(
      modelTestKey({ providerID: "a/b", modelID: "c" }),
    )
  })
})
