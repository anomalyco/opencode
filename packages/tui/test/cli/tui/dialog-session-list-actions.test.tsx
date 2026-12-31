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
  options: { current?: string; running?: string[]; newDesigns?: boolean; pinned?: string[] } = {},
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
                  tabs: { mode: "off" },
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
    events,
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

test("restores a pin outside the current directory with its shortcut and rename title", async () => {
  const now = Date.now()
  const old = { ...session("ses_old", "Old pin", now), location: { directory: "/elsewhere" } }
  const archived = session("ses_archived", "Archived pin", now)
  const pins = [{ ...archived, time: { ...archived.time, archived: now } }, old]
  await using setup = await renderSessionList(
    [],
    async (url, request) => {
      const pin = pins.find((item) => url.pathname === `/api/session/${item.id}`)
      return pin && request.method === "GET" ? json({ data: pin }) : undefined
    },
    { pinned: ["ses_archived", "ses_old"] },
  )
  const frame = await setup.app.waitForFrame((frame) => frame.includes("Old pin"))
  expect(frame).toMatch(/Pinned\s+1\s+Old pin/)
  expect(frame).not.toContain("Archived pin")

  setup.app.mockInput.pressKey("r", { ctrl: true })
  const rename = await setup.app.waitForFrame(
    (frame) =>
      frame.includes("Rename session") && setup.app.renderer.currentFocusedRenderable instanceof TextareaRenderable,
  )
  expect(rename).toContain("Old pin")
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

function sessionNotFound(sessionID: string) {
  return new Response(
    JSON.stringify({ _tag: "SessionNotFoundError", sessionID, message: `Session not found: ${sessionID}` }),
    { status: 404, headers: { "content-type": "application/json" } },
  )
}

test("drops a listed session deleted by another client", async () => {
  await using setup = await renderSessionList([
    session("ses_gone", "Gone session", Date.now()),
    session("ses_kept", "Kept session", Date.now()),
  ])
  await setup.app.waitForFrame((frame) => frame.includes("Gone session"))

  setup.events.emit({
    id: "evt_deleted",
    created: 0,
    type: "session.deleted",
    durable: { aggregateID: "ses_gone", seq: 1, version: 2 },
    data: { sessionID: "ses_gone" },
  })
  expect(await setup.app.waitForFrame((frame) => !frame.includes("Gone session"))).toContain("Kept session")
})

test("deleting a session that is already gone drops its row", async () => {
  await using setup = await renderSessionList(
    [session("ses_gone", "Gone session", Date.now()), session("ses_kept", "Kept session", Date.now())],
    (url, request) =>
      url.pathname === "/api/session/ses_gone" && request.method === "DELETE" ? sessionNotFound("ses_gone") : undefined,
  )
  await setup.app.waitForFrame((frame) => frame.includes("Gone session"))

  setup.app.mockInput.pressKey("d", { ctrl: true })
  await setup.app.waitForFrame((frame) => frame.includes("again to confirm"))
  setup.app.mockInput.pressKey("d", { ctrl: true })
  const frame = await setup.app.waitForFrame(
    (frame) => !frame.includes("Gone session") && !frame.includes("again to confirm"),
  )
  expect(frame).toContain("Kept session")
  expect(frame).not.toContain("Failed to delete session")
})

test("drops a pinned session deleted while disconnected", async () => {
  const deleted = { current: false }
  const pin = session("ses_pin", "Gone pin", Date.now())
  await using setup = await renderSessionList(
    [],
    (url, request) => {
      if (url.pathname !== "/api/session/ses_pin" || request.method !== "GET") return undefined
      return deleted.current ? sessionNotFound("ses_pin") : json({ data: pin })
    },
    { pinned: ["ses_pin"] },
  )
  await setup.app.waitForFrame((frame) => frame.includes("Gone pin"))

  deleted.current = true
  setup.events.disconnect()
  // The client waits its 1s reconnect delay before it reads the pin again.
  const deadline = Date.now() + 10_000
  while (setup.app.captureCharFrame().includes("Gone pin")) {
    if (Date.now() > deadline) throw new Error("the deleted pin stayed listed")
    await Bun.sleep(10)
  }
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
