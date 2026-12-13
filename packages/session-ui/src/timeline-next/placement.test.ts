import { describe, expect, test } from "bun:test"
import { Predicate } from "effect"
import { createRoot } from "solid-js"
import type { TimelineDetail } from "../timeline/detail"
import { openMark, placementDetails, placementMessages } from "../timeline/placement-fixtures"
import { TimelineRow } from "../timeline/timeline-row"
import { createNextTimelineProjection, resolveContent } from "./projection"
import { diffOpens, placeContent } from "../timeline/place"

// Pins where the New timeline puts every part for each setting: rows, groups, what each holds, and, where a row or
// activity group opens each part on its own, whether it starts open (`*`), closed (`-`) or as the row decides.

const messageByID = new Map(placementMessages.map((message) => [message.id, message]))

function describeRows(detail: TimelineDetail, scriptDiffs: boolean, flattenCodeMode = false) {
  return createRoot((dispose) => {
    const projection = createNextTimelineProjection({
      sessionMessages: () => placementMessages,
      status: () => ({ type: "idle" }),
      timelineDetail: () => detail,
      scriptDiffs: () => scriptDiffs,
      flattenCodeMode: () => flattenCodeMode,
    })

    const rows = projection.rows().map((row) => {
      if (!Predicate.isTagged(row, "AssistantPart")) return TimelineRow.key(row)
      const refs = row.group.type === "part" ? [row.group.ref] : row.group.refs

      return `${TimelineRow.key(row)} [${row.group.type}${row.group.type === "file" && diffOpens(detail) ? " diffs open" : ""}] ${refs
        .map((ref) => {
          const content = resolveContent(messageByID.get(ref.messageID), ref.partID)

          if (row.group.type !== "part" && row.group.type !== "context") return ref.partID
          const open = content ? placeContent(content, detail, "next").opens : undefined

          return ref.partID + openMark(open)
        })
        .join(", ")}`
    })

    dispose()

    return rows
  })
}

// With `full_codemode` each script is one Execute block and its changes show; without it, scripts flatten into calls.
describe.each([
  ["full_codemode off", false],
  ["full_codemode on", true],
] as const)("New timeline placement, %s", (_, scriptDiffs) => {
  test.each(Object.entries(placementDetails))("%s", (_, detail) => {
    expect(describeRows(detail, scriptDiffs)).toMatchSnapshot()
  })
})

describe("New timeline placement, full_codemode on + flattenCodeMode on", () => {
  test("flattens scripts into native calls while keeping script file diff rows", () => {
    const everything = Object.entries(placementDetails).find(([name]) => name === "everything")![1]
    const rows = describeRows(everything, true, true)

    expect(rows.some((row) => row.includes(":call:"))).toBe(true)
    expect(rows.some((row) => row.includes(":file:"))).toBe(true)
  })
})
