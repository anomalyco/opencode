import { expect, test } from "bun:test"
import { createTestRenderer } from "@opentui/core/testing"
import type { SessionMessageInfo } from "@opencode/client"
import { createAppFixture } from "./fixture/app"
import { directory, json } from "./fixture/tui-client"

const session = {
  id: "ses_background_hint",
  title: "Background hint",
  projectID: "proj_test",
  location: { directory },
  cost: 0,
  tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
  time: { created: 0, updated: 0 },
}
const messages = [
  {
    type: "assistant",
    id: "msg_running",
    agent: "build",
    model: { providerID: "fixture", id: "fixture" },
    time: { created: 1 },
    content: [
      {
        type: "tool",
        id: "call_shell",
        name: "shell",
        time: { created: 1, ran: 1 },
        state: { input: { command: "sleep 30" }, status: "running", metadata: {} },
      },
    ],
  },
  { type: "user", id: "msg_ask", text: "Run a long command", time: { created: 0 } },
] as SessionMessageInfo[]

test("primary click on the background hint dispatches session.background without firing on drag or right click", async () => {
  let backgrounds = 0
  // Production disables renderer autofocus (src/app.tsx); match it so transcript clicks keep prompt focus.
  const renderer = await createTestRenderer({
    width: 100,
    height: 30,
    kittyKeyboard: true,
    targetFps: 60,
    autoFocus: false,
  })
  await renderer.renderer.setupTerminal()
  await using setup = await createAppFixture({
    setup: renderer,
    config: { animations: false, tabs: { enabled: false } },
    args: { sessionID: session.id },
    fetch: (url, request) => {
      if (url.pathname === "/api/session") return json({ data: [session], cursor: {} })
      if (url.pathname === "/api/session/active") return json({ data: { [session.id]: { type: "running" } } })
      if (url.pathname === `/api/session/${session.id}`) return json({ data: session })
      if (url.pathname === `/api/session/${session.id}/inbox`) return json({ data: [] })
      if (url.pathname === `/api/session/${session.id}/permission`) return json({ data: [] })
      if (url.pathname === `/api/session/${session.id}/message`) return json({ data: messages, cursor: {} })
      if (url.pathname === `/api/session/${session.id}/background` && request.method === "POST") {
        backgrounds++
        return new Response(null, { status: 204 })
      }
    },
  })
  await setup.ready
  const frame = await setup.waitForFrame((text) => text.includes("to move running work to the background"))
  const rows = frame.split("\n")
  const y = rows.findIndex((line) => line.includes("to move running work to the background"))
  const start = rows[y]!.indexOf("Press")
  const shortcut = rows[y]!.indexOf("ctrl+b")
  const word = rows[y]!.indexOf("background")
  const end = word + "background".length

  setup.mockInput.pressKey("b", { ctrl: true })
  await setup.waitFor(() => backgrounds === 1)

  await setup.mockMouse.click(shortcut, y, 2)
  await setup.mockMouse.drag(start, y, shortcut + 4, y)
  await setup.mockMouse.click(end + 4, y)
  await setup.waitForVisualIdle({ quietFrames: 2 })
  expect(backgrounds).toBe(1)

  await setup.mockMouse.click(word + 2, y)
  await setup.waitFor(() => backgrounds === 2)

  await setup.mockMouse.click(shortcut, y)
  await setup.waitFor(() => backgrounds === 3)

  setup.resize(44, 30)
  await setup.renderOnce()
  const narrow = await setup.waitForFrame((text) => text.split("\n").some((line) => line.trim() === "the background"))
  const narrowRows = narrow.split("\n")
  const wrappedY = narrowRows.findIndex((line) => line.trim() === "the background")
  await setup.mockMouse.click(narrowRows[wrappedY]!.indexOf("background") + 5, wrappedY)
  await setup.waitFor(() => backgrounds === 4)

  setup.mockInput.pressKey("b", { ctrl: true })
  await setup.waitFor(() => backgrounds === 5)
})
