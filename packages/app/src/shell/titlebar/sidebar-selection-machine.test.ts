import { describe, expect, test } from "bun:test"
import {
  INITIAL_SIDEBAR_SELECTION_STATE,
  selectSidebarDeleteRoots,
  selectSidebarSelected,
  selectSidebarSelectionActive,
  selectSidebarSelectionCount,
  selectSidebarSelectionKeys,
  transitionSidebarSelection,
} from "./sidebar-selection-machine"

const rows = ["a", "b", "c", "d", "e", "f"] as const

describe("sidebar selection machine", () => {
  test("shift-click selects the inclusive range from the active row", () => {
    const next = transitionSidebarSelection(INITIAL_SIDEBAR_SELECTION_STATE, {
      type: "range",
      key: "e",
      orderedKeys: rows,
      activeKey: "b",
    })

    expect(next).toEqual({ status: "selected", keys: ["b", "c", "d", "e"], anchor: "b" })
    expect(selectSidebarSelectionActive(next)).toBe(true)
    expect(selectSidebarSelectionCount(next)).toBe(4)
    expect(selectSidebarSelected(next, "d")).toBe(true)
    expect(selectSidebarSelected(next, "a")).toBe(false)
  })

  test("shift-click works upwards and updates the range around the preserved anchor", () => {
    const first = transitionSidebarSelection(INITIAL_SIDEBAR_SELECTION_STATE, {
      type: "range",
      key: "e",
      orderedKeys: rows,
      activeKey: "c",
    })

    const second = transitionSidebarSelection(first, {
      type: "range",
      key: "a",
      orderedKeys: rows,
      activeKey: "c",
    })

    expect(second).toEqual({ status: "selected", keys: ["a", "b", "c"], anchor: "c" })
  })

  test("shift-click without an active row selects the clicked row as the anchor", () => {
    const first = transitionSidebarSelection(INITIAL_SIDEBAR_SELECTION_STATE, {
      type: "range",
      key: "d",
      orderedKeys: rows,
    })

    const second = transitionSidebarSelection(first, {
      type: "range",
      key: "f",
      orderedKeys: rows,
    })

    expect(first).toEqual({ status: "selected", keys: ["d"], anchor: "d" })
    expect(second).toEqual({ status: "selected", keys: ["d", "e", "f"], anchor: "d" })
  })

  test("toggle selects and deselects individual rows in list order", () => {
    const one = transitionSidebarSelection(INITIAL_SIDEBAR_SELECTION_STATE, {
      type: "toggle",
      key: "e",
      orderedKeys: rows,
    })

    const two = transitionSidebarSelection(one, {
      type: "toggle",
      key: "b",
      orderedKeys: rows,
    })

    expect(two).toEqual({ status: "selected", keys: ["b", "e"], anchor: "b" })

    const afterDeselectAnchor = transitionSidebarSelection(two, {
      type: "toggle",
      key: "b",
      orderedKeys: rows,
    })

    expect(afterDeselectAnchor).toEqual({ status: "selected", keys: ["e"], anchor: "e" })

    const cleared = transitionSidebarSelection(afterDeselectAnchor, {
      type: "toggle",
      key: "e",
      orderedKeys: rows,
    })

    expect(cleared).toBe(INITIAL_SIDEBAR_SELECTION_STATE)
  })

  test("additive range merges the new range with existing non-contiguous picks", () => {
    const one = transitionSidebarSelection(INITIAL_SIDEBAR_SELECTION_STATE, {
      type: "toggle",
      key: "a",
      orderedKeys: rows,
    })

    const two = transitionSidebarSelection(one, {
      type: "toggle",
      key: "d",
      orderedKeys: rows,
    })

    const combined = transitionSidebarSelection(two, {
      type: "range",
      key: "f",
      orderedKeys: rows,
      additive: true,
    })

    expect(combined).toEqual({ status: "selected", keys: ["a", "d", "e", "f"], anchor: "d" })
  })

  test("prune drops unmounted keys, preserves reference when unchanged, and resets when empty", () => {
    const selected = transitionSidebarSelection(INITIAL_SIDEBAR_SELECTION_STATE, {
      type: "range",
      key: "d",
      orderedKeys: rows,
      activeKey: "b",
    })

    expect(transitionSidebarSelection(selected, { type: "prune", availableKeys: new Set(rows) })).toBe(selected)

    const partial = transitionSidebarSelection(selected, {
      type: "prune",
      availableKeys: new Set(["c", "d", "e"]),
    })

    expect(partial).toEqual({ status: "selected", keys: ["c", "d"], anchor: "c" })

    const empty = transitionSidebarSelection(partial, {
      type: "prune",
      availableKeys: new Set(["a", "f"]),
    })

    expect(empty).toBe(INITIAL_SIDEBAR_SELECTION_STATE)
    expect(selectSidebarSelectionKeys(empty)).toEqual([])
  })

  test("returns the same state for no-op transitions and unknown keys", () => {
    expect(transitionSidebarSelection(INITIAL_SIDEBAR_SELECTION_STATE, { type: "clear" })).toBe(
      INITIAL_SIDEBAR_SELECTION_STATE,
    )
    expect(
      transitionSidebarSelection(INITIAL_SIDEBAR_SELECTION_STATE, {
        type: "range",
        key: "missing",
        orderedKeys: rows,
      }),
    ).toBe(INITIAL_SIDEBAR_SELECTION_STATE)
    expect(
      transitionSidebarSelection(INITIAL_SIDEBAR_SELECTION_STATE, {
        type: "toggle",
        key: "missing",
        orderedKeys: rows,
      }),
    ).toBe(INITIAL_SIDEBAR_SELECTION_STATE)

    const selected = transitionSidebarSelection(INITIAL_SIDEBAR_SELECTION_STATE, {
      type: "range",
      key: "c",
      orderedKeys: rows,
      activeKey: "a",
    })

    expect(
      transitionSidebarSelection(selected, {
        type: "range",
        key: "c",
        orderedKeys: rows,
        activeKey: "a",
      }),
    ).toBe(selected)
  })
})

describe("sidebar bulk delete", () => {
  test("skips sessions whose ancestor on the same server is also selected", () => {
    const parents = new Map([
      ["child", "parent"],
      ["grandchild", "child"],
      ["subagent", "parent"],
    ])

    const target = (server: string, id: string) => ({ server, session: { id, parentID: parents.get(id) } })

    const roots = selectSidebarDeleteRoots(
      [
        target("a", "parent"),
        target("a", "grandchild"),
        target("a", "subagent"),
        target("b", "subagent"),
        target("a", "other"),
      ],
      (server, sessionID) => (server === "a" ? parents.get(sessionID) : undefined),
    )

    expect(roots.map((entry) => `${entry.server}:${entry.session.id}`)).toEqual(["a:parent", "b:subagent", "a:other"])
  })
})
