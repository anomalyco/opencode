import { afterEach, expect, test } from "bun:test"
import type { CommandOption } from "./command"
import { createAppKeymap, registerCommandLayers } from "./keymap"

const cleanup: (() => void)[] = []

afterEach(() => {
  cleanup.splice(0).forEach((dispose) => dispose())
  document.body.replaceChildren()
})

function setup(options: CommandOption[], input?: { custom?: string[]; blocked?: () => boolean }) {
  const app = createAppKeymap({
    blocked: input?.blocked ?? (() => false),
    editable: (target) => target instanceof HTMLElement && target.isContentEditable,
  })

  const layers = registerCommandLayers(app.keymap, options, (id) => input?.custom?.includes(id) ?? false)

  cleanup.push(() => {
    layers()
    app.destroy()
  })

  return app
}

function press(target: HTMLElement, init: KeyboardEventInit, capsLock = false) {
  const event = new KeyboardEvent("keydown", { bubbles: true, cancelable: true, ...init })

  // happy-dom does not carry modifierCapsLock, so simulate the browser's modifier state directly.
  if (capsLock) Object.defineProperty(event, "getModifierState", { value: (key: string) => key === "CapsLock" })

  target.dispatchEvent(event)

  return event
}

function editor() {
  const element = document.createElement("div")
  element.contentEditable = "true"
  document.body.append(element)
  element.focus()

  return element
}

function command(id: string, keybind: string, ran: string[], extra?: Partial<CommandOption>): CommandOption {
  return { id, title: id, keybind, onSelect: () => void ran.push(id), ...extra }
}

// happy-dom never reports a Mac platform, so mod is Ctrl here.
test("a command with a when wins only in its context, then a user's binding, then the first registered", () => {
  const ran: string[] = []
  const inside = { value: true }
  setup(
    [
      command("tab.close", "mod+w", ran),
      command("file.close", "mod+w", ran),
      command("terminal.close", "mod+w", ran, { when: () => inside.value }),
    ],
    { custom: ["file.close"] },
  )

  press(document.body, { key: "w", ctrlKey: true })
  inside.value = false
  press(document.body, { key: "w", ctrlKey: true })

  expect(ran).toEqual(["terminal.close", "file.close"])
})

test("a declining command passes the key to the next command, and finally to the focused element", () => {
  const ran: string[] = []
  const skip = { value: true }
  setup([
    command("session.rename", "ctrl+r", ran, { skip: () => skip.value }),
    command("plugin.run", "ctrl+r", ran, { onSelect: () => (ran.push("plugin.run"), false) }),
  ])

  const declined = press(document.body, { key: "r", ctrlKey: true })
  skip.value = false
  const handled = press(document.body, { key: "r", ctrlKey: true })

  expect(ran).toEqual(["plugin.run", "session.rename"])
  expect(declined.defaultPrevented).toBe(false)
  expect(handled.defaultPrevented).toBe(true)
})

test("a key that types a character fires in a text field only for an editable command", () => {
  const ran: string[] = []
  setup([
    command("review.next", "j", ran),
    command("prompt.stop", "escape", ran, { editable: true }),
    command("model.choose", "mod+'", ran),
  ])
  const field = editor()

  const typed = press(field, { key: "j" })
  press(field, { key: "Escape" })
  press(field, { key: "'", ctrlKey: true })
  field.blur()
  press(document.body, { key: "j" })

  expect(typed.defaultPrevented).toBe(false)
  expect(ran).toEqual(["prompt.stop", "model.choose", "review.next"])
})

test("a focus target's command wins inside the target and is absent outside it", () => {
  const ran: string[] = []
  const field = editor()
  const outside = document.createElement("button")
  document.body.append(outside)
  setup([
    command("dialog.close", "escape", ran, { editable: true }),
    command("prompt.stop", "escape", ran, { editable: true, target: () => field }),
  ])

  press(field, { key: "Escape" })
  outside.focus()
  press(outside, { key: "Escape" })

  expect(ran).toEqual(["prompt.stop", "dialog.close"])
})

test("chords run from any focus when their first key has a modifier, and only outside text fields otherwise", () => {
  const ran: string[] = []
  setup([command("comment.toggle", "mod+k mod+c", ran), command("inbox.go", "g i", ran)])
  const field = editor()

  press(field, { key: "k", ctrlKey: true })
  press(field, { key: "c", ctrlKey: true })
  const typed = press(field, { key: "g" })
  press(field, { key: "i" })
  field.blur()
  press(document.body, { key: "g" })
  press(document.body, { key: "i" })

  expect(typed.defaultPrevented).toBe(false)
  expect(ran).toEqual(["comment.toggle", "inbox.go"])
})

test("Escape cancels a pending chord without running a command, and Backspace takes back its last key", () => {
  const ran: string[] = []

  const app = setup([
    command("tab.new", "ctrl+x t", ran),
    command("tab.close", "ctrl+x w", ran),
    command("prompt.stop", "escape", ran, { editable: true }),
  ])

  press(document.body, { key: "x", ctrlKey: true })
  expect(
    app.keymap
      .getActiveKeys()
      .map((key) => String(key.command))
      .sort(),
  ).toEqual(["tab.close", "tab.new"])
  press(document.body, { key: "Escape" })
  press(document.body, { key: "t" })
  expect(ran).toEqual([])
  expect(app.keymap.getPendingSequence()).toHaveLength(0)

  press(document.body, { key: "x", ctrlKey: true })
  press(document.body, { key: "Backspace" })
  expect(app.keymap.getPendingSequence()).toHaveLength(0)
})

