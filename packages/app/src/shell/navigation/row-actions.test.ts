import { describe, expect, test } from "bun:test"
import type { RowAction } from "./model"
import { toggleRowAction } from "./row-actions"

describe("toggleRowAction", () => {
  test("turning one on keeps ROW_ACTIONS order", () => {
    expect(toggleRowAction(["markRead"], "archive", true)).toEqual(["markRead", "archive"])
    expect(toggleRowAction(["archive"], "hideUntilReply", true)).toEqual(["hideUntilReply", "archive"])
  })

  test("turning one off removes it", () => {
    expect(toggleRowAction(["pin", "archive"], "archive", false)).toEqual(["pin"])
    expect(toggleRowAction(["pin"], "pin", false)).toEqual([])
  })

  test("all four can be on", () => {
    expect(toggleRowAction(["hideUntilReply", "pin", "archive"], "markRead", true)).toEqual([
      "markRead",
      "hideUntilReply",
      "pin",
      "archive",
    ])
  })

  test("nothing to change returns the same array", () => {
    const on: RowAction[] = ["pin"]

    const off: RowAction[] = []

    expect(toggleRowAction(on, "pin", true)).toBe(on)
    expect(toggleRowAction(on, "archive", false)).toBe(on)
    expect(toggleRowAction(off, "archive", false)).toBe(off)
  })
})
