import { expect, test } from "bun:test"
import { createAppFixture } from "./fixture/app"
import { directory, json } from "./fixture/tui-client"
import { takeDraft } from "../src/component/prompt/draft-stash"
import { waitForHighlightedFrame } from "./fixture/frame"

const session = {
  id: "ses_interrupt_arm",
  title: "Interrupt arm",
  projectID: "proj_test",
  location: { directory },
  cost: 0,
  tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
  time: { created: 0, updated: 0 },
}
const ask = { type: "user", id: "msg_ask", text: "Answer this prompt", time: { created: 1 } }

test("an interrupt armed in one run does not carry into the next run", async () => {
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
      if (request.method === "POST" && url.pathname === `/api/session/${session.id}/interrupt`) {
        interrupts++
        return json({ interrupted: true })
      }
    },
  })
  const emit = (id: string, type: "session.execution.started" | "session.execution.succeeded", seq: number) =>
    app.events.emit({
      id,
      created: seq,
      type,
      durable: { aggregateID: session.id, seq, version: 1 },
      location: { directory },
      data: { sessionID: session.id },
    })

  await waitForHighlightedFrame(app, (frame) => frame.includes(ask.text) && frame.includes("interrupt"))
  app.mockInput.pressEscape()
  await app.waitForFrame((frame) => frame.includes("again to interrupt"))

  // The run ends on its own, then a new run starts well inside the five second window.
  emit("evt_run_succeeded", "session.execution.succeeded", 1)
  await app.waitForFrame((frame) => !frame.includes("interrupt"))
  emit("evt_run_started", "session.execution.started", 2)
  const frame = await app.waitForFrame((frame) => frame.includes("interrupt"))
  expect(frame).not.toContain("again to interrupt")

  // The new run's first Esc arms instead of interrupting.
  app.mockInput.pressEscape()
  await app.waitForFrame((frame) => frame.includes("again to interrupt"))
  expect(interrupts).toBe(0)
}, 20000)
