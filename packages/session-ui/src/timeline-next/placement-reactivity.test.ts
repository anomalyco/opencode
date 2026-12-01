import { describe, expect, test } from "bun:test"
import { isServer } from "solid-js/web"
import { timelinePresets } from "../timeline/detail"
import { projectionRuns } from "../timeline/placement-reactivity"
import { createNextTimelineProjection } from "./projection"

const detail = timelinePresets.find((item) => item.id === "detailed")!.value

// Solid's server build does not track, so this runs with `bun test --conditions=browser`.
describe.skipIf(isServer)("New timeline placement reactivity", () => {
  test("does not rebuild its rows while calls stream or report progress", () => {
    const runs = (scriptDiffs: boolean, flattenCodeMode = false) =>
      projectionRuns(
        (messages, status) =>
          createNextTimelineProjection({
            sessionMessages: messages,
            status,
            timelineDetail: () => detail,
            scriptDiffs: () => scriptDiffs,
            flattenCodeMode: () => flattenCodeMode,
          }).rows,
      )

    // Without `full_codemode`, the running script transitions once from 0 calls (Script) to its first flattened call,
    // later identical calls collapse via ×N without rebuilding rows, and its changes place nothing.
    expect(runs(false)).toEqual({ streamed: 1, moved: 1, changed: [0, 0], scripted: 1 })
    // With `full_codemode` alone, the script stays one Execute block while it streams, and places each change once.
    expect(runs(true)).toEqual({ streamed: 0, moved: 1, changed: [1, 1], scripted: 1 })
    // With `full_codemode` + `flattenCodeMode`, the script flattens on its first call, collapses ×N without rebuilds,
    // and still places each script file change once as it arrives.
    expect(runs(true, true)).toEqual({ streamed: 1, moved: 1, changed: [1, 1], scripted: 1 })
  })
})
