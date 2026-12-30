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

function signedInFetch(state: { go: boolean; listed?: boolean; order?: string[] }): FetchHandler {
  const meter = { limited: false, percent: 3, resetsAt: Date.now() + 60_000 }
  return (url) => {
    if (url.pathname === "/api/experimental/usage/limits") {
      state.order?.push("usage")
      if (!state.go) return json({ location, data: null })
      return json({
        location,
        data: {
          workspace: { id: "wrk_1", name: "Personal", usageURL: "https://example.test/usage" },
          budgets: [],
          go: { rolling: meter, weekly: meter, monthly: meter },
        },
      })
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
      return json({ location, data: state.go && state.listed !== false ? [goModel, freeModel] : [freeModel] })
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

  test("offers the model picker without resending when a manual check finds Go active but no Go model", async () => {
    using openSpy = spyOn(Open, "openUrl").mockResolvedValue(undefined as never)
    const state = { go: false, listed: false }
    let subscribed = 0
    await using app = await renderLocal({ config, fetch: signedInFetch(state) })
    app.dialog.replace(() => <DialogGoUpsellConnect pollIntervalMs={0} onSubscribed={() => subscribed++} />)
    await waitForText(app, (frame) => frame.includes("Finish subscribing"))

    state.go = true
    app.mockInput.pressKey("r")
    await waitForGoUpsellConnect()
    await app.renderOnce()
    const frame = app.captureCharFrame()
    expect(frame).toContain("OpenCode Go is active")
    expect(frame).toContain("No Go model")
    expect(frame).toContain("check again r")
    expect(frame).toContain("browse models enter")
    expect(frame).not.toContain("No active Go subscription")
    expect(frame).not.toContain(GO_URL)

    app.mockInput.pressEnter()
    await app.renderOnce()
    expect(app.captureCharFrame()).toContain("Big Pickle")
    state.listed = true
    app.data.location.model.invalidate(location)
    await app.data.location.model.sync(location)
    expect(openSpy).not.toHaveBeenCalled()
    expect(subscribed).toBe(0)
  })

  test("keeps polling after Go activates and resends only once a Go model is available", async () => {
    const state = { go: true, listed: false }
    await using app = await renderLocal({ config, fetch: signedInFetch(state) })
    const sent: ReturnType<typeof app.local.model.current>[] = []
    app.dialog.replace(() => (
      <DialogGoUpsellConnect pollIntervalMs={10} onSubscribed={() => sent.push(app.local.model.current())} />
    ))
    await waitForText(app, (frame) => frame.includes("check again r"))
    expect(sent).toHaveLength(0)

    state.listed = true
    await until(() => sent.length > 0)
    await waitForGoUpsellConnect()
    expect(sent).toEqual([{ providerID: "opencode-go", modelID: "glm-5-go" }])
    expect(app.dialog.stack).toHaveLength(0)
  })

  test("backs off polling, pauses after 10 minutes, restarts on r, and clears its timer on close", async () => {
    let now = 1_700_000_000_000
    using _now = spyOn(Date, "now").mockImplementation(() => now)
    using setSpy = spyOn(globalThis, "setTimeout")
    using clearSpy = spyOn(globalThis, "clearTimeout")
    await using app = await renderLocal({ config, fetch: signedInFetch({ go: false }) })

    const findPoll = (delay: number, from = 0) => {
      const index = setSpy.mock.calls.findIndex((call, i) => i >= from && call[1] === delay)
      expect(index).toBeGreaterThanOrEqual(0)
      const fn = setSpy.mock.calls[index]![0]
      if (typeof fn !== "function") throw new Error("Expected poll callback")
      return { index, fn, handle: setSpy.mock.results[index]?.value }
    }

    app.dialog.replace(() => <DialogGoUpsellConnect onSubscribed={() => {}} />)
    await waitForText(app, (frame) => frame.includes("Waiting for OpenCode Go"))
    const fast = findPoll(5_000)

    now += 2 * 60_000
    fast.fn()
    await waitForGoUpsellConnect()
    const slow = findPoll(15_000, fast.index + 1)

    now += 8 * 60_000
    const beforePause = setSpy.mock.calls.length
    slow.fn()
    await waitForGoUpsellConnect()
    await waitForText(app, (frame) => frame.includes("Automatic checks paused. Press r to check again."))
    expect(setSpy.mock.calls.slice(beforePause).some((call) => call[1] === 5_000 || call[1] === 15_000)).toBe(false)

    const beforeManual = setSpy.mock.calls.length
    app.mockInput.pressKey("r")
    await waitForText(app, (frame) => frame.includes("No active Go subscription found yet"))
    const restarted = findPoll(5_000, beforeManual)

    app.dialog.clear()
    await app.renderOnce()
    expect(clearSpy).toHaveBeenCalledWith(restarted.handle)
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
    expect(auth).not.toContain("Step 1:")
    expect(auth).not.toContain("Step 2:")
    expect(auth).toContain("copy code c")
    expect(auth).toContain("open link enter")
    expect(auth).not.toContain("copy link")

    app.dialog.clear()
    await app.renderOnce()
    await waitForGoUpsellConnect()
  })
})
