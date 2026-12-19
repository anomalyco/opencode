/** @jsxImportSource @opentui/solid */
import type { KeymapCommand } from "@opencode/plugin/tui/context"
import type { TextareaRenderable } from "@opentui/core"
import { useKeymap } from "@opentui/keymap/solid"
import { testRender } from "@opentui/solid"
import { expect, test } from "bun:test"
import { createSignal } from "solid-js"
import { ConfigProvider, useConfig, type Info, type Interface } from "../src/config"
import { Keymap } from "../src/context/keymap"
import { createTuiResolvedConfig } from "./fixture/tui-runtime"

test("applies input binding edits to the focused textarea", async () => {
  const info: Info = {}
  const service: Interface = {
    get: async () => info,
    update: async (update) => {
      update(info)
      return info
    },
  }
  let config: ReturnType<typeof useConfig> | undefined
  function Prompt() {
    config = useConfig()
    return <textarea focused initialValue={"aaa\nbbbccc"} />
  }

  const app = await testRender(
    () => (
      <ConfigProvider config={createTuiResolvedConfig()} service={service}>
        <Keymap.Provider>
          <Prompt />
        </Keymap.Provider>
      </ConfigProvider>
    ),
    { width: 80, height: 24, kittyKeyboard: true },
  )
  try {
    const editor = app.renderer.currentFocusedEditor
    if (!editor || !config) throw new Error("Expected a focused editor and config")
    editor.cursorOffset = 7
    app.mockInput.pressKey("HOME")
    expect(editor.cursorOffset).toBe(4)

    await config.update((draft) => {
      draft.keybinds = {
        "input.buffer.home": "ctrl+shift+home",
        "input.buffer.end": "ctrl+end",
      }
    })
    editor.cursorOffset = 7
    app.mockInput.pressKey("HOME", { ctrl: true, shift: true })
    expect(editor.cursorOffset).toBe(0)
    app.mockInput.pressKey("END", { ctrl: true })
    expect(editor.cursorOffset).toBe(10)

    await config.update((draft) => {
      delete draft.keybinds
    })
    app.mockInput.pressKey("HOME")
    expect(editor.cursorOffset).toBe(4)
    expect(app.renderer.currentFocusedEditor).toBe(editor)
    expect(editor.plainText).toBe("aaa\nbbbccc")
  } finally {
    app.renderer.destroy()
  }
})

test("legacy page key aliases compile as page keys", async () => {
  let read = () => ({ up: "", down: "" })

  function Harness() {
    const shortcuts = Keymap.useShortcuts()
    Keymap.createLayer(() => ({
      commands: [
        { id: "session.page.up", run() {} },
        { id: "session.page.down", run() {} },
      ],
    }))
    read = () => ({
      up: shortcuts.get("session.page.up") ?? "",
      down: shortcuts.get("session.page.down") ?? "",
    })
    return <box />
  }

  const app = await testRender(() => (
    <ConfigProvider
      config={createTuiResolvedConfig({
        keybinds: {
          "session.page.up": "pgup",
          "session.page.down": "pgdown",
        },
      })}
    >
      <Keymap.Provider>
        <Harness />
      </Keymap.Provider>
    </ConfigProvider>
  ))
  try {
    expect(read()).toEqual({ up: "pgup", down: "pgdn" })
  } finally {
    app.renderer.destroy()
  }
})

test("formats navigation keys as arrows", async () => {
  let read = () => ({}) as Record<string, string>
  const commands = ["session.parent", "session.child.first"]

  function Harness() {
    const shortcuts = Keymap.useShortcuts()
    Keymap.createLayer(() => ({
      commands: commands.map((id) => ({ id, run() {} })),
    }))
    read = () => Object.fromEntries(commands.map((id) => [id, shortcuts.get(id) ?? ""]))
    return <box />
  }

  const app = await testRender(() => (
    <ConfigProvider config={createTuiResolvedConfig()}>
      <Keymap.Provider>
        <Harness />
      </Keymap.Provider>
    </ConfigProvider>
  ))
  try {
    expect(read()).toEqual({
      "session.parent": "↑",
      "session.child.first": "↓",
    })
  } finally {
    app.renderer.destroy()
  }
})

