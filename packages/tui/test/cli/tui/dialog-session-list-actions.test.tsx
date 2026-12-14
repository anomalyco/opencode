/** @jsxImportSource @opentui/solid */
import { expect, test } from "bun:test"
import path from "path"
import { TextareaRenderable } from "@opentui/core"
import { testRender } from "@opentui/solid"
import { onMount } from "solid-js"
import { DialogSessionList } from "../../../src/component/dialog-session-list"
import { ConfigProvider } from "../../../src/config"
import { ArgsProvider } from "../../../src/context/args"
import { ClientProvider } from "../../../src/context/client"
import { DataProvider } from "../../../src/context/data"
import { Keymap } from "../../../src/context/keymap"
import { LocalProvider, useLocal } from "../../../src/context/local"
import { LocationProvider } from "../../../src/context/location"
import { PermissionProvider } from "../../../src/context/permission"
import { RouteProvider } from "../../../src/context/route"
import { TuiAppProvider } from "../../../src/context/runtime"
import { SessionTabsProvider } from "../../../src/context/session-tabs"
import { StorageProvider, useStorage } from "../../../src/context/storage"
import { ThemeProvider, useTheme } from "../../../src/context/theme"
import { DialogProvider, useDialog } from "../../../src/ui/dialog"
import { ToastProvider } from "../../../src/ui/toast"
import { createApi, createEventStream, createFetch, directory, json, type FetchHandler } from "../../fixture/tui-client"
import { emptyThemeSource, tmpdir } from "../../fixture/fixture"
import { TestTuiContexts } from "../../fixture/tui-environment"
import { createTuiResolvedConfig } from "../../fixture/tui-runtime"

function session(id: string, title: string, updated: number) {
  return {
    id,
    projectID: "proj_test",
    cost: 0,
    tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
    time: { created: updated, updated },
    title,
    location: { directory },
  }
}

async function renderSessionList(
  sessions: ReturnType<typeof session>[],
  handler?: FetchHandler,
  options: {
    current?: string
    running?: string[]
    newDesigns?: boolean
    pinned?: string[]
    scope?: "cwd" | "global"
  } = {},
) {
  const events = createEventStream()
  const calls = createFetch(async (url, request) => {
    const handled = await handler?.(url, request)
    if (handled) return handled
    if (url.pathname === "/api/session/active")
      return json({ data: Object.fromEntries((options.running ?? []).map((id) => [id, {}])) })
    const routed = sessions.find((session) => url.pathname === `/api/session/${session.id}`)
    if (routed && request.method === "GET") return json({ data: routed })
    if (url.pathname !== "/api/session") return undefined
    const parentID = url.searchParams.get("parentID")
    if (parentID && parentID !== "null") return json({ data: [], cursor: {} })
    return json({ data: sessions, cursor: {} })
  }, events)
  const temporary = await tmpdir()
  if (options.pinned)
    await Bun.write(path.join(temporary.path, "session.json"), JSON.stringify({ pinned: options.pinned }))
  let storage!: ReturnType<typeof useStorage>
  let local!: ReturnType<typeof useLocal>
  let theme!: ReturnType<typeof useTheme>

  function Probe() {
    const dialog = useDialog()
    storage = useStorage()
    local = useLocal()
    theme = useTheme()
    onMount(() => dialog.replace(() => <DialogSessionList />))
    return null
  }

  const app = await testRender(
    () => (
      <TestTuiContexts paths={{ state: temporary.path, home: temporary.path }}>
        <TuiAppProvider value={{ name: "test", version: "test", channel: "test" }}>
          <StorageProvider>
            <ArgsProvider>
              <ConfigProvider
                config={createTuiResolvedConfig({
                  tabs: { mode: "off", ...(options.scope ? { scope: options.scope } : {}) },
                  animations: false,
                  experimental: { "new-designs": options.newDesigns ?? false },
                })}
              >
                <Keymap.Provider>
                  <ToastProvider>
                    <RouteProvider
                      initialRoute={
                        options.current ? { type: "session", sessionID: options.current } : { type: "home" }
                      }
                    >
                      <ClientProvider api={createApi(calls.fetch)}>
                        <PermissionProvider>
                          <DataProvider directory={directory}>
                            <LocationProvider>
                              <SessionTabsProvider>
                                <ThemeProvider mode="dark" source={emptyThemeSource}>
                                  <LocalProvider>
                                    <DialogProvider>
                                      <Probe />
                                    </DialogProvider>
                                  </LocalProvider>
                                </ThemeProvider>
                              </SessionTabsProvider>
                            </LocationProvider>
                          </DataProvider>
                        </PermissionProvider>
                      </ClientProvider>
                    </RouteProvider>
                  </ToastProvider>
                </Keymap.Provider>
              </ConfigProvider>
            </ArgsProvider>
          </StorageProvider>
        </TuiAppProvider>
      </TestTuiContexts>
    ),
    { width: 100, height: 30, kittyKeyboard: true },
  )
  app.renderer.start()

  return {
    app,
    state: temporary.path,
    get local() {
      return local
    },
    get theme() {
      return theme
    },
    async [Symbol.asyncDispose]() {
      app.renderer.destroy()
      await storage.flush()
      await temporary[Symbol.asyncDispose]()
    },
  }
}

