import { describe, expect, test } from "bun:test"
import { filterList } from "./picker-list"
import {
  HOVER_SETTLE_MS,
  HOVER_WARMUP_MS,
  createThemePickerState,
  selectActiveKey,
  selectNavSource,
  selectPopoverOpen,
  selectPreviewThemeId,
  selectQuery,
  transitionThemePicker,
  type ThemePickerEvent,
  type ThemePickerState,
  type ThemePickerTransition,
} from "./theme-picker-machine"

const ALL_THEMES = [
  "aurora",
  "oc-2",
  "poimandres",
  "gruvbox",
  "rosepine",
  "tokyonight",
  "vesper",
  "monokai",
  "nord",
  "solarized",
  "zenburn",
] as const

function run(state: ThemePickerState, ...events: ThemePickerEvent[]) {
  const steps: ThemePickerTransition[] = []
  events.forEach((event) => steps.push(transitionThemePicker(steps.at(-1)?.state ?? state, event)))

  return steps
}

const open = (currentKey = "oc-2"): ThemePickerEvent => ({ type: "popover.opened", currentKey })

describe("filterList", () => {
  const match = (id: string, query: string) => id.toLowerCase().includes(query.toLowerCase())

  test("preserves the theme list order when query is empty or whitespace", () => {
    expect(filterList(["oc-2", "aurora", "gruvbox", "nord"], "   ", match)).toEqual([
      "oc-2",
      "aurora",
      "gruvbox",
      "nord",
    ])
  })

  test("filters themes with a trimmed query", () => {
    expect(filterList(ALL_THEMES, "  ro  ", match)).toEqual(["aurora", "rosepine"])
  })
})

