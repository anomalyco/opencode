/** @jsxImportSource @opentui/solid */
import { InputRenderable } from "@opentui/core"
import { testRender } from "@opentui/solid"
import { expect, test } from "bun:test"
import { onMount } from "solid-js"
import { ConfigProvider, resolve, type Info, type Interface } from "../../../src/config"
import { CommandPaletteDialog } from "../../../src/component/command-palette"
import { ClientProvider } from "../../../src/context/client"
import { DataProvider, useData } from "../../../src/context/data"
import { Keymap } from "../../../src/context/keymap"
import { LocationProvider, useLocation } from "../../../src/context/location"
import { RouteProvider, useRoute } from "../../../src/context/route"
import { ThemeProvider } from "../../../src/context/theme"
import { DialogProvider, useDialog } from "../../../src/ui/dialog"
import { ToastProvider } from "../../../src/ui/toast"
import { createApi, createEventStream, createFetch, json } from "../../fixture/tui-client"
import { TestTuiContexts } from "../../fixture/tui-environment"
import { emptyThemeSource } from "../../fixture/fixture"
import { createTuiResolvedConfig } from "../../fixture/tui-runtime"

test("searches settings globally and opens the matching setting", async () => {
  let current: Info = { experimental: { "new-designs": false } }
  const service: Interface = {
    get: async () => current,
    update: async (update) => {
      const draft = structuredClone(current)
      update(draft)
      current = draft
      return current
    },
  }

  function Fixture() {
    const dialog = useDialog()
    Keymap.createLayer(() => ({
      mode: "global",
      commands: [
        {
          id: "session.new",
          title: "New session",
          group: "Session",
          palette: true,
          run() {},
        },
        {
          id: "model.list",
          title: "Switch model",
          group: "Agent",
          palette: true,
          run() {},
        },
      ],
    }))
    onMount(() => dialog.replace(() => <CommandPaletteDialog />))
    return null
  }

  const app = await testRender(
    () => (
      <TestTuiContexts>
        <ConfigProvider config={resolve(current, { terminalSuspend: true })} service={service}>
          <Keymap.Provider>
            <ThemeProvider mode="dark" source={emptyThemeSource}>
              <ToastProvider>
                <DialogProvider>
                  <Fixture />
                </DialogProvider>
              </ToastProvider>
            </ThemeProvider>
          </Keymap.Provider>
        </ConfigProvider>
      </TestTuiContexts>
    ),
    { width: 80, height: 24, kittyKeyboard: true },
  )
  app.renderer.start()

  try {
    await app.waitForFrame((frame) => frame.includes("New session"))
    expect(app.captureCharFrame()).not.toContain("Animations")
    await app.waitFor(() => app.renderer.currentFocusedEditor instanceof InputRenderable)

    app.mockInput.pressArrow("down")
    for (const key of "image preview") app.mockInput.pressKey(key)
    app.mockInput.pressEnter()
    await app.waitForFrame((frame) => frame.includes("Settings") && frame.includes("Image previews"))
    app.mockInput.pressEnter()
    await app.waitFor(() => current.prompt?.image_preview === true)
  } finally {
    app.renderer.destroy()
  }
})

test("lists and runs palette commands of a layer without a mode", async () => {
  let runs = 0

  function Fixture() {
    const dialog = useDialog()
    Keymap.createLayer(() => ({
      commands: [{ id: "fixture.report", title: "Fixture report", palette: true, bind: "f9", run: () => void runs++ }],
    }))
    onMount(() => dialog.replace(() => <CommandPaletteDialog />))
    return null
  }

  const app = await testRender(
    () => (
      <TestTuiContexts>
        <ConfigProvider config={createTuiResolvedConfig()}>
          <Keymap.Provider>
            <ThemeProvider mode="dark" source={emptyThemeSource}>
              <ToastProvider>
                <DialogProvider>
                  <Fixture />
                </DialogProvider>
              </ToastProvider>
            </ThemeProvider>
          </Keymap.Provider>
        </ConfigProvider>
      </TestTuiContexts>
    ),
    { width: 80, height: 24, kittyKeyboard: true },
  )
  app.renderer.start()

  try {
    await app.waitForFrame(
      (frame) => frame.includes("Fixture report") && app.renderer.currentFocusedEditor instanceof InputRenderable,
    )
    app.mockInput.pressKey("F9")
    await app.mockInput.typeText("fixture report")
    await app.waitForFrame((frame) => frame.includes("fixture report") && frame.includes("Fixture report"))
    expect(runs).toBe(0)

    app.mockInput.pressEnter()
    await app.waitForFrame((frame) => !frame.includes("Commands"))
    expect(runs).toBe(1)

    app.mockInput.pressKey("F9")
    await app.waitFor(() => runs === 2)
  } finally {
    app.renderer.destroy()
  }
})

