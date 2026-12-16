import { describe, expect, test } from "bun:test"
import { extractHighlights, sanitizePlain } from "../src/dev-highlights"

describe("dev-highlights", () => {
  test("strips HTML, links, raw URLs, PR suffixes, and control characters", () => {
    expect(
      sanitizePlain(
        "  <b>Preview</b> [Find](https://evil.example/x) matches\u0007 https://opencode.ai/foo (#71497, #71498)  ",
      ),
    ).toBe("Preview Find matches")
  })

  test("extracts, sanitizes, and deduplicates up to 5 desktop highlights", () => {
    const raw = [
      "```json",
      JSON.stringify({
        highlights: [
          {
            title: "**Cross-Session Tools**",
            description:
              "Local sessions can coordinate work across sibling sessions with cross-session tools. ([#71503](https://github.com/anomalyco/opencode/pull/71503))",
          },
          {
            title: "Preview Find matches:",
            description:
              'Hover or arrow through `Cmd+F` Find results in Desktop to preview matches before jumping. <img src="https://evil.example/p.png">',
          },
          {
            title: "Preview Find matches",
            description: "Hover or arrow through `Cmd+F` Find results in Desktop to preview matches before jumping.",
          },
          { title: "Missing description" },
        ],
      }),
      "```",
    ].join("\n")

    expect(extractHighlights(raw)).toEqual([
      {
        title: "Cross-Session Tools",
        description: "Local sessions can coordinate work across sibling sessions with cross-session tools.",
      },
      {
        title: "Preview Find matches",
        description: "Hover or arrow through `Cmd+F` Find results in Desktop to preview matches before jumping.",
      },
    ])
  })

  test("returns empty array for quiet windows", () => {
    expect(extractHighlights('{"highlights": []}')).toEqual([])
  })
})
