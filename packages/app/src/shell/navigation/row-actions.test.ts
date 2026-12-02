import { describe, expect, test } from "bun:test"
import type { RowAction } from "./contract"
import { toggleRowAction } from "./row-actions"

describe("toggleRowAction", () => {
  test("turning one on keeps ROW_ACTIONS order", () => {
    expect(toggleRowAction(["markRead"], "archive", true)).toEqual(["archive", "markRead"])
    expect(toggleRowAction(["archive"], "hideUntilReply", true)).toEqual(["archive", "hideUntilReply"])
  })

  test("turning one off removes it", () => {
    expect(toggleRowAction(["archive", "pin"], "archive", false)).toEqual(["pin"])
    expect(toggleRowAction(["pin"], "pin", false)).toEqual([])
  })

  test("a third one returns the list unchanged", () => {
    const list: RowAction[] = ["archive", "pin"]

    expect(toggleRowAction(list, "markRead", true)).toBe(list)
  })

  test("nothing to change returns the same array", () => {
    const on: RowAction[] = ["pin"]

    const off: RowAction[] = []

    expect(toggleRowAction(on, "pin", true)).toBe(on)
    expect(toggleRowAction(on, "archive", false)).toBe(on)
    expect(toggleRowAction(off, "archive", false)).toBe(off)
  })
})
