/** @jsxImportSource @opentui/solid */
import { describe, expect, spyOn, test } from "bun:test"
import { testRender } from "@opentui/solid"
import * as Open from "@opencode/util/open"
import path from "node:path"
import { ConfigProvider } from "../../src/config"
import { ArgsProvider } from "../../src/context/args"
import { ClientProvider } from "../../src/context/client"
import { DataProvider, useData } from "../../src/context/data"
import { Keymap } from "../../src/context/keymap"
import { LocalProvider, useLocal } from "../../src/context/local"
import { LocationProvider } from "../../src/context/location"
import { PermissionProvider } from "../../src/context/permission"
import { RouteProvider } from "../../src/context/route"
import { ThemeProvider } from "../../src/context/theme"
import { DialogProvider, useDialog } from "../../src/ui/dialog"
import { Toast, ToastProvider, useToast } from "../../src/ui/toast"
import {
  DialogGoUpsell,
  DialogGoUpsellConnect,
  GO_UPSELL_URL,
  GO_URL,
  waitForGoUpsellConnect,
} from "../../src/component/dialog-go-upsell"
import { tmpdir } from "../fixture/fixture"
import { createApi, createEventStream, createFetch, directory, json, type FetchHandler } from "../fixture/tui-client"
import { TestTuiContexts } from "../fixture/tui-environment"
import { createTuiResolvedConfig } from "../fixture/tui-runtime"
import { until } from "../fixture/turn"

const location = { directory, project: { id: "proj_test", directory, canonical: directory } }

const freeModel = {
  id: "big-pickle",
  modelID: "big-pickle",
  providerID: "opencode",
  name: "Big Pickle",
  status: "active",
  enabled: true,
  cost: [{ input: 0, output: 0, cache: { read: 0, write: 0 } }],
  capabilities: { input: ["text"], output: ["text"], tools: true },
  limit: { context: 200_000, output: 8_192 },
  variants: [],
  time: { released: 1 },
}

const goModel = {
  id: "glm-5-go",
  modelID: "glm-5-go",
  providerID: "opencode-go",
  name: "GLM-5 Go",
  status: "active",
  enabled: true,
  cost: [{ input: 1, output: 2, cache: { read: 0, write: 0 } }],
  capabilities: { input: ["text"], output: ["text"], tools: true },
  limit: { context: 200_000, output: 8_192 },
  variants: [],
  time: { released: 2 },
}

async function renderUpsell(fetch: FetchHandler, options?: { width?: number; height?: number }) {
  const root = await tmpdir()
  const state = path.join(root.path, "state")
  const home = path.join(root.path, "home")
  await Bun.write(path.join(state, "model.json"), "{}")
  const copied: string[] = []
  const events = createEventStream()
  const calls = createFetch(fetch, events)
  let dialog!: ReturnType<typeof useDialog>
  let data!: ReturnType<typeof useData>
  let local!: ReturnType<typeof useLocal>
  let toast!: ReturnType<typeof useToast>

  function Probe() {
    dialog = useDialog()
    data = useData()
    local = useLocal()
    toast = useToast()
    return <Toast />
  }

  const setup = await testRender(
    () => (
      <TestTuiContexts
        paths={{ state, home }}
        clipboard={{
          read: async () => undefined,
          write: async (text) => {
            copied.push(text)
          },
        }}
      >
        <ArgsProvider>
          <ConfigProvider config={createTuiResolvedConfig({ animations: false, experimental: { "new-designs": true } })}>
            <Keymap.Provider>
              <ThemeProvider mode="dark" source={{ discover: async () => ({}) }}>
                <ToastProvider>
                  <RouteProvider initialRoute={{ type: "home" }}>
                    <ClientProvider api={createApi(calls.fetch)}>
                      <DataProvider directory={directory}>
                        <LocationProvider>
                          <PermissionProvider>
                            <LocalProvider>
                              <DialogProvider>
                                <Probe />
                              </DialogProvider>
                            </LocalProvider>
                          </PermissionProvider>
                        </LocationProvider>
                      </DataProvider>
                    </ClientProvider>
                  </RouteProvider>
                </ToastProvider>
              </ThemeProvider>
            </Keymap.Provider>
          </ConfigProvider>
        </ArgsProvider>
      </TestTuiContexts>
    ),
    { width: options?.width ?? 100, height: options?.height ?? 30, kittyKeyboard: true },
  )
  await until(() => local !== undefined && local.model.ready)
  await data.location.sync()
  const render = async () => {
    await setup.renderOnce()
    return setup.captureCharFrame()
  }
  const waitForText = async (predicate: (frame: string) => boolean) => {
    const deadline = Date.now() + 3_000
    let frame = await render()
    while (!predicate(frame)) {
      if (Date.now() > deadline) throw new Error(`Timed out waiting for frame:\n${frame}`)
      await Bun.sleep(10)
      frame = await render()
    }
    return frame
  }
  return {
    ...setup,
    copied,
    dialog,
    data,
    local,
    toast,
    render,
    waitForText,
    async [Symbol.asyncDispose]() {
      dialog.clear()
      setup.renderer.destroy()
      await waitForGoUpsellConnect()
      await root[Symbol.asyncDispose]()
    },
  }
}

