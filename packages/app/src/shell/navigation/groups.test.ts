import { describe, expect, test } from "bun:test"
import { EMPTY_NAVIGATION_GROUPS, navigationKey, type NavigationGroups } from "./contract"
import { assignGroup, createGroup, moveSession, pruneGroups, recolorGroup, renameGroup, ungroup } from "./groups"

const key = (id: string) => navigationKey("local", id)

const group = (id: string) => ({ id, name: id, color: "blue" as const })

const a = key("a")

const b = key("b")

const c = key("c")

const base: NavigationGroups = {
  groups: [group("g1"), group("g2")],
  membership: { [a]: "g1", [b]: "g2" },
  order: [a, b, c],
}

describe("navigation groups", () => {
  test("createGroup adds the group and moves its sessions in, dropping groups they leave empty", () => {
    const next = createGroup(base, group("g3"), [b, c])

    expect(next.groups.map((item) => item.id)).toEqual(["g1", "g3"])
    expect(next.membership).toEqual({ [a]: "g1", [b]: "g3", [c]: "g3" })
  })

  test("createGroup keeps an empty group and other empty groups, and ignores a taken id", () => {
    const empty = createGroup(EMPTY_NAVIGATION_GROUPS, group("g1"), [])

    expect(empty.groups).toEqual([group("g1")])
    expect(createGroup(empty, group("g2"), [a]).groups.map((item) => item.id)).toEqual(["g1", "g2"])
    expect(createGroup(base, group("g1"), [c])).toBe(base)
  })

  test("renameGroup and recolorGroup change one group, and return the same state when nothing changes", () => {
    expect(renameGroup(base, "g1", "Docs").groups[0]).toEqual({ id: "g1", name: "Docs", color: "blue" })
    expect(recolorGroup(base, "g2", "pink").groups[1]).toEqual({ id: "g2", name: "g2", color: "pink" })
    expect(renameGroup(base, "g1", "g1")).toBe(base)
    expect(recolorGroup(base, "g1", "blue")).toBe(base)
    expect(renameGroup(base, "missing", "x")).toBe(base)
    expect(recolorGroup(base, "missing", "pink")).toBe(base)
  })

  test("ungroup removes the group and leaves its sessions ungrouped", () => {
    const next = ungroup(base, "g1")

    expect(next.groups).toEqual([group("g2")])
    expect(next.membership).toEqual({ [b]: "g2" })
    expect(next.order).toBe(base.order)
    expect(ungroup(base, "missing")).toBe(base)
  })

  test("assignGroup moves a session between groups and removes the group it leaves empty", () => {
    const moved = assignGroup(base, a, "g2")

    expect(moved.groups).toEqual([group("g2")])
    expect(moved.membership).toEqual({ [a]: "g2", [b]: "g2" })

    const out = assignGroup(base, b, undefined)

    expect(out.groups).toEqual([group("g1")])
    expect(out.membership).toEqual({ [a]: "g1" })
  })

  test("assignGroup returns the same state for no change or an unknown group", () => {
    expect(assignGroup(base, a, "g1")).toBe(base)
    expect(assignGroup(base, c, undefined)).toBe(base)
    expect(assignGroup(base, c, "missing")).toBe(base)
  })

  test("moveSession places a session before another, or at the end", () => {
    expect(moveSession(base, c, a).order).toEqual([c, a, b])
    expect(moveSession(base, a, undefined).order).toEqual([b, c, a])
    expect(moveSession(base, key("new"), b).order).toEqual([a, key("new"), b, c])
  })

  test("moveSession before a key missing from the order puts it first, as missing keys go first", () => {
    expect(moveSession(base, c, key("missing")).order).toEqual([c, a, b])
  })

  test("moveSession returns the same state when the order does not change", () => {
    expect(moveSession(base, a, b)).toBe(base)
    expect(moveSession(base, c, undefined)).toBe(base)
    expect(moveSession(base, a, a)).toBe(base)
  })

  test("pruneGroups drops membership and order of rejected sessions but keeps groups", () => {
    const next = pruneGroups(base, (item) => item !== b)

    expect(next.groups).toBe(base.groups)
    expect(next.membership).toEqual({ [a]: "g1" })
    expect(next.order).toEqual([a, c])
    expect(pruneGroups(base, () => true)).toBe(base)
  })
})
