import { expect, test } from "bun:test"
import { createAppFixture } from "./fixture/app"
import { directory, json } from "./fixture/tui-client"
import { waitForHighlightedFrame } from "./fixture/frame"

const session = {
  id: "ses_revert_order",
  title: "Revert order",
  projectID: "proj_test",
  location: { directory },
  cost: 0,
  tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
  time: { created: 0, updated: 0 },
}
const location = { directory, project: { id: "proj_test", directory, canonical: directory } }
const user = (id: string, text: string, created: number) => ({ type: "user", id, text, time: { created } })
const reply = (id: string, text: string, created: number) => ({
  type: "assistant",
  id,
  agent: "build",
  model: { providerID: "fixture", id: "fixture" },
  finish: "stop",
  time: { created, completed: created },
  content: [{ type: "text", text }],
})
// Newest first, as the server pages them. The queued prompt msg_3 keeps the ID it was admitted with, so it sorts
// before msg_4, the reply delivered ahead of it.
const messages = [
  reply("msg_5", "Queued answer", 5),
  user("msg_3", "queued prompt", 3),
  reply("msg_4", "First answer", 4),
  user("msg_1", "first prompt", 1),
]

test("a staged revert at a queued prompt keeps the replies delivered before it", async () => {
  await using app = await createAppFixture({
    width: 100,
    height: 30,
    config: { animations: false, tabs: { enabled: false } },
    args: { sessionID: session.id },
    fetch: async (url) => {
      if (url.pathname === "/api/session") return json({ data: [session], cursor: {} })
      if (url.pathname === "/api/session/active") return json({ data: {} })
      if (url.pathname === `/api/session/${session.id}`) return json({ data: session })
      if (url.pathname === `/api/session/${session.id}/inbox`) return json({ data: [] })
      if (url.pathname === `/api/session/${session.id}/permission`) return json({ data: [] })
      if (url.pathname === `/api/session/${session.id}/message`) return json({ data: messages, cursor: {} })
      if (url.pathname === "/api/agent")
        return json({ location, data: [{ id: "build", mode: "primary", hidden: false, permissions: [] }] })
      if (url.pathname === "/api/provider") return json({ location, data: [{ id: "fixture", name: "Fixture" }] })
      if (url.pathname === "/api/model")
        return json({ location, data: [{ id: "fixture", providerID: "fixture", name: "Fixture Model", variants: [] }] })
      return undefined
    },
  })
  await waitForHighlightedFrame(app, (frame) => frame.includes("queued prompt") && frame.includes("First answer"))

  app.events.emit({
    id: "evt_staged",
    created: 0,
    type: "session.revert.staged",
    durable: { aggregateID: session.id, seq: 1, version: 1 },
    location: { directory },
    data: { sessionID: session.id, revert: { messageID: "msg_3" } },
  })
  await app.waitForFrame((frame) => !frame.includes("queued prompt"))

  const frame = app.captureCharFrame()
  expect(frame).toContain("First answer")
  expect(frame).not.toContain("Queued answer")
}, 20000)
