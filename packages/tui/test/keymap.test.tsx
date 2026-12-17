/** @jsxImportSource @opentui/solid */
import type { KeymapCommand } from "@opencode/plugin/tui/context"
import type { TextareaRenderable } from "@opentui/core"
import { useKeymap } from "@opentui/keymap/solid"
import { testRender } from "@opentui/solid"
import { expect, test } from "bun:test"
import { createSignal, onCleanup } from "solid-js"
import { TERMINAL_ESCAPE_COMMANDS } from "../src/component/terminal-pane"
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

test("matchesCommand lets active single-key terminal escape bindings pass through", async () => {
  const info: Info = {}
  const service: Interface = {
    get: async () => info,
    update: async (update) => {
      update(info)
      return info
    },
  }
  const calls: string[] = []
  const swallowed: string[] = []
  const [layerEnabled, setLayerEnabled] = createSignal(true)
  let config!: ReturnType<typeof useConfig>

  function Harness() {
    config = useConfig()
    const keymap = Keymap.use()
    const leader = Keymap.useLeaderActive()
    Keymap.createLayer(() => ({
      mode: "global",
      enabled: layerEnabled,
      commands: [
        { id: "terminal.toggle", run: () => void calls.push("terminal.toggle") },
        { id: "session.sidebar.toggle", run: () => void calls.push("session.sidebar.toggle") },
        { id: "diff.open", run: () => void calls.push("diff.open") },
      ],
    }))
    const off = keymap.intercept(
      "key",
      ({ event }) => {
        if (keymap.isLeader(event) || leader() || keymap.matchesCommand(event, TERMINAL_ESCAPE_COMMANDS)) return
        event.preventDefault()
        event.stopPropagation()
        swallowed.push(
          [event.ctrl && "ctrl", event.shift && "shift", event.super && "super", event.name].filter(Boolean).join("+"),
        )
      },
      { priority: 100 },
    )
    onCleanup(off)
    return <box />
  }

  const app = await testRender(
    () => (
      <ConfigProvider config={createTuiResolvedConfig()} service={service}>
        <Keymap.Provider>
          <Harness />
        </Keymap.Provider>
      </ConfigProvider>
    ),
    { width: 40, height: 5, kittyKeyboard: true },
  )
  try {
    app.mockInput.pressKey("`", { ctrl: true })
    app.mockInput.pressKey("b", { ctrl: true, shift: true })
    app.mockInput.pressKey("b", { super: true, shift: true })
    app.mockInput.pressKey("r", { ctrl: true, shift: true })
    app.mockInput.pressKey("r", { super: true, shift: true })
    // Leader sequence still escapes, while bare second stroke and unrelated Ctrl keys stay swallowed.
    app.mockInput.pressKey("t")
    app.mockInput.pressKey("c", { ctrl: true })
    app.mockInput.pressKey("r", { ctrl: true })
    app.mockInput.pressKey("x", { ctrl: true })
    app.mockInput.pressKey("t")

    expect(calls).toEqual([
      "terminal.toggle",
      "session.sidebar.toggle",
      "session.sidebar.toggle",
      "diff.open",
      "diff.open",
      "terminal.toggle",
    ])
    expect(swallowed).toEqual(["t", "ctrl+c", "ctrl+r"])

    // Disabled layers stop matching.
    setLayerEnabled(false)
    app.mockInput.pressKey("`", { ctrl: true })
    expect(swallowed.at(-1)).toBe("ctrl+`")
    setLayerEnabled(true)

    // User overrides replace the defaults.
    await config.update((draft) => {
      draft.keybinds = { "terminal.toggle": "f12" }
    })
    app.mockInput.pressKey("`", { ctrl: true })
    app.mockInput.pressKey("F12")
    expect(swallowed.at(-1)).toBe("ctrl+`")
    expect(calls.at(-1)).toBe("terminal.toggle")
  } finally {
    app.renderer.destroy()
  }
})