test("returns every formatted command shortcut", async () => {
  let read = () => [] as readonly string[]

  function Harness() {
    const shortcuts = Keymap.useShortcuts()
    Keymap.createLayer(() => ({
      commands: [{ id: "demo.command", bind: "x,y", run() {} }],
    }))
    read = () => shortcuts.list("demo.command")
    return <box />
  }

  const app = await testRender(() => (
    <ConfigProvider config={createTuiResolvedConfig()}>
      <Keymap.Provider>
        <Harness />
      </Keymap.Provider>
    </ConfigProvider>
  ))
  try {
    expect(read()).toEqual(["x", "y"])
  } finally {
    app.renderer.destroy()
  }
})

test("re-registered commands keep their opencode object until its data changes", async () => {
  const [title, setTitle] = createSignal("Demo")
  const [description, setDescription] = createSignal<string | undefined>("Runs the demo")
  const [version, setVersion] = createSignal(0)
  let opencode = () => undefined as KeymapCommand | undefined
  let command = () => undefined as KeymapCommand | undefined

  function Harness() {
    const keymap = useKeymap()
    const commands = Keymap.useCommands()
    Keymap.createLayer(() => ({
      commands: [
        {
          id: "demo.command",
          title: title(),
          ...(description() === undefined ? {} : { description: description() }),
          palette: true,
          suggested: version() >= 0,
          run() {},
        },
      ],
    }))
    opencode = () =>
      keymap.getCommandEntries({ visibility: "registered" }).find((entry) => entry.command.name === "demo.command")
        ?.command.opencode
    command = () => commands().find((item) => item.id === "demo.command")
    return <box />
  }

  const app = await testRender(() => (
    <ConfigProvider config={createTuiResolvedConfig()}>
      <Keymap.Provider>
        <Harness />
      </Keymap.Provider>
    </ConfigProvider>
  ))
  try {
    const first = opencode()
    setVersion(1)
    expect(opencode()).toBe(first)

    setTitle("Renamed")
    expect(opencode()).not.toBe(first)
    expect(command()?.title).toBe("Renamed")

    setDescription(undefined)
    expect(command()?.description).toBeUndefined()
  } finally {
    app.renderer.destroy()
  }
})

test("re-registered commands keep inline slash objects until their fields change", async () => {
  const [aliases, setAliases] = createSignal(["d"])
  const [version, setVersion] = createSignal(0)
  let registered = () => undefined as { opencode?: unknown; slash?: unknown } | undefined
  let command = () => undefined as KeymapCommand | undefined

  function Harness() {
    const keymap = useKeymap()
    const commands = Keymap.useCommands()
    Keymap.createLayer(() => ({
      commands: [
        {
          id: "demo.slash",
          title: "Demo",
          suggested: version() >= 0,
          slash: { name: "demo", aliases: aliases(), arguments: true },
          run() {},
        },
      ],
    }))
    registered = () =>
      keymap.getCommandEntries({ visibility: "registered" }).find((entry) => entry.command.name === "demo.slash")
        ?.command
    command = () => commands().find((item) => item.id === "demo.slash")
    return <box />
  }

  const app = await testRender(() => (
    <ConfigProvider config={createTuiResolvedConfig()}>
      <Keymap.Provider>
        <Harness />
      </Keymap.Provider>
    </ConfigProvider>
  ))
  try {
    const first = registered()
    setVersion(1)
    expect(registered()?.opencode).toBe(first?.opencode)
    expect(registered()?.slash).toBe(first?.slash)

    setAliases(["d", "dm"])
    expect(registered()?.opencode).not.toBe(first?.opencode)
    expect(command()?.slash?.aliases).toEqual(["d", "dm"])
  } finally {
    app.renderer.destroy()
  }
})

test("global commands stay reachable when the mode changes", async () => {
  const calls: string[] = []
  let exercise = () => {}

  function Harness() {
    const keymap = Keymap.use()
    Keymap.createLayer(() => ({
      mode: "global",
      commands: [{ id: "session.list", run: () => void calls.push("global") }],
    }))
    Keymap.createLayer(() => ({
      commands: [{ id: "model.list", run: () => void calls.push("base") }],
    }))

    exercise = () => {
      keymap.dispatch("session.list")
      keymap.dispatch("model.list")
      const pop = keymap.mode.push("question")
      keymap.dispatch("session.list")
      keymap.dispatch("model.list")
      pop()
    }
    return <box />
  }

  const app = await testRender(() => (
    <ConfigProvider config={createTuiResolvedConfig()}>
      <Keymap.Provider>
        <Harness />
      </Keymap.Provider>
    </ConfigProvider>
  ))
  try {
    exercise()
    expect(calls).toEqual(["global", "base", "global"])
  } finally {
    app.renderer.destroy()
  }
})