describe("theme picker state machine", () => {
  test("starts closed with default selectors and ignores non-open events while closed", () => {
    const closed = createThemePickerState()

    expect(selectPopoverOpen(closed)).toBe(false)
    expect(selectQuery(closed)).toBe("")
    expect(selectActiveKey(closed)).toBe("")
    expect(selectNavSource(closed)).toBe("init")
    expect(selectPreviewThemeId(closed)).toBeUndefined()

    const ignored: ThemePickerEvent[] = [
      { type: "popover.closed", restoreFocus: true },
      { type: "disposed" },
      { type: "query.changed", query: "no", filteredKeys: ["nord"] },
      { type: "keyboard.nav", direction: "next", filteredKeys: ["nord"] },
      { type: "pointer.moved", key: "nord" },
      { type: "warmup.elapsed", attempt: 1 },
    ]

    for (const event of ignored) {
      const next = transitionThemePicker(closed, event)
      expect(next.state).toBe(closed)
      expect(next.effects).toEqual([])
    }
  })

  test("popover.opened initializes state and focuses the search input", () => {
    const next = transitionThemePicker(createThemePickerState(), open("gruvbox"))

    expect(next.state).toEqual({
      status: "open",
      query: "",
      activeKey: "gruvbox",
      navSource: "init",
      preview: { kind: "idle" },
    })
    expect(next.effects).toEqual([{ type: "focus.input" }])
    expect(selectPopoverOpen(next.state)).toBe(true)
    expect(selectActiveKey(next.state)).toBe("gruvbox")
    expect(selectNavSource(next.state)).toBe("init")
    expect(selectPreviewThemeId(next.state)).toBeUndefined()
  })

  test("keyboard.nav handles 0 filtered items as a safe no-op", () => {
    const opened = transitionThemePicker(createThemePickerState(), open("oc-2")).state
    const next = transitionThemePicker(opened, { type: "keyboard.nav", direction: "next", filteredKeys: [] })

    expect(next.state).toBe(opened)
    expect(next.effects).toEqual([])
    expect(selectActiveKey(next.state)).toBe("oc-2")
  })

  test("keyboard.nav ArrowUp with 1 filtered item stays on that item and never produces -1 or undefined", () => {
    const steps = run(
      createThemePickerState(),
      open("nord"),
      { type: "keyboard.nav", direction: "prev", filteredKeys: ["nord"] },
      { type: "keyboard.nav", direction: "prev", filteredKeys: ["nord"] },
    )

    expect(steps[1]!.state).toEqual({
      status: "open",
      query: "",
      activeKey: "nord",
      navSource: "keyboard",
      preview: { kind: "active", key: "nord" },
    })
    expect(steps[1]!.effects).toEqual([{ type: "preview.apply", key: "nord" }])
    expect(steps[2]!.state).toBe(steps[1]!.state)
    expect(steps[2]!.effects).toEqual([])
  })

  test("keyboard.nav wraps next/prev, supports first/last, and cancels any pending hover timer", () => {
    const ids = ["oc-2", "poimandres", "gruvbox"]

    const steps = run(
      createThemePickerState(),
      open("oc-2"),
      { type: "pointer.moved", key: "poimandres" },
      { type: "keyboard.nav", direction: "next", filteredKeys: ids },
      { type: "keyboard.nav", direction: "next", filteredKeys: ids },
      { type: "keyboard.nav", direction: "prev", filteredKeys: ids },
      { type: "keyboard.nav", direction: "first", filteredKeys: ids },
      { type: "keyboard.nav", direction: "last", filteredKeys: ids },
    )

    expect(steps[2]!.effects).toEqual([{ type: "timer.cancel" }, { type: "preview.apply", key: "gruvbox" }])
    expect(selectActiveKey(steps[2]!.state)).toBe("gruvbox")
    expect(selectNavSource(steps[2]!.state)).toBe("keyboard")
    expect(selectPreviewThemeId(steps[2]!.state)).toBe("gruvbox")

    expect(selectActiveKey(steps[3]!.state)).toBe("oc-2")
    expect(selectActiveKey(steps[4]!.state)).toBe("gruvbox")
    expect(selectActiveKey(steps[5]!.state)).toBe("oc-2")
    expect(selectActiveKey(steps[6]!.state)).toBe("gruvbox")
  })

  test("pointer.moved on same id does not restart warmup and prevents warmup starvation", () => {
    const steps = run(
      createThemePickerState(),
      open("oc-2"),
      { type: "pointer.moved", key: "poimandres" },
      { type: "pointer.moved", key: "poimandres" },
    )

    expect(steps[1]!.state).toEqual({
      status: "open",
      query: "",
      activeKey: "poimandres",
      navSource: "pointer",
      preview: { kind: "warming", key: "poimandres", attempt: 1 },
    })
    expect(steps[1]!.effects).toEqual([{ type: "timer.start", attempt: 1, delayMs: HOVER_WARMUP_MS }])
    expect(selectPreviewThemeId(steps[1]!.state)).toBeUndefined()

    expect(steps[2]!.state).toBe(steps[1]!.state)
    expect(steps[2]!.effects).toEqual([])
  })

  test("stale warmup.elapsed attempts are ignored while matching attempt activates preview", () => {
    const steps = run(
      createThemePickerState(),
      open("oc-2"),
      { type: "pointer.moved", key: "poimandres" },
      { type: "pointer.moved", key: "gruvbox" },
      { type: "warmup.elapsed", attempt: 1 },
      { type: "warmup.elapsed", attempt: 2 },
    )

    expect(steps[2]!.effects).toEqual([
      { type: "timer.cancel" },
      { type: "timer.start", attempt: 2, delayMs: HOVER_WARMUP_MS },
    ])
    expect(steps[3]!.state).toBe(steps[2]!.state)
    expect(steps[3]!.effects).toEqual([])

    expect(steps[4]!.state).toEqual({
      status: "open",
      query: "",
      activeKey: "gruvbox",
      navSource: "pointer",
      preview: { kind: "active", key: "gruvbox" },
    })
    expect(steps[4]!.effects).toEqual([{ type: "preview.apply", key: "gruvbox" }])
    expect(selectPreviewThemeId(steps[4]!.state)).toBe("gruvbox")
  })

  test("warm pointer sweeps use settle delay, ignore repeated/stale settles, and cancel settle when returning to active id", () => {
    const steps = run(
      createThemePickerState(),
      open("oc-2"),
      { type: "keyboard.nav", direction: "next", filteredKeys: ["oc-2", "poimandres", "gruvbox", "nord"] },
      // Moving pointer onto the already-active theme updates navSource without redundant preview.apply.
      { type: "pointer.moved", key: "poimandres" },
      // Moving to a different theme while warm starts settling timer.
      { type: "pointer.moved", key: "gruvbox" },
      // Repeating pointer.moved on the same settling id does not restart the timer.
      { type: "pointer.moved", key: "gruvbox" },
      // Sweeping to a third theme increments settle attempt.
      { type: "pointer.moved", key: "nord" },
      // Stale settle attempt is ignored.
      { type: "warmup.elapsed", attempt: 1 },
      // Moving back to currently active preview cancels the pending settle without redundant apply.
      { type: "pointer.moved", key: "poimandres" },
      // Moving to nord again and letting settle elapse applies nord.
      { type: "pointer.moved", key: "nord" },
      { type: "warmup.elapsed", attempt: 1 },
    )

    expect(selectNavSource(steps[2]!.state)).toBe("pointer")
    expect(steps[2]!.effects).toEqual([])

    expect(steps[3]!.effects).toEqual([{ type: "timer.start", attempt: 1, delayMs: HOVER_SETTLE_MS }])
    expect(selectPreviewThemeId(steps[3]!.state)).toBe("poimandres")

    expect(steps[4]!.state).toBe(steps[3]!.state)
    expect(steps[4]!.effects).toEqual([])

    expect(steps[5]!.effects).toEqual([
      { type: "timer.cancel" },
      { type: "timer.start", attempt: 2, delayMs: HOVER_SETTLE_MS },
    ])

    expect(steps[6]!.state).toBe(steps[5]!.state)
    expect(steps[6]!.effects).toEqual([])

    expect(steps[7]!.effects).toEqual([{ type: "timer.cancel" }])
    expect(selectPreviewThemeId(steps[7]!.state)).toBe("poimandres")

    expect(steps[8]!.effects).toEqual([{ type: "timer.start", attempt: 1, delayMs: HOVER_SETTLE_MS }])
    expect(steps[9]!.effects).toEqual([{ type: "preview.apply", key: "nord" }])
    expect(selectPreviewThemeId(steps[9]!.state)).toBe("nord")
  })

  test("query.changed to empty cancels timer and reverts active preview", () => {
    const steps = run(
      createThemePickerState(),
      open("oc-2"),
      { type: "keyboard.nav", direction: "next", filteredKeys: ["oc-2", "gruvbox", "nord"] },
      { type: "pointer.moved", key: "nord" },
      { type: "query.changed", query: "zzzz", filteredKeys: [] },
    )

    expect(steps[3]!.state).toEqual({
      status: "open",
      query: "zzzz",
      activeKey: "",
      navSource: "pointer",
      preview: { kind: "idle" },
    })
    expect(steps[3]!.effects).toEqual([{ type: "timer.cancel" }, { type: "preview.cancel" }])
    expect(selectQuery(steps[3]!.state)).toBe("zzzz")
    expect(selectActiveKey(steps[3]!.state)).toBe("")
    expect(selectPreviewThemeId(steps[3]!.state)).toBeUndefined()
  })

  test("query.changed filtering out active preview switches activeId and preview to top match", () => {
    const steps = run(
      createThemePickerState(),
      open("oc-2"),
      { type: "keyboard.nav", direction: "next", filteredKeys: ["oc-2", "poimandres", "nord", "monokai"] },
      { type: "query.changed", query: "no", filteredKeys: ["nord", "monokai"] },
    )

    expect(steps[2]!.state).toEqual({
      status: "open",
      query: "no",
      activeKey: "nord",
      navSource: "keyboard",
      preview: { kind: "active", key: "nord" },
    })
    expect(steps[2]!.effects).toEqual([{ type: "preview.apply", key: "nord" }])
  })

  test("query.changed cancels warming timer when the warming theme is filtered out", () => {
    const steps = run(
      createThemePickerState(),
      open("oc-2"),
      { type: "pointer.moved", key: "gruvbox" },
      { type: "query.changed", query: "no", filteredKeys: ["nord"] },
    )

    expect(steps[2]!.state).toEqual({
      status: "open",
      query: "no",
      activeKey: "nord",
      navSource: "pointer",
      preview: { kind: "idle" },
    })
    expect(steps[2]!.effects).toEqual([{ type: "timer.cancel" }])
  })

  test("popover.closed cancels timer and active preview and optionally restores trigger focus", () => {
    const withFocus = run(
      createThemePickerState(),
      open("oc-2"),
      { type: "keyboard.nav", direction: "next", filteredKeys: ["oc-2", "gruvbox", "nord"] },
      { type: "pointer.moved", key: "nord" },
      { type: "popover.closed", restoreFocus: true },
    )

    expect(withFocus[3]!.state).toEqual({ status: "closed" })
    expect(withFocus[3]!.effects).toEqual([
      { type: "timer.cancel" },
      { type: "preview.cancel" },
      { type: "focus.trigger" },
    ])

    const withoutFocus = run(
      createThemePickerState(),
      open("oc-2"),
      { type: "keyboard.nav", direction: "next", filteredKeys: ["oc-2", "gruvbox"] },
      { type: "popover.closed" },
    )

    expect(withoutFocus[2]!.state).toEqual({ status: "closed" })
    expect(withoutFocus[2]!.effects).toEqual([{ type: "preview.cancel" }])
  })

  test("disposed cancels timers and active preview without restoring focus", () => {
    const steps = run(
      createThemePickerState(),
      open("oc-2"),
      { type: "keyboard.nav", direction: "next", filteredKeys: ["oc-2", "gruvbox", "nord"] },
      { type: "pointer.moved", key: "nord" },
      { type: "disposed" },
    )

    expect(steps[3]!.state).toEqual({ status: "closed" })
    expect(steps[3]!.effects).toEqual([{ type: "timer.cancel" }, { type: "preview.cancel" }])
  })

  test("option.selected closes popover, cancels timers, selects theme, and restores trigger focus when open", () => {
    const fromPopover = run(
      createThemePickerState(),
      open("oc-2"),
      { type: "pointer.moved", key: "gruvbox" },
      { type: "option.selected", key: "gruvbox" },
    )

    expect(fromPopover[2]!.state).toEqual({ status: "closed" })
    expect(fromPopover[2]!.effects).toEqual([
      { type: "timer.cancel" },
      { type: "theme.select", key: "gruvbox" },
      { type: "focus.trigger" },
    ])

    const whileClosed = transitionThemePicker(createThemePickerState(), {
      type: "option.selected",
      key: "rosepine",
    })

    expect(whileClosed.state).toEqual({ status: "closed" })
    expect(whileClosed.effects).toEqual([{ type: "theme.select", key: "rosepine" }])
  })
})