test("navigates to a session looked up by its ID", async () => {
  const sessionID = "ses_dc99b02a4ffewLjRLvd2CpSsmr"
  const remote = { directory: "/tmp/opencode/remote", workspaceID: "ws_remote" }
  const events = createEventStream()
  const calls = createFetch((url) => {
    if (url.pathname !== `/api/session/${sessionID}`) return undefined
    return json({
      data: {
        id: sessionID,
        projectID: "proj_remote",
        cost: 0,
        tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
        time: { created: 1, updated: 2 },
        title: "Investigate palette routing",
        location: remote,
      },
    })
  }, events)

  let route!: ReturnType<typeof useRoute>
  let location!: ReturnType<typeof useLocation>

  function Fixture() {
    const dialog = useDialog()
    route = useRoute()
    location = useLocation()
    Keymap.createLayer(() => ({
      mode: "global",
      commands: [
        {
          id: "session.new",
          title: "New session",
          group: "Session",
          palette: true,
          run() {},
        },
      ],
    }))
    onMount(() => dialog.replace(() => <CommandPaletteDialog />))
    return null
  }

  const app = await testRender(
    () => (
      <TestTuiContexts>
        <ConfigProvider config={createTuiResolvedConfig()}>
          <Keymap.Provider>
            <ThemeProvider mode="dark" source={emptyThemeSource}>
              <ToastProvider>
                <RouteProvider>
                  <ClientProvider api={createApi(calls.fetch)}>
                    <DataProvider directory={process.cwd()}>
                      <LocationProvider>
                        <DialogProvider>
                          <Fixture />
                        </DialogProvider>
                      </LocationProvider>
                    </DataProvider>
                  </ClientProvider>
                </RouteProvider>
              </ToastProvider>
            </ThemeProvider>
          </Keymap.Provider>
        </ConfigProvider>
      </TestTuiContexts>
    ),
    { width: 80, height: 24, kittyKeyboard: true },
  )
  app.renderer.start()

  try {
    await app.waitForFrame((frame) => frame.includes("New session"))
    await app.waitFor(() => app.renderer.currentFocusedRenderable instanceof InputRenderable)

    await app.mockInput.typeText(sessionID)
    await app.waitForFrame((frame) => frame.includes("Investigate palette routing"))

    app.mockInput.pressEnter()
    await app.waitFor(() => route.data.type === "session")

    expect(route.data).toEqual({ type: "session", sessionID })
    expect(location.ref).toEqual(remote)
  } finally {
    app.renderer.destroy()
  }
})

test("navigates to a locally known session by its ID without refetching", async () => {
  const sessionID = "ses_dc99b02a4ffewLjRLvd2CpSsmr"
  const sessionLocation = { directory: "/tmp/opencode/local" }
  const events = createEventStream()
  let fetched = 0
  const calls = createFetch((url) => {
    if (url.pathname === `/api/session/${sessionID}`) {
      fetched++
    }
    return undefined
  }, events)

  let route!: ReturnType<typeof useRoute>
  let location!: ReturnType<typeof useLocation>

  function Fixture() {
    const dialog = useDialog()
    const data = useData()
    route = useRoute()
    location = useLocation()
    onMount(() => {
      data.session.remember({
        id: sessionID,
        projectID: "proj_local",
        cost: 0,
        tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
        time: { created: 1, updated: 2 },
        title: "Cached palette session",
        location: sessionLocation,
      })
      dialog.replace(() => <CommandPaletteDialog />)
    })
    return null
  }

  const app = await testRender(
    () => (
      <TestTuiContexts>
        <ConfigProvider config={createTuiResolvedConfig()}>
          <Keymap.Provider>
            <ThemeProvider mode="dark" source={emptyThemeSource}>
              <ToastProvider>
                <RouteProvider>
                  <ClientProvider api={createApi(calls.fetch)}>
                    <DataProvider directory={process.cwd()}>
                      <LocationProvider>
                        <DialogProvider>
                          <Fixture />
                        </DialogProvider>
                      </LocationProvider>
                    </DataProvider>
                  </ClientProvider>
                </RouteProvider>
              </ToastProvider>
            </ThemeProvider>
          </Keymap.Provider>
        </ConfigProvider>
      </TestTuiContexts>
    ),
    { width: 80, height: 24, kittyKeyboard: true },
  )
  app.renderer.start()

  try {
    await app.waitFor(() => app.renderer.currentFocusedRenderable instanceof InputRenderable)

    await app.mockInput.typeText(sessionID)
    await app.waitForFrame((frame) => frame.includes("Cached palette session"))

    app.mockInput.pressEnter()
    await app.waitFor(() => route.data.type === "session")

    expect(route.data).toEqual({ type: "session", sessionID })
    expect(location.ref).toEqual(sessionLocation)
    expect(fetched).toBe(0)
  } finally {
    app.renderer.destroy()
  }
})
