import { expect, spyOn, test } from "bun:test"
import type { SessionMessageInfo } from "@opencode/client"
import * as Open from "@opencode/util/open"
import { createAppFixture } from "./fixture/app"
import { directory, json } from "./fixture/tui-client"

const location = { directory, project: { id: "project", directory, canonical: directory } }
const session = {
  id: "ses_web_action",
  title: "Web action fixture",
  projectID: "project",
  location: { directory },
  agent: "build",
  model: { providerID: "demo", id: "model" },
  cost: 0,
  tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
  time: { created: 0, updated: 0 },
}
const messages = [
  { type: "user", id: "msg_u1", text: "First prompt", time: { created: 1 } },
  {
    type: "assistant",
    id: "msg_a1",
    agent: "build",
    model: { providerID: "demo", id: "model" },
    finish: "stop",
    time: { created: 2, completed: 3 },
    content: [{ type: "text", text: "First reply" }],
  },
] as SessionMessageInfo[]

function render() {
  return createAppFixture({
    width: 100,
    height: 40,
    args: { sessionID: session.id },
    config: { animations: false, tabs: { mode: "off" } },
    fetch: async (url, request) => {
      if (url.pathname === "/api/location") return json(location)
      if (url.pathname === "/api/session") return json({ data: [session], cursor: {} })
      if (url.pathname === `/api/session/${session.id}`) return json({ data: session })
      if (url.pathname === `/api/session/${session.id}/message`) return json({ data: messages.toReversed(), cursor: {} })
      if (url.pathname === `/api/session/${session.id}/inbox`) return json({ data: [] })
      if (url.pathname === "/api/agent")
        return json({ location, data: [{ id: "build", mode: "primary", hidden: false, permissions: [] }] })
      if (url.pathname === "/api/provider") return json({ location, data: [{ id: "demo", name: "Demo" }] })
      if (url.pathname === "/api/model")
        return json({ location, data: [{ id: "model", providerID: "demo", name: "Model", variants: [] }] })
      if (url.pathname === "/api/pair" && request.method === "POST")
        return json({ code: "PAIR123", expires_in: 300 })
      return undefined
    },
  })
}

test("the session-level web action opens the session with a pairing code", async () => {
  using openSpy = spyOn(Open, "openUrl").mockResolvedValue(undefined as never)
  await using app = await render()
  await app.ready
  await app.waitForFrame((frame) => frame.includes("Open in web") && frame.includes("First reply"))
  await app.waitForVisualIdle({ quietFrames: 3 })

  await app.mockInput.typeText("/web-interface")
  app.mockInput.pressEnter()
  await app.waitFor(() => openSpy.mock.calls.length === 1)
  expect(openSpy.mock.calls[0]?.[0]).toMatch(new RegExp(`^http://localhost:\\d+/\\?session=${session.id}#pair=PAIR123$`))

  const rows = app.captureCharFrame().split("\n")
  const y = rows.findIndex((row) => row.includes("Open in web"))
  expect(y).toBeGreaterThanOrEqual(0)
  await app.mockMouse.click(rows[y]!.indexOf("Open in web") + 2, y)
  await app.waitFor(() => openSpy.mock.calls.length === 2)
  expect(openSpy.mock.calls[1]?.[0]).toMatch(new RegExp(`^http://localhost:\\d+/\\?session=${session.id}#pair=PAIR123$`))
})
