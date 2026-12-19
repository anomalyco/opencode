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
    expect(editor.cursorOffset).toBe(0)

    await config.update((draft) => {
      draft.keybinds = {
        "input.line.home": "home",
        "input.buffer.end": "ctrl+end",
      }
    })
    editor.cursorOffset = 7
    app.mockInput.pressKey("HOME")
    expect(editor.cursorOffset).toBe(4)
    app.mockInput.pressKey("END", { ctrl: true })
    expect(editor.cursorOffset).toBe(10)

    await config.update((draft) => {
      delete draft.keybinds
    })
    app.mockInput.pressKey("HOME")
    expect(editor.cursorOffset).toBe(0)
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

test("leader+shift+letter and leader+shift+arrow are distinct from their unshifted forms", async () => {
  const calls: string[] = []

  function Harness() {
    Keymap.createLayer(() => ({
      commands: [
        { id: "demo.close", bind: "<leader>w", run: () => void calls.push("close") },
        { id: "demo.closeOthers", bind: "<leader>shift+w", run: () => void calls.push("close-others") },
        { id: "demo.closeAll", bind: "ctrl+shift+w", run: () => void calls.push("close-all") },
        { id: "demo.focusRight", bind: "<leader>right", run: () => void calls.push("focus-right") },
        { id: "demo.closeRight", bind: "<leader>shift+right", run: () => void calls.push("close-right") },
        { id: "demo.closeLeft", bind: "<leader>shift+left", run: () => void calls.push("close-left") },
      ],
    }))
    return <textarea focused />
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
    app.mockInput.pressKey("x", { ctrl: true })
    app.mockInput.pressKey("w", { shift: true })
    app.mockInput.pressKey("x", { ctrl: true })
    app.mockInput.pressKey("w")
    app.mockInput.pressKey("w", { ctrl: true, shift: true })
    app.mockInput.pressKey("x", { ctrl: true })
    app.mockInput.pressArrow("right")
    app.mockInput.pressKey("x", { ctrl: true })
    app.mockInput.pressArrow("right", { shift: true })
    app.mockInput.pressKey("x", { ctrl: true })
    app.mockInput.pressArrow("left", { shift: true })
    expect(calls).toEqual(["close-others", "close", "close-all", "focus-right", "close-right", "close-left"])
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
