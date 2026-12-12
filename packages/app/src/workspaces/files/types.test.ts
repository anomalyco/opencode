import { describe, expect, test } from "bun:test"
import { selectionFromLines } from "./types"

describe("selectionFromLines", () => {
  test("keeps the diff side across a selection", () => {
    expect(selectionFromLines({ start: 5, end: 8, side: "deletions", endSide: "additions" })).toEqual({
      startLine: 5,
      startChar: 0,
      endLine: 8,
      endChar: 0,
      side: "deletions",
      endSide: "additions",
    })
  })

  test("swaps the sides when the selection is reversed", () => {
    expect(selectionFromLines({ start: 8, end: 5, side: "additions", endSide: "deletions" })).toEqual({
      startLine: 5,
      startChar: 0,
      endLine: 8,
      endChar: 0,
      side: "deletions",
      endSide: "additions",
    })
  })

  test("omits an end side that matches the start", () => {
    expect(selectionFromLines({ start: 5, end: 8, side: "additions" })).toEqual({
      startLine: 5,
      startChar: 0,
      endLine: 8,
      endChar: 0,
      side: "additions",
    })
  })
})