describe("component.dialog-go-upsell", () => {
  test("waits for Go subscription when already signed in, checks again with usage refresh, and selects Go once active", async () => {
    using openSpy = spyOn(Open, "openUrl").mockResolvedValue(undefined as never)
    let goEntitled = false
    let subscribed = 0
    const order: string[] = []
    await using app = await renderUpsell((url) => {
      if (url.pathname === "/api/experimental/usage/limits") {
        order.push("usage")
        return json({ location, data: null })
      }
      if (url.pathname === "/api/provider") {
        return json({
          location,
          data: [
            { id: "opencode", name: "OpenCode Zen" },
            ...(goEntitled ? [{ id: "opencode-go", integrationID: "opencode", name: "OpenCode Go" }] : []),
          ],
        })
      }
      if (url.pathname === "/api/model") {
        order.push("model")
        return json({ location, data: goEntitled ? [goModel, freeModel] : [freeModel] })
      }
      if (url.pathname === "/api/integration") {
        return json({
          location,
          data: [
            {
              id: "opencode",
              name: "OpenCode Console",
              methods: [{ id: "device", type: "oauth", label: "OpenCode Console account" }],
              connections: [{ type: "credential", method: "oauth", id: "cred_1", label: "Personal" }],
            },
          ],
        })
      }
      return undefined
    })

    order.length = 0
    app.dialog.replace(() => <DialogGoUpsellConnect pollIntervalMs={0} onSubscribed={() => subscribed++} />)
    const waiting = await app.waitForText(
      (frame) => frame.includes("Waiting for OpenCode Go") && frame.includes("Finish subscribing to OpenCode Go"),
    )
    expect(waiting).toContain(GO_URL)
    expect(waiting).not.toContain("utm_source")
    expect(waiting).toContain("check again")
    expect(waiting).toContain("open link")
    expect(waiting).toContain("browse models")
    expect(order.indexOf("usage")).toBeGreaterThanOrEqual(0)
    expect(order.indexOf("usage")).toBeLessThan(order.indexOf("model"))
    expect(subscribed).toBe(0)

    // Manual check while still unsubscribed keeps the dialog open and shows feedback.
    app.mockInput.pressKey("r")
    await app.waitForText((frame) => frame.includes("No active Go subscription found yet"))

    // o re-opens the tagged URL; u copies the clean URL.
    app.mockInput.pressKey("o")
    expect(openSpy).toHaveBeenCalledWith(GO_UPSELL_URL)
    app.mockInput.pressKey("u")
    await until(() => app.copied.length === 1)
    expect(app.copied).toEqual([GO_URL])

    // Once checkout completes, pressing enter selects the Go model and calls onSubscribed.
    goEntitled = true
    app.mockInput.pressEnter()
    await until(() => subscribed === 1)
    expect(app.dialog.stack).toHaveLength(0)
    expect(app.local.model.current()).toMatchObject({ providerID: "opencode-go", modelID: "glm-5-go" })
  })

  test("polls in the background while waiting and stops polling on close", async () => {
    let goEntitled = false
    let usageCalls = 0
    let subscribed = 0
    await using app = await renderUpsell((url) => {
      if (url.pathname === "/api/experimental/usage/limits") {
        usageCalls += 1
        return json({ location, data: null })
      }
      if (url.pathname === "/api/provider") {
        return json({
          location,
          data: [
            { id: "opencode", name: "OpenCode Zen" },
            ...(goEntitled ? [{ id: "opencode-go", integrationID: "opencode", name: "OpenCode Go" }] : []),
          ],
        })
      }
      if (url.pathname === "/api/model") {
        return json({ location, data: goEntitled ? [goModel, freeModel] : [freeModel] })
      }
      if (url.pathname === "/api/integration") {
        return json({
          location,
          data: [
            {
              id: "opencode",
              name: "OpenCode Console",
              methods: [{ id: "device", type: "oauth", label: "OpenCode Console account" }],
              connections: [{ type: "credential", method: "oauth", id: "cred_1", label: "Personal" }],
            },
          ],
        })
      }
      return undefined
    })

    app.dialog.replace(() => <DialogGoUpsellConnect pollIntervalMs={25} onSubscribed={() => subscribed++} />)
    await app.waitForText((frame) => frame.includes("Waiting for OpenCode Go"))
    goEntitled = true
    await until(() => subscribed === 1)
    expect(app.dialog.stack).toHaveLength(0)

    const countAfterClose = usageCalls
    await Bun.sleep(60)
    expect(usageCalls).toBe(countAfterClose)
  })

  test("labels signed-out steps, separates copy code and copy link, and warns when openUrl fails", async () => {
    const authUrl = "https://opencode.ai/console/device?user_code=GOGO-1234"
    using openSpy = spyOn(Open, "openUrl").mockRejectedValue(new Error("no browser"))
    await using app = await renderUpsell((url, request) => {
      if (url.pathname === "/api/model") return json({ location, data: [freeModel] })
      if (url.pathname === "/api/integration") {
        return json({
          location,
          data: [
            {
              id: "opencode",
              name: "OpenCode Console",
              methods: [{ id: "device", type: "oauth", label: "OpenCode Console account" }],
              connections: [],
            },
          ],
        })
      }
      if (url.pathname === "/api/integration/opencode/connect/oauth" && request.method === "POST") {
        return json({
          location,
          data: {
            attemptID: "attempt_1",
            mode: "auto",
            url: authUrl,
            instructions: "Enter code: GOGO-1234",
          },
        })
      }
      if (url.pathname === "/api/integration/opencode/connect/oauth/attempt_1") {
        if (request.method === "DELETE") return new Response(null, { status: 204 })
        return json({ location, data: { status: "pending" } })
      }
      return undefined
    })

    app.dialog.replace(() => <DialogGoUpsell onSubscribe={() => {}} onDontShowAgain={() => {}} />)
    const upsell = await app.waitForText((frame) => frame.includes("Free limit reached"))
    expect(upsell).toContain(GO_URL)
    expect(upsell).not.toContain("utm_source")

    app.mockInput.pressEnter()
    expect(openSpy).toHaveBeenCalledWith(GO_UPSELL_URL)
    await until(() => app.toast.currentToast?.variant === "warning")
    expect(app.toast.currentToast?.message).toContain("Could not open the browser")

    const auth = await app.waitForText((frame) => frame.includes("GOGO-1234"))
    expect(auth).toContain("Step 1: Subscribe to OpenCode Go")
    expect(auth).toContain("Step 2: Connect your OpenCode account")
    expect(auth).toContain("copy code")
    expect(auth).toContain("copy link")

    app.mockInput.pressKey("c")
    await until(() => app.copied.length === 1)
    expect(app.copied[0]).toBe("GOGO-1234")

    app.mockInput.pressKey("u")
    await until(() => app.copied.length === 2)
    expect(app.copied[1]).toBe(authUrl)

    app.mockInput.pressKey("o")
    expect(openSpy).toHaveBeenLastCalledWith(authUrl)
  })

  test("shows an error state with retry when device method is missing or oauth.connect fails", async () => {
    let hasDevice = false
    let failConnect = true
    await using app = await renderUpsell((url, request) => {
      if (url.pathname === "/api/model") return json({ location, data: [freeModel] })
      if (url.pathname === "/api/integration") {
        return json({
          location,
          data: [
            {
              id: "opencode",
              name: "OpenCode Console",
              methods: [
                ...(hasDevice ? [{ id: "device", type: "oauth", label: "OpenCode Console account" }] : []),
                { type: "key", label: "API key (service account)" },
              ],
              connections: [],
            },
          ],
        })
      }
      if (url.pathname === "/api/integration/opencode/connect/oauth" && request.method === "POST") {
        if (failConnect) return json({ message: "Service unavailable" }, { status: 503 })
        return json({
          location,
          data: {
            attemptID: "attempt_retry",
            mode: "auto",
            url: "https://opencode.ai/console/device?user_code=RTRY-9999",
            instructions: "Enter code: RTRY-9999",
          },
        })
      }
      if (url.pathname === "/api/integration/opencode/connect/oauth/attempt_retry") {
        if (request.method === "DELETE") return new Response(null, { status: 204 })
        return json({ location, data: { status: "pending" } })
      }
      return undefined
    })

    app.dialog.replace(() => <DialogGoUpsellConnect pollIntervalMs={0} onSubscribed={() => {}} />)
    const missing = await app.waitForText((frame) => frame.includes("device sign-in is unavailable"))
    expect(missing).not.toContain("Starting authorization…")
    expect(missing).toContain("retry")

    // Retry once the device method exists, but oauth.connect fails -> error state, not hang or silent close.
    hasDevice = true
    app.mockInput.pressEnter()
    const failed = await app.waitForText((frame) => frame.includes("UnexpectedStatus: 503"))
    expect(failed).toContain("retry")

    // Retry again once oauth.connect succeeds -> device auth screen.
    failConnect = false
    app.mockInput.pressKey("r")
    await app.waitForText((frame) => frame.includes("RTRY-9999"))
  })
})