import { expect, test } from "bun:test"
import { createAppFixture } from "./fixture/app"
import { tmpdir } from "./fixture/fixture"
import { directory, json } from "./fixture/tui-client"

test.each([
  { action: "click", width: 100 },
  { action: "click", width: 44 },
  { action: "command", width: 100 },
  { action: "keybind", width: 100 },
  { action: "error", width: 100 },
  { action: "stale", width: 100 },
  { action: "disabled", width: 100 },
  { action: "disabled", width: 44 },
])("retry now via $action at width $width targets the visible attempt", async ({ action, width }) => {
  await using state = await tmpdir()
  const session = {
    id: "ses_retry_now",
    projectID: "proj_test",
    location: { directory },
    title: "Retry now",
    cost: 0,
    tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
    time: { created: 1, updated: 1 },
  }
  const error = { type: "provider.transport", message: "Provider unavailable" }
  const requested = Promise.withResolvers<unknown>()
  const response = Promise.withResolvers<Response>()
  const bodies: unknown[] = []
  await using setup = await createAppFixture({
    width,
    state: state.path,
    args: { sessionID: session.id },
    config: {
      animations: false,
      tabs: { mode: "off" },
      terminal: { copy: "manual" },
      keybinds: { "session.retry": "f6" },
    },
    fetch: async (url, request) => {
      if (url.pathname === "/api/experimental/flag")
        return json({
          location: { directory, project: { id: "proj_test", directory, canonical: directory } },
          data: { retry_now: action !== "disabled" },
        })
      if (url.pathname === `/api/experimental/session/${session.id}/retry`) {
        const body: unknown = await request.json()
        bodies.push(body)
        requested.resolve(body)
        return (await response.promise).clone()
      }
      if (url.pathname === "/api/session") return json({ data: [session], cursor: {} })
      if (url.pathname === `/api/session/${session.id}`) return json({ data: session })
      if (url.pathname === `/api/session/${session.id}/message`)
        return json({
          data: [
            {
              id: "msg_retry_now",
              type: "assistant",
              agent: "build",
              model: { id: "model", providerID: "provider" },
              content: [],
              retry: { attempt: 2, at: Date.now() + 3_600_000, error },
              time: { created: 1 },
            },
          ],
          cursor: {},
        })
      if ([`/api/session/${session.id}/inbox`, `/api/session/${session.id}/permission`].includes(url.pathname))
        return json({ data: [] })
      return undefined
    },
  })

  try {
    await setup.ready
    if (action === "disabled") {
      await setup.waitForFrame((frame) => frame.includes("Retrying in"))
      expect(setup.captureCharFrame()).not.toContain("Retry now (/retry-now)")
      setup.mockInput.pressKey("F6")
      await setup.waitForFrame((frame) => frame.includes("Retrying in"))
      expect(bodies).toHaveLength(0)
      return
    }
    await setup.waitForFrame((frame) => frame.includes("Retry now (/retry-now)"))
    const click = async () => {
      const lines = setup.captureCharFrame().split("\n")
      const row = lines.findIndex((line) => line.includes("Retry now (/retry-now)"))
      await setup.mockMouse.click(lines[row].indexOf("Retry now") + 2, row)
    }
    if (action === "command") {
      await setup.mockInput.typeText("/retry-now")
      await setup.waitForFrame(() => setup.renderer.currentFocusedEditor?.plainText === "/retry-now")
      setup.mockInput.pressEnter()
    } else if (action === "keybind") setup.mockInput.pressKey("F6")
    else await click()
    expect(await requested.promise).toEqual({ assistantMessageID: "msg_retry_now", attempt: 2 })
    await click()
    setup.renderer.clearSelection()
    setup.mockInput.pressKey("F6")
    await setup.waitForFrame((frame) => frame.includes("Retry now (/retry-now)"))
    expect(bodies).toHaveLength(1)
    if (action === "error") {
      response.resolve(json({ type: "ServiceUnavailableError", message: "Retry service unavailable" }, { status: 503 }))
      await setup.waitForFrame((frame) => frame.includes("Failed to retry now"))
      setup.renderer.clearSelection()
      setup.mockInput.pressKey("F6")
      await setup.waitForFrame(() => bodies.length === 2)
    } else if (action === "stale") {
      response.resolve(json({ retried: false }))
      await setup.waitForFrame((frame) => frame.includes("This retry is no longer waiting"))
    } else response.resolve(json({ retried: true }))
  } finally {
    response.resolve(json({ retried: false }))
  }
})
