import { describe, expect, test } from "bun:test"
import {
  createFontPickerState,
  filterFontOptions,
  selectActiveKey,
  selectNavSource,
  selectPopoverOpen,
  selectQuery,
  transitionFontPicker,
  type FontPickerEvent,
  type FontPickerState,
  type FontPickerTransition,
} from "./font-picker-machine"

const FONTS = ["Consolas", "JetBrains Mono", "Ubuntu", "Ubuntu Mono", "Inter"] as const

function run(state: FontPickerState, ...events: FontPickerEvent[]) {
  const steps: FontPickerTransition[] = []
  events.forEach((event) => steps.push(transitionFontPicker(steps.at(-1)?.state ?? state, event)))

  return steps
}

const open = (currentKey = "Inter"): FontPickerEvent => ({ type: "popover.opened", currentKey })

describe("filterFontOptions", () => {
  const match = (font: string, query: string) => font.toLowerCase().includes(query.toLowerCase())

  test("preserves order when query is empty or whitespace", () => {
    expect(filterFontOptions(["Consolas", "Ubuntu", "Inter"], "   ", match)).toEqual(["Consolas", "Ubuntu", "Inter"])
  })

  test("filters fonts with a trimmed, case-insensitive query", () => {
    expect(filterFontOptions(FONTS, "  ubun  ", match)).toEqual(["Ubuntu", "Ubuntu Mono"])
  })
})

describe("font picker state machine", () => {
  test("starts closed and ignores non-open events while closed", () => {
    const closed = createFontPickerState()

    expect(selectPopoverOpen(closed)).toBe(false)
    expect(selectQuery(closed)).toBe("")
    expect(selectActiveKey(closed)).toBe("")
    expect(selectNavSource(closed)).toBe("init")

    const ignored: FontPickerEvent[] = [
      { type: "popover.closed", restoreFocus: true },
      { type: "disposed" },
      { type: "query.changed", query: "u", filteredKeys: ["Ubuntu"] },
      { type: "keyboard.nav", direction: "next", filteredKeys: ["Ubuntu"] },
      { type: "pointer.moved", key: "Ubuntu" },
    ]

    for (const event of ignored) {
      const next = transitionFontPicker(closed, event)
      expect(next.state).toBe(closed)
      expect(next.effects).toEqual([])
    }
  })

  test("popover.opened initializes state and focuses the search input", () => {
    const next = transitionFontPicker(createFontPickerState(), open("Consolas"))

    expect(next.state).toEqual({ status: "open", query: "", activeKey: "Consolas", navSource: "init" })
    expect(next.effects).toEqual([{ type: "focus.input" }])
    expect(selectPopoverOpen(next.state)).toBe(true)
    expect(selectActiveKey(next.state)).toBe("Consolas")
  })

  test("keyboard.nav wraps and supports first/last", () => {
    const steps = run(
      createFontPickerState(),
      open("Inter"),
      { type: "keyboard.nav", direction: "next", filteredKeys: ["Inter", "Consolas", "Ubuntu"] },
      { type: "keyboard.nav", direction: "next", filteredKeys: ["Inter", "Consolas", "Ubuntu"] },
      { type: "keyboard.nav", direction: "next", filteredKeys: ["Inter", "Consolas", "Ubuntu"] },
      { type: "keyboard.nav", direction: "first", filteredKeys: ["Inter", "Consolas", "Ubuntu"] },
      { type: "keyboard.nav", direction: "last", filteredKeys: ["Inter", "Consolas", "Ubuntu"] },
    )

    expect(selectActiveKey(steps[1]!.state)).toBe("Consolas")
    expect(selectActiveKey(steps[2]!.state)).toBe("Ubuntu")
    expect(selectActiveKey(steps[3]!.state)).toBe("Inter")
    expect(selectActiveKey(steps[4]!.state)).toBe("Inter")
    expect(selectActiveKey(steps[5]!.state)).toBe("Ubuntu")
    expect(selectNavSource(steps[1]!.state)).toBe("keyboard")
  })

  test("keyboard.nav with no matches is a no-op", () => {
    const opened = transitionFontPicker(createFontPickerState(), open("Consolas")).state
    const next = transitionFontPicker(opened, { type: "keyboard.nav", direction: "next", filteredKeys: [] })

    expect(next.state).toBe(opened)
    expect(next.effects).toEqual([])
  })

  test("query.changed filtering out the active key moves to the top match", () => {
    const steps = run(createFontPickerState(), open("Inter"), {
      type: "query.changed",
      query: "ubun",
      filteredKeys: ["Ubuntu", "Ubuntu Mono"],
    })

    expect(steps[1]!.state).toEqual({ status: "open", query: "ubun", activeKey: "Ubuntu", navSource: "keyboard" })
    expect(steps[1]!.effects).toEqual([])
  })

  test("option.selected commits, closes, and restores trigger focus", () => {
    const steps = run(createFontPickerState(), open("Inter"), {
      type: "option.selected",
      key: "Consolas",
    })

    expect(steps[1]!.state).toEqual({ status: "closed" })
    expect(steps[1]!.effects).toEqual([
      { type: "commit", key: "Consolas" },
      { type: "focus.trigger" },
    ])
  })

  test("popover.closed restores trigger focus only when asked", () => {
    const withFocus = run(createFontPickerState(), open("Inter"), { type: "popover.closed", restoreFocus: true })
    expect(withFocus[1]!.state).toEqual({ status: "closed" })
    expect(withFocus[1]!.effects).toEqual([{ type: "focus.trigger" }])

    const withoutFocus = run(createFontPickerState(), open("Inter"), { type: "popover.closed" })
    expect(withoutFocus[1]!.state).toEqual({ status: "closed" })
    expect(withoutFocus[1]!.effects).toEqual([])
  })
})
