import { describe, expect, test } from "bun:test"
import { isServer } from "solid-js/web"
import { timelinePresets } from "../timeline/detail"
import { projectionRuns } from "../timeline/placement-reactivity"
import { createNextTimelineProjection } from "./projection"

const detail = timelinePresets.find((item) => item.id === "detailed")!.value

// Solid's server build does not track, so this runs with `bun test --conditions=browser`.
describe.skipIf(isServer)("New timeline placement reactivity", () => {
  test("does not rebuild its rows while calls stream or report progress", () => {
    const runs = projectionRuns(
      (messages, status) =>
        createNextTimelineProjection({ sessionMessages: messages, status, timelineDetail: () => detail }).rows,
    )

    // The running execute script transitions once from 0 calls (Script) to its first flattened call;
    // subsequent identical calls collapse via ×N without rebuilding rows.
    expect(runs).toEqual({ streamed: 1, moved: 1, changed: [1, 1], scripted: 1 })
  })
})
