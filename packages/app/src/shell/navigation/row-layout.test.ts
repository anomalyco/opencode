import { describe, expect, test } from "bun:test"
import { createStore } from "solid-js/store"
import { DEFAULT_CUSTOM_LAYOUT, DEFAULT_ROW_LAYOUT, ROW_ITEMS, type RowLayout } from "./model"
import {
  editLayout,
  hideItem,
  laneOf,
  layoutLines,
  moveBefore,
  moveItem,
  normalizeLayout,
  nudgeItem,
  resetLayout,
  sameLayout,
  setForm,
  shownLayout,
} from "./row-layout"

const base = (): RowLayout => structuredClone(DEFAULT_ROW_LAYOUT)

const items = (layout: RowLayout) => [...layout.line1, ...layout.line2, ...layout.hidden]

describe("row layout", () => {
  test("moves an item between lanes, keeping it in exactly one", () => {
    const next = moveItem(base(), "server", "line1", 2)

    expect(next.line1).toEqual(["projectIcon", "title", "server", "time"])
    expect(next.line2).toEqual(["projectName", "worktree", "branch"])
    expect(items(next).filter((item) => item === "server")).toHaveLength(1)
    expect(laneOf(next, "server")).toBe("line1")
  })

  test("clamps the index and returns the same layout when nothing moves", () => {
    const layout = base()

    expect(moveItem(layout, "worktree", "line1", 99).line1).toEqual(["projectIcon", "title", "time", "worktree"])
    expect(moveItem(layout, "worktree", "line1", -5).line1[0]).toBe("worktree")
    expect(moveItem(layout, "time", "line1")).toBe(layout)
    expect(moveItem(layout, "title", "line1", 1)).toBe(layout)
  })

  test("drops before another item, or at a lane's end", () => {
    expect(moveBefore(base(), "worktree", "line2", "branch").line2).toEqual([
      "projectName",
      "worktree",
      "branch",
      "server",
    ])
    expect(moveBefore(base(), "projectName", "line2", undefined).line2).toEqual([
      "worktree",
      "branch",
      "server",
      "projectName",
    ])
    expect(moveBefore(base(), "time", "line1", "projectIcon").line1).toEqual(["time", "projectIcon", "title"])
  })

  test("hides an item", () => {
    const next = hideItem(base(), "time")

    expect(next.line1).toEqual(["projectIcon", "title"])
    expect(next.hidden).toEqual(["subagents", "time"])
  })

  test("Title can't be hidden", () => {
    const layout = base()

    expect(moveItem(layout, "title", "hidden")).toBe(layout)
    expect(moveBefore(layout, "title", "hidden", "worktree")).toBe(layout)
    expect(hideItem(layout, "title")).toBe(layout)
    expect(moveItem(layout, "title", "line2", 0).line2[0]).toBe("title")
  })

  test("a layout saved before Line 3 reads with an empty one", () => {
    const { line3: _, ...saved } = structuredClone(DEFAULT_ROW_LAYOUT)

    expect(normalizeLayout(saved)).toEqual(DEFAULT_ROW_LAYOUT)
    expect(moveItem(DEFAULT_ROW_LAYOUT, "server", "line3").line3).toEqual(["server"])
    expect(layoutLines(moveItem(DEFAULT_ROW_LAYOUT, "server", "line3"))).toHaveLength(3)
  })

  test("empty lines collapse, so everything on line 1 is a one-line row", () => {
    const one = (["projectName", "worktree", "branch", "server"] as const).reduce(
      (layout, item) => moveItem(layout, item, "line1"),
      base(),
    )

    expect(layoutLines(base())).toHaveLength(2)
    expect(layoutLines(one)).toEqual([["projectIcon", "title", "time", "projectName", "worktree", "branch", "server"]])
    expect(layoutLines({ ...base(), line1: [], line2: ["title"] })).toEqual([["title"]])
  })

  test("nudges an item left and right within its lane, stopping at the ends", () => {
    const layout = base()

    expect(nudgeItem(layout, "time", -1).line1).toEqual(["projectIcon", "time", "title"])
    expect(nudgeItem(layout, "projectIcon", 1).line1).toEqual(["title", "projectIcon", "time"])
    expect(nudgeItem(layout, "time", 1)).toBe(layout)
    expect(nudgeItem(layout, "projectIcon", -1)).toBe(layout)
  })

  test("sets a form, returning the same layout when it is already set", () => {
    const layout = base()

    expect(setForm(layout, "branch", "icon").forms).toEqual({ branch: "icon", worktree: "icon", server: "name" })
    expect(setForm(layout, "branch", "name")).toBe(layout)
    expect(layout.forms.branch).toBe("name")
  })

  test("normalizes a stored layout", () => {
    const valid = base()

    expect(normalizeLayout(undefined)).toEqual(DEFAULT_CUSTOM_LAYOUT)
    expect(normalizeLayout(undefined)).not.toBe(DEFAULT_ROW_LAYOUT)
    expect(normalizeLayout(valid)).toBe(valid)

    const next = normalizeLayout({
      line1: ["time", "time"],
      line2: ["branch", "time"],
      line3: [],
      hidden: ["title"],
      forms: { branch: "icon", server: "name" },
    })

    expect(next.line1).toEqual(["time", "title"])
    expect(next.line2).toEqual(["branch"])
    expect(next.hidden).toEqual(["projectIcon", "projectName", "worktree", "server", "subagents"])
    expect(next.forms).toEqual({ branch: "icon", worktree: "icon", server: "name" })
    expect([...items(next)].sort()).toEqual([...ROW_ITEMS].sort())
  })

  test("a layout with only Title on a line lists everything else as Hidden", () => {
    const next = normalizeLayout({ line1: [], line2: ["title"], hidden: [], forms: DEFAULT_ROW_LAYOUT.forms })

    expect(next.line2).toEqual(["title"])
    expect(next.hidden).toEqual(ROW_ITEMS.filter((item) => item !== "title"))
    expect(layoutLines(next)).toEqual([["title"]])
  })

  test("any edit saves as Custom from the layout on screen, and Reset layout restores the default", () => {
    const custom = hideItem(base(), "time")

    const edited = editLayout({ rowDetails: "detailed", rowLayout: custom }, (layout) =>
      setForm(layout, "branch", "icon"),
    )

    expect(edited.rowDetails).toBe("custom")
    expect(edited.rowLayout.line1).toEqual(DEFAULT_ROW_LAYOUT.line1)
    expect(edited.rowLayout.forms.branch).toBe("icon")
    expect(DEFAULT_ROW_LAYOUT.forms.branch).toBe("name")
    expect(editLayout({ rowDetails: "custom", rowLayout: custom }, (layout) => layout).rowLayout).toEqual(custom)
    expect(shownLayout({ rowDetails: "compact", rowLayout: edited.rowLayout })).toBeUndefined()
    expect(shownLayout({ rowDetails: "detailed", rowLayout: edited.rowLayout })).toEqual(DEFAULT_ROW_LAYOUT)
    expect(shownLayout(edited)).toEqual(edited.rowLayout)
    expect(shownLayout({ rowDetails: "custom" })).toEqual(DEFAULT_CUSTOM_LAYOUT)
    expect(resetLayout()).toEqual(DEFAULT_CUSTOM_LAYOUT)
    expect(resetLayout()).not.toBe(DEFAULT_ROW_LAYOUT)
  })

  test("edits a stored layout, which is a store proxy, and leaves it unchanged", () => {
    const [stored] = createStore({ layout: hideItem(base(), "branch") })

    const edited = editLayout({ rowDetails: "custom", rowLayout: stored.layout }, (layout) =>
      hideItem(layout, "server"),
    )

    expect(laneOf(edited.rowLayout, "server")).toBe("hidden")
    expect(laneOf(stored.layout, "server")).toBe("line2")
  })

  test("compares layouts by lanes and forms", () => {
    expect(sameLayout(base(), base())).toBe(true)
    expect(sameLayout(base(), nudgeItem(base(), "time", -1))).toBe(false)
    expect(sameLayout(base(), setForm(base(), "server", "icon"))).toBe(false)
  })
})
