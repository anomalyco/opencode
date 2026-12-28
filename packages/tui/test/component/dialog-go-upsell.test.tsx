/** @jsxImportSource @opentui/solid */
import { describe, expect, spyOn, test } from "bun:test"
import * as Open from "@opencode/util/open"
import {
  DialogGoUpsellConnect,
  GO_UPSELL_URL,
  GO_URL,
  waitForGoUpsellConnect,
} from "../../src/component/dialog-go-upsell"
import { model, renderLocal } from "../fixture/local"
import { directory, json, type FetchHandler } from "../fixture/tui-client"
import { until } from "../fixture/turn"

const location = { directory, project: { id: "proj_test", directory, canonical: directory } }
const freeModel = { ...model("big-pickle"), providerID: "opencode", name: "Big Pickle" }
const goModel = { ...model("glm-5-go"), providerID: "opencode-go", name: "GLM-5 Go" }
const config = { animations: false, experimental: { "new-designs": true } }

function opencodeIntegration(options: { connected?: boolean; device?: boolean } = {}) {
  return json({
    location,
    data: [
      {
        id: "opencode",
        name: "OpenCode Console",
        methods: [
          ...(options.device === false ? [] : [{ id: "device", type: "oauth", label: "OpenCode Console account" }]),
          { type: "key", label: "API key (service account)" },
        ],
        connections: options.connected
          ? [{ type: "credential", method: "oauth", id: "cred_1", label: "Personal" }]
          : [],
      },
    ],
  })
}

async function waitForText(app: Awaited<ReturnType<typeof renderLocal>>, match: (frame: string) => boolean) {
  let frame = ""
  await until(async () => {
    await app.renderOnce()
    frame = app.captureCharFrame()
    return match(frame)
  })
  return frame
}

function signedInFetch(state: { go: boolean; order?: string[] }): FetchHandler {
  return (url) => {
    if (url.pathname === "/api/experimental/usage/limits") {
      state.order?.push("usage")
      return json({ location, data: null })
    }
    if (url.pathname === "/api/provider") {
      return json({
        location,
        data: [
          { id: "opencode", name: "OpenCode Zen" },
          ...(state.go ? [{ id: "opencode-go", integrationID: "opencode", name: "OpenCode Go" }] : []),
        ],
      })
    }
    if (url.pathname === "/api/model") {
      state.order?.push("model")
      return json({ location, data: state.go ? [goModel, freeModel] : [freeModel] })
    }
    if (url.pathname === "/api/integration") return opencodeIntegration({ connected: true })
    return undefined
  }
}

describe("component.dialog-go-upsell", () => {
  test("waits for Go when signed in, refreshes usage before models, and selects Go once active", async () => {
    using openSpy = spyOn(Open, "openUrl").mockResolvedValue(undefined as never)
    const state = { go: false, order: [] as string[] }
    let subscribed = 0
    await using app = await renderLocal({ config, fetch: signedInFetch(state) })

    state.order.length = 0
    app.dialog.replace(() => <DialogGoUpsellConnect pollIntervalMs={0} onSubscribed={() => subscribed++} />)
    const waiting = await waitForText(app, (frame) => frame.includes("Waiting for OpenCode Go"))
    expect(waiting).toContain(GO_URL)
    expect(waiting).not.toContain("utm_source")
    expect(waiting).toContain("check again r")
    expect(waiting).toContain("open link enter")
    expect(waiting).not.toContain("copy link")
    expect(waiting).not.toContain("browse models")
    expect(state.order.indexOf("usage")).toBeGreaterThanOrEqual(0)
    expect(state.order.indexOf("usage")).toBeLessThan(state.order.indexOf("model"))

    app.mockInput.pressKey("r")
    await waitForText(app, (frame) => frame.includes("No active Go subscription found yet"))

    app.mockInput.pressEnter()
    expect(openSpy).toHaveBeenCalledWith(GO_UPSELL_URL)

    state.go = true
    app.mockInput.pressKey("r")
    await until(() => subscribed === 1)
    expect(app.dialog.stack).toHaveLength(0)
    expect(app.local.model.current()).toMatchObject({ providerID: "opencode-go", modelID: "glm-5-go" })
    await waitForGoUpsellConnect()
  })

  test("schedules a background poll while waiting and clears its timer on close", async () => {
    const interval = 5_432
    using setSpy = spyOn(globalThis, "setTimeout")
    using clearSpy = spyOn(globalThis, "clearTimeout")
    await using app = await renderLocal({ config, fetch: signedInFetch({ go: false }) })

    app.dialog.replace(() => <DialogGoUpsellConnect pollIntervalMs={interval} onSubscribed={() => {}} />)
    await waitForText(app, (frame) => frame.includes("Waiting for OpenCode Go"))

    const index = setSpy.mock.calls.findIndex((call) => call[1] === interval)
    expect(index).toBeGreaterThanOrEqual(0)
    const handle = setSpy.mock.results[index]?.value

    app.dialog.clear()
    await app.renderOnce()
    expect(clearSpy).toHaveBeenCalledWith(handle)
    await waitForGoUpsellConnect()
  })

  test("shows an error state with retry when device method is missing or oauth.connect fails", async () => {
    let device = false
    let failConnect = true
    await using app = await renderLocal({
      config,
      models: [freeModel],
      fetch: (url, request) => {
        if (url.pathname === "/api/integration") return opencodeIntegration({ device })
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
      },
    })

    app.dialog.replace(() => <DialogGoUpsellConnect pollIntervalMs={0} onSubscribed={() => {}} />)
    const missing = await waitForText(app, (frame) => frame.includes("device sign-in is unavailable"))
    expect(missing).not.toContain("Starting authorization…")
    expect(missing).toContain("retry r")
    expect(missing).not.toContain("copy link")
    expect(missing).not.toContain("browse models")

    device = true
    app.mockInput.pressKey("r")
    const failed = await waitForText(app, (frame) => frame.includes("UnexpectedStatus: 503"))
    expect(failed).toContain("retry r")

    failConnect = false
    app.mockInput.pressKey("r")
    const auth = await waitForText(app, (frame) => frame.includes("RTRY-9999"))
    expect(auth).toContain("Step 1: Subscribe to OpenCode Go")
    expect(auth).toContain("Step 2: Connect your OpenCode account")
    expect(auth).toContain("copy code c")
    expect(auth).toContain("open link enter")
    expect(auth).not.toContain("copy link")

    app.dialog.clear()
    await app.renderOnce()
    await waitForGoUpsellConnect()
  })
})