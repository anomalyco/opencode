import { expect, test } from "bun:test"
import { oneBasedEditorSelection } from "../src/context/editor"

const selection = (line: number, endLine: number) => ({
  filePath: "/src/README.md",
  source: "websocket" as const,
  ranges: [
    {
      text: "selected",
      selection: {
        start: { line, character: 0 },
        end: { line: endLine, character: 8 },
      },
    },
  ],
})

test("lifts 0-based IDE lines to the TUI's 1-based lines", () => {
  expect(oneBasedEditorSelection(selection(12, 15))).toEqual(selection(13, 16))
})

test("lifts a single-line selection once", () => {
  expect(oneBasedEditorSelection(selection(0, 0))).toEqual(selection(1, 1))
})