test("unmatched leader sequences do not type into the focused input", async () => {
  const calls: string[] = []
  let input!: TextareaRenderable

  function Harness() {
    Keymap.createLayer(() => ({
      commands: [{ id: "demo.command", bind: "<leader>a", run: () => void calls.push("leader") }],
    }))
    return <textarea ref={(value: TextareaRenderable) => (input = value)} focused />
  }

  const app = await testRender(
    () => (
      <ConfigProvider config={createTuiResolvedConfig()}>
        <Keymap.Provider>
          <Harness />
        </Keymap.Provider>
      </ConfigProvider>
    ),
    { width: 40, height: 5, kittyKeyboard: true },
  )
  try {
    app.mockInput.typeText("probe-")
    app.mockInput.pressKey("x", { ctrl: true })
    app.mockInput.pressKey("z")
    app.mockInput.pressKey("x", { ctrl: true })
    app.mockInput.pressKey("a")
    app.mockInput.typeText("z")
    expect(input.plainText).toBe("probe-z")
    expect(calls).toEqual(["leader"])
  } finally {
    app.renderer.destroy()
  }
})

test("navigation keys move the cursor in the focused textarea instead of scrolling", async () => {
  const calls: string[] = []

  function Harness() {
    // Session-style global layers at priority 0 bind the same navigation keys; the textarea layer must win.
    Keymap.createLayer(() => ({
      mode: "global",
      priority: 0,
      commands: [
        { id: "session.page.up", run: () => void calls.push("scroll-up") },
        { id: "session.page.down", run: () => void calls.push("scroll-down") },
        { id: "session.first", run: () => void calls.push("jump-first") },
        { id: "session.last", run: () => void calls.push("jump-last") },
      ],
    }))
    return <textarea focused initialValue={"first line\nsecond line\nthird line"} />
  }

  const app = await testRender(
    () => (
      <ConfigProvider config={createTuiResolvedConfig()}>
        <Keymap.Provider>
          <Harness />
        </Keymap.Provider>
      </ConfigProvider>
    ),
    { width: 80, height: 24, kittyKeyboard: true },
  )
  try {
    const editor = app.renderer.currentFocusedEditor
    if (!editor) throw new Error("Expected a focused editor")
    const end = editor.plainText.length
    editor.cursorOffset = 15

    app.mockInput.pressKey("HOME")
    expect(editor.cursorOffset).toBe(11)

    app.mockInput.pressKey("HOME")
    expect(editor.cursorOffset).toBe(0)

    app.mockInput.pressKey("END")
    expect(editor.cursorOffset).toBe(10)

    app.mockInput.pressKey("END")
    expect(editor.cursorOffset).toBe(end)

    app.mockInput.pressKey("HOME", { ctrl: true })
    expect(editor.cursorOffset).toBe(0)

    app.mockInput.pressKey("END", { ctrl: true })
    expect(editor.cursorOffset).toBe(end)

    editor.cursorOffset = 4
    await app.mockInput.pressKeys(["\x1B[6~"])
    expect(editor.cursorOffset).toBe(15)

    await app.mockInput.pressKeys(["\x1B[5~"])
    expect(editor.cursorOffset).toBe(4)

    expect(calls).toEqual([])
    expect(app.renderer.currentFocusedEditor).toBe(editor)
  } finally {
    app.renderer.destroy()
  }
})