test("pin toggle keeps the cursor on the toggled session", async () => {
  const now = Date.now()
  await using setup = await renderSessionList(
    ["E", "D", "C", "B", "A"].map((name, index) => session(`ses_${name}`, `session-${name}`, now - index * 1000)),
  )
  await setup.app.waitForFrame((frame) => frame.includes("session-A"))

  for (const _ of [1, 2, 3]) setup.app.mockInput.pressArrow("down")
  setup.app.mockInput.pressKey("f", { ctrl: true })
  await setup.app.waitForFrame((frame) => frame.includes("Pinned"))
  expect(setup.local.session.pinned()).toEqual(["ses_B"])

  setup.app.mockInput.pressKey("f", { ctrl: true })
  await setup.app.waitForFrame((frame) => !frame.includes("Pinned"))
  expect(setup.local.session.pinned()).toEqual([])
  // Pins are saved in the background. Removing the state directory under a save fails its rename, and that rejection
  // lands in whichever test runs next, so wait for the last save to reach the disk.
  const file = path.join(setup.state, "session.json")
  const deadline = Date.now() + 10_000
  while (
    (await Bun.file(file)
      .text()
      .catch(() => "")) !== JSON.stringify({ pinned: [] })
  ) {
    if (Date.now() > deadline) throw new Error("the unpin was never saved")
    await Bun.sleep(10)
  }
})

test("all projects lists pins outside the loaded page with their quick-switch slot", async () => {
  const now = Date.now()
  // An old pin from another directory: the list query never returns it, only a lookup by ID does.
  const old = { ...session("ses_old", "pinned-elsewhere", now - 1e9), location: { directory: "/elsewhere" } }
  await using setup = await renderSessionList(
    [session("ses_new", "session-new", now)],
    async (url, request) =>
      url.pathname === "/api/session/ses_old" && request.method === "GET" ? json({ data: old }) : undefined,
    { pinned: ["ses_old"], scope: "global" },
  )
  const frame = await setup.app.waitForFrame((frame) => frame.includes("pinned-elsewhere"))
  expect(frame.indexOf("Pinned")).toBeLessThan(frame.indexOf("pinned-elsewhere"))
  expect(frame.indexOf("pinned-elsewhere")).toBeLessThan(frame.indexOf("session-new"))
  expect(setup.local.session.slots()).toEqual(["ses_old"])
})

test("current directory lists only its own pins, including ones outside the loaded page", async () => {
  const now = Date.now()
  const pin = (id: string, title: string, subpath: string) => ({
    ...session(id, title, now - 1e9),
    subpath,
    location: { directory: `/repo/${subpath}` },
  })
  const pins = [pin("ses_here", "pinned-here", "packages/tui"), pin("ses_there", "pinned-there", "packages/app")]
  await using setup = await renderSessionList(
    [session("ses_new", "session-new", now)],
    async (url, request) => {
      const found = pins.find((item) => url.pathname === `/api/session/${item.id}`)
      return found && request.method === "GET" ? json({ data: found }) : undefined
    },
    { pinned: ["ses_there", "ses_here"], scope: "cwd" },
  )
  await setup.app.waitForFrame((frame) => frame.includes("session-new"))
  // Both pins must be loaded, or hiding pinned-there would prove nothing.
  while (setup.local.session.slots().length < 2) await Bun.sleep(10)
  const frame = await setup.app.waitForFrame((frame) => frame.includes("pinned-here"))
  expect(frame.indexOf("Pinned")).toBeLessThan(frame.indexOf("pinned-here"))
  expect(frame).not.toContain("pinned-there")
  // Slots stay global: ctrl+a shows the other pin with its number.
  setup.app.mockInput.pressKey("a", { ctrl: true })
  await setup.app.waitForFrame((frame) => frame.includes("pinned-there") && frame.includes("pinned-here"))
})

test("rename after arming delete prefills the session title", async () => {
  const renamed = Promise.withResolvers<unknown>()
  await using setup = await renderSessionList(
    [session("ses_disposable", "Disposable session", Date.now())],
    async (url, request) => {
      if (url.pathname !== "/api/session/ses_disposable" || request.method === "GET") return undefined
      renamed.resolve(await request.json())
      return json(session("ses_disposable", "Disposable session", Date.now()))
    },
  )
  await setup.app.waitForFrame((frame) => frame.includes("Disposable session"))

  setup.app.mockInput.pressKey("d", { ctrl: true })
  await setup.app.waitForFrame((frame) => frame.includes("again to confirm"))
  setup.app.mockInput.pressKey("r", { ctrl: true })
  const frame = await setup.app.waitForFrame(
    (frame) =>
      frame.includes("Rename session") && setup.app.renderer.currentFocusedRenderable instanceof TextareaRenderable,
  )
  expect(frame).toContain("Disposable session")
  expect(frame).not.toContain("again to confirm")

  setup.app.mockInput.pressEnter()
  expect(await renamed.promise).toMatchObject({ title: "Disposable session" })
})

test("a running current session keeps the current marker color on its spinner", async () => {
  const now = Date.now()
  await using setup = await renderSessionList(
    ["C", "B", "A"].map((name, index) => session(`ses_${name}`, `session-${name}`, now - index * 1000)),
    undefined,
    { current: "ses_B", running: ["ses_A", "ses_B"], newDesigns: true },
  )
  await setup.app.waitForFrame((frame) => frame.split("\n").filter((line) => line.includes("⋯")).length === 2)
  // The cursor opens on the top row, so the current row is drawn unselected.
  await setup.app.waitForFrame((frame) =>
    frame.split("\n").some((line) => line.includes("┃") && line.includes("session-C")),
  )

  const spinner = (title: string) =>
    setup.app
      .captureSpans()
      .lines.find((line) => line.spans.some((span) => span.text.includes(title)))
      ?.spans.find((span) => span.text.includes("⋯"))
      ?.fg.toInts()
  const selected = setup.theme.surface("dialog").text.formfield.selected.toInts()
  expect(spinner("session-B")).toEqual(selected)
  expect(spinner("session-A")).not.toEqual(selected)
})
