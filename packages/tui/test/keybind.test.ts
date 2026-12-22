import { expect, test } from "bun:test"
import { resolve } from "../src/config"
import { TuiKeybind } from "../src/config/keybind"
import { parse } from "../src/config/v1/keybind"

test("binds agent cycling only to shift+tab by default", () => {
  expect(TuiKeybind.Definitions["agent.cycle"].default).toBe("shift+tab")
  expect(TuiKeybind.Definitions["agent.cycle.reverse"].default).toBe("none")
})

test("bulk tab close commands take keybind overrides and can be disabled", () => {
  const commands = [
    "session.tab.close_others",
    "session.tab.close_left",
    "session.tab.close_right",
    "session.tab.close_all",
  ]
  const overridden = resolve(
    { keybinds: Object.fromEntries(commands.map((command) => [command, "ctrl+alt+z"])) },
    { terminalSuspend: true },
  )
  commands.forEach((command) => expect(overridden.keybinds.get(command)).toMatchObject([{ key: "ctrl+alt+z" }]))

  const disabled = resolve(
    { keybinds: Object.fromEntries(commands.map((command) => [command, "none"])) },
    { terminalSuspend: true },
  )
  commands.forEach((command) => expect(disabled.keybinds.get(command)).toEqual([]))
})

test("treats none inside a keybind array as disabled", () => {
  expect(
    resolve({ keybinds: { "session.sidebar.toggle": ["none"] } }, { terminalSuspend: true }).keybinds.get(
      "session.sidebar.toggle",
    ),
  ).toEqual([])
  expect(
    resolve({ keybinds: { "session.sidebar.toggle": ["none", "ctrl+b"] } }, { terminalSuspend: true }).keybinds.get(
      "session.sidebar.toggle",
    ),
  ).toMatchObject([{ key: "ctrl+b" }])
  expect(parse({ sidebar_toggle: ["none"] }).sidebar_toggle).toEqual([])
})
