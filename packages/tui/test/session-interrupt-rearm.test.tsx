import { expect, test } from "bun:test"
import { createAppFixture } from "./fixture/app"
import { directory, json } from "./fixture/tui-client"
import { takeDraft } from "../src/component/prompt/draft-stash"
import { waitForHighlightedFrame } from "./fixture/frame"

const session = {
  id: "ses_interrupt_rearm",
  title: "Interrupt rearm",
  projectID: "proj_test",
  location: { directory },
  cost: 0,
  tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
  time: { created: 0, updated: 0 },
}
const ask = { type: "user", id: "msg_ask", text: "First prompt", time: { created: 1 } }

test("an escape armed during one run does not interrupt the next run", async () => {
  // Drafts are stashed per tab for the whole process, so an earlier test file would prefill the composer.
  for (const id of [undefined, session.id]) takeDraft(id)
  let interrupts = 0
  await using app = await createAppFixture({
    width: 100,
    height: 30,
    config: { animations: false, tabs: { enabled: false } },
    args: { sessionID: session.id },
    fetch: async (url, request) => {
      if (url.pathname === "/api/session") return json({ data: [session], cursor: {} })
      if (url.pathname === "/api/session/active") return json({ data: { [session.id]: { type: "running" } } })
      if (url.pathname === `/api/session/${session.id}`) return json({ data: session })
      if (url.pathname === `/api/session/${session.id}/inbox`) return json({ data: [] })
      if (url.pathname === `/api/session/${session.id}/permission`) return json({ data: [] })
      if (url.pathname === `/api/session/${session.id}/message`) return json({ data: [ask], cursor: {} })
      if (url.pathname === `/api/session/${session.id}/interrupt` && request.method === "POST") {
        interrupts++
        return json({ interrupted: false })
      }
    },
  })
  await waitForHighlightedFrame(app, (frame) => frame.includes(ask.text) && frame.includes("interrupt"))

  // One escape arms the interrupt, then the run ends on its own and the next one starts.
  app.mockInput.pressEscape()
  await app.waitForFrame((frame) => frame.includes("again to interrupt"))
  app.events.emit({
    id: "evt_1",
    created: 1,
    type: "session.execution.succeeded",
    durable: { aggregateID: session.id, seq: 1, version: 1 },
    data: { sessionID: session.id },
  })
  await app.waitForFrame((frame) => !frame.includes("again to interrupt"))
  app.events.emit({
    id: "evt_2",
    created: 2,
    type: "session.execution.started",
    durable: { aggregateID: session.id, seq: 2, version: 1 },
    data: { sessionID: session.id },
  })
  await app.waitForFrame((frame) => frame.includes("esc interrupt") || frame.includes("again to interrupt"))

  // The new run starts unarmed: one escape only arms it, and a second one interrupts.
  expect(app.captureCharFrame()).not.toContain("again to interrupt")
  app.mockInput.pressEscape()
  await app.waitForFrame((frame) => frame.includes("again to interrupt"))
  expect(interrupts).toBe(0)
  app.mockInput.pressEscape()
  await app.waitForFrame(() => interrupts === 1)
}, 30000)
