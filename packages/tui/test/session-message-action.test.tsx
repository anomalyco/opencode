import { expect, test } from "bun:test"
import { InputRenderable } from "@opentui/core"
import type { SessionMessageInfo } from "@opencode/client"
import { createAppFixture } from "./fixture/app"
import { directory, json } from "./fixture/tui-client"

const session = {
  id: "ses_message_action",
  title: "Message action",
  projectID: "proj_test",
  location: { directory },
  cost: 0,
  tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
  time: { created: 0, updated: 0 },
}
const messages = [
  { type: "user", id: "msg_prompt", text: "Reword this prompt", time: { created: 1 } },
] as SessionMessageInfo[]

test("message_action revert selects Revert in Message Actions", async () => {
  const calls: string[] = []
  await using setup = await createAppFixture({
    width: 100,
    height: 30,
    config: { animations: false, tabs: { enabled: false }, session: { message_action: "revert" } },
    args: { sessionID: session.id },
    fetch: (url, request) => {
      if (url.pathname === "/api/session") return json({ data: [session], cursor: {} })
      if (url.pathname === `/api/session/${session.id}`) return json({ data: session })
      if (url.pathname === `/api/session/${session.id}/inbox`) return json({ data: [] })
      if (url.pathname === `/api/session/${session.id}/message`) return json({ data: messages, cursor: {} })
      if (url.pathname === `/api/session/${session.id}/revert/stage`) {
        calls.push(`${request.method} ${url.pathname}`)
        return json({ data: session })
      }
    },
  })
  await setup.ready
  await setup.waitForFrame((frame) => frame.includes("Reword this prompt"))
  await setup.waitForVisualIdle({ quietFrames: 3 })
  const lines = setup.captureCharFrame().split("\n")
  const row = lines.findIndex((line) => line.includes("Reword this prompt"))
  await setup.mockMouse.click(lines[row]!.indexOf("Reword this prompt") + 2, row)
  await setup.waitForFrame((frame) => frame.includes("Message Actions"))
  await setup.waitForFrame(() => setup.renderer.currentFocusedRenderable instanceof InputRenderable)
  setup.mockInput.pressEnter()
  await setup.waitForFrame(() => calls.length === 1)
  expect(calls).toEqual([`POST /api/session/${session.id}/revert/stage`])
}, 20000)