test("home and end count wide characters as one cursor stop", async () => {
  const calls: string[] = []

  function Harness() {
    // Session-style global layers at priority 0 bind the same navigation keys; the textarea layer must win.
    Keymap.createLayer(() => ({
      mode: "global",
      priority: 0,
      commands: [
        { id: "session.page.up", run: () => void calls.push("scroll-up") },
        { id: "session.page.down", run: () => void calls.push("scroll-down") },
        { id: "session.first", run: () => void calls.push("jump-first") },
        { id: "session.last", run: () => void calls.push("jump-last") },
      ],
    }))
    return <textarea focused initialValue={"中文字\nabcdef\nzzz"} />
  }

  const app = await testRender(
    () => (
      <ConfigProvider config={createTuiResolvedConfig()}>
        <Keymap.Provider>
          <Harness />
        </Keymap.Provider>
      </ConfigProvider>
    ),
    { width: 80, height: 24, kittyKeyboard: true },
  )
  try {
    const editor = app.renderer.currentFocusedEditor
    if (!editor) throw new Error("Expected a focused editor")
    // 中文字 spans six display cells, so "abcdef" occupies cells 7 through 12 in cursor offsets.
    editor.cursorOffset = 10

    app.mockInput.pressKey("END")
    expect(editor.cursorOffset).toBe(13)

    app.mockInput.pressKey("END")
    expect(editor.cursorOffset).toBe(17)

    app.mockInput.pressKey("HOME")
    expect(editor.cursorOffset).toBe(14)

    app.mockInput.pressKey("HOME")
    expect(editor.cursorOffset).toBe(0)

    editor.cursorOffset = 10
    app.mockInput.pressKey("HOME")
    expect(editor.cursorOffset).toBe(7)

    app.mockInput.pressKey("HOME")
    expect(editor.cursorOffset).toBe(0)

    app.mockInput.pressKey("END", { ctrl: true })
    expect(editor.cursorOffset).toBe(17)

    app.mockInput.pressKey("HOME", { ctrl: true })
    expect(editor.cursorOffset).toBe(0)

    // The case from the PTY report: typing after a single End from mid-line lands inside the same line.
    editor.cursorOffset = 10
    app.mockInput.pressKey("END")
    app.mockInput.typeText("X")
    expect(editor.plainText).toBe("中文字\nabcdefX\nzzz")

    expect(calls).toEqual([])
    expect(app.renderer.currentFocusedEditor).toBe(editor)
  } finally {
    app.renderer.destroy()
  }
})

test("explicit session keybinds keep priority over the input defaults", async () => {
  const info: Info = {}
  const service: Interface = {
    get: async () => info,
    update: async (update) => {
      update(info)
      return info
    },
  }
  const calls: string[] = []
  let config: ReturnType<typeof useConfig> | undefined

  function Harness() {
    config = useConfig()
    // Session-style global layers at priority 0 bind the same navigation keys; the textarea layer must win.
    Keymap.createLayer(() => ({
      mode: "global",
      priority: 0,
      commands: [
        { id: "session.page.up", run: () => void calls.push("scroll-up") },
        { id: "session.page.down", run: () => void calls.push("scroll-down") },
        { id: "session.first", run: () => void calls.push("jump-first") },
        { id: "session.last", run: () => void calls.push("jump-last") },
      ],
    }))
    return <textarea focused initialValue={"first line\nsecond line\nthird line"} />
  }

  const app = await testRender(
    () => (
      <ConfigProvider config={createTuiResolvedConfig()} service={service}>
        <Keymap.Provider>
          <Harness />
        </Keymap.Provider>
      </ConfigProvider>
    ),
    { width: 80, height: 24, kittyKeyboard: true },
  )
  try {
    const editor = app.renderer.currentFocusedEditor
    if (!editor || !config) throw new Error("Expected a focused editor and config")
    const end = editor.plainText.length

    // Defaults: the input owns home/end and the session layer never fires.
    editor.cursorOffset = 15
    app.mockInput.pressKey("HOME")
    expect(editor.cursorOffset).toBe(11)
    expect(calls).toEqual([])

    // Explicit history bindings take both keys back.
    await config.update((draft) => {
      draft.keybinds = { "session.first": "home", "session.last": "end" }
    })
    editor.cursorOffset = 15
    app.mockInput.pressKey("HOME")
    expect(editor.cursorOffset).toBe(15)
    app.mockInput.pressKey("END")
    expect(editor.cursorOffset).toBe(15)
    expect(calls).toEqual(["jump-first", "jump-last"])

    // The keys the user did not claim keep working in the input.
    app.mockInput.pressKey("HOME", { ctrl: true })
    expect(editor.cursorOffset).toBe(0)
    app.mockInput.pressKey("END", { ctrl: true })
    expect(editor.cursorOffset).toBe(end)
    editor.cursorOffset = 4
    await app.mockInput.pressKeys(["\x1B[6~"])
    expect(editor.cursorOffset).toBe(15)

    // Removing the overrides restores the default input behavior.
    calls.length = 0
    await config.update((draft) => {
      delete draft.keybinds
    })
    editor.cursorOffset = 15
    app.mockInput.pressKey("HOME")
    expect(editor.cursorOffset).toBe(11)
    expect(calls).toEqual([])
    expect(app.renderer.currentFocusedEditor).toBe(editor)
  } finally {
    app.renderer.destroy()
  }
})