test.each([
  { name: "composing", init: { key: "Escape", isComposing: true } },
  { name: "Safari's composition Enter", init: { key: "Escape", keyCode: 229 } },
])("keys are left to the IME while it composes: $name", (row) => {
  const ran: string[] = []
  setup([command("prompt.stop", "escape", ran, { editable: true })])

  const event = press(editor(), row.init)

  expect(event.defaultPrevented).toBe(false)
  expect(ran).toEqual([])
})

test("keys are left alone while keybinds are blocked", () => {
  const ran: string[] = []
  const blocked = { value: true }
  setup([command("palette", "mod+k", ran)], { blocked: () => blocked.value })

  press(document.body, { key: "k", ctrlKey: true })
  blocked.value = false
  press(document.body, { key: "k", ctrlKey: true })

  expect(ran).toEqual(["palette"])
})

// A page prompt in the browser pane is a modal alert dialog; the app's keys stay off inside it and work everywhere else.
test("a modal alert dialog keeps command keys from running inside it", () => {
  const ran: string[] = []
  setup([command("palette", "mod+k", ran)])
  const prompt = document.createElement("div")
  prompt.setAttribute("role", "alertdialog")
  prompt.setAttribute("aria-modal", "true")
  const field = document.createElement("input")
  prompt.append(field)
  document.body.append(prompt)

  press(field, { key: "k", ctrlKey: true })
  press(document.body, { key: "k", ctrlKey: true })

  expect(ran).toEqual(["palette"])
})

test.each([
  { keybind: "mod+alt+.", init: { key: "≥", code: "Period", ctrlKey: true, altKey: true } },
  { keybind: "mod+shift+[", init: { key: "{", code: "BracketLeft", ctrlKey: true, shiftKey: true } },
  { keybind: "alt+arrowup", init: { key: "ArrowUp", altKey: true } },
  { keybind: "mod+comma", init: { key: ",", ctrlKey: true } },
  { keybind: "mod+shift+comma", init: { key: "<", code: "Comma", ctrlKey: true, shiftKey: true } },
  { keybind: "shift+enter", init: { key: "Enter", shiftKey: true } },
  { keybind: "mod+f", init: { key: "а", code: "KeyF", ctrlKey: true } },
  { keybind: "mod+shift+f", init: { key: "А", code: "KeyF", ctrlKey: true, shiftKey: true } },
  { keybind: "mod+comma", init: { key: "б", code: "Comma", ctrlKey: true } },
  { keybind: "ctrl+`", init: { key: "ё", code: "Backquote", ctrlKey: true } },
  { keybind: "mod+1", init: { key: "١", code: "Digit1", ctrlKey: true } },
  // Latin alternate layouts (e.g. Dvorak) keep their ASCII logical key rather than physical code.
  { keybind: "mod+f", init: { key: "f", code: "KeyY", ctrlKey: true } },
])("$keybind matches the key the layout types", (row) => {
  const ran: string[] = []
  setup([command("run", row.keybind, ran)])

  press(document.body, row.init)

  expect(ran).toEqual(["run"])
})

// Firefox on Windows with Caps Lock on reports Ctrl+A as key "A" with shiftKey, and Ctrl+Shift+A as key "a" without it;
// Chromium reports shiftKey correctly but still flips letter case. Neither should change which shortcut fires.
test.each([
  {
    name: "Caps Lock off, Ctrl+A",
    capsLock: false,
    keybind: "select.all",
    init: { key: "a", code: "KeyA", ctrlKey: true },
  },
  {
    name: "Caps Lock off, Ctrl+Shift+A",
    capsLock: false,
    keybind: "auto.accept",
    init: { key: "A", code: "KeyA", ctrlKey: true, shiftKey: true },
  },
  {
    name: "Caps Lock on, Ctrl+A (Firefox)",
    capsLock: true,
    keybind: "select.all",
    init: { key: "A", code: "KeyA", ctrlKey: true, shiftKey: true },
  },
  {
    name: "Caps Lock on, Ctrl+Shift+A (Firefox)",
    capsLock: true,
    keybind: "auto.accept",
    init: { key: "a", code: "KeyA", ctrlKey: true, shiftKey: false },
  },
  {
    name: "Caps Lock on, Ctrl+A (Chromium)",
    capsLock: true,
    keybind: "select.all",
    init: { key: "A", code: "KeyA", ctrlKey: true, shiftKey: false },
  },
  {
    name: "Caps Lock on, Ctrl+Shift+A (Chromium)",
    capsLock: true,
    keybind: "auto.accept",
    init: { key: "a", code: "KeyA", ctrlKey: true, shiftKey: true },
  },
])("Caps Lock does not change which shortcut a letter triggers: $name", (row) => {
  const ran: string[] = []
  setup([command("select.all", "mod+a", ran), command("auto.accept", "mod+shift+a", ran)])

  press(editor(), row.init, row.capsLock)

  expect(ran).toEqual([row.keybind])
})
