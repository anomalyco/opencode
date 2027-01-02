import { expect, test } from "bun:test"
import { type Renderable, ScrollBoxRenderable } from "@opentui/core"
import { createAppFixture } from "./fixture/app"
import { directory, json } from "./fixture/tui-client"

const sessionID = "ses_follow_output"
const location = { directory, project: { id: "project", directory, canonical: directory } }
const history = Array.from({ length: 60 }, (_, index) => ({
  id: `message-${index}`,
  type: "user",
  text: `History message ${String(index).padStart(4, "0")}`,
  time: { created: index },
}))
const streamed = Array.from({ length: 40 }, (_, index) => `Streamed line ${String(index).padStart(2, "0")}`).join("\n")

function durable(seq: number) {
  return { aggregateID: sessionID, seq, version: 1 as const }
}

function findScroll(root: Renderable): ScrollBoxRenderable | undefined {
  return root instanceof ScrollBoxRenderable && root.getRenderable("message-59")
    ? root
    : root
        .getChildren()
        .map(findScroll)
        .find(Boolean)
}

test.each([
  { follow: undefined, follows: true },
  { follow: "auto" as const, follows: true },
  { follow: "stay" as const, follows: false },
])("streaming output with session.follow $follow", async ({ follow, follows }) => {
  await using app = await createAppFixture({
    width: 100,
    height: 30,
    args: { sessionID },
    config: { animations: false, tabs: { mode: "off" }, session: { follow } },
    fetch: async (url) => {
      if (url.pathname === `/api/session/${sessionID}`)
        return json({
          data: {
            id: sessionID,
            projectID: "project",
            title: "Follow fixture",
            agent: "build",
            model: { providerID: "demo", id: "model" },
            location: { directory },
            cost: 0,
            tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
            time: { created: 0, updated: 0 },
          },
        })
      if (url.pathname === `/api/session/${sessionID}/message`) return json({ data: history.toReversed(), cursor: {} })
      if (url.pathname === `/api/session/${sessionID}/inbox`) return json({ data: [] })
      if (url.pathname === "/api/agent")
        return json({ location, data: [{ id: "build", mode: "primary", hidden: false, permissions: [] }] })
      if (url.pathname === "/api/provider") return json({ location, data: [{ id: "demo", name: "Demo" }] })
      if (url.pathname === "/api/model")
        return json({ location, data: [{ id: "model", providerID: "demo", name: "Demo Model", variants: [] }] })
      if (url.pathname === `/api/session/${sessionID}/model` || url.pathname === `/api/session/${sessionID}/agent`)
        return new Response(null, { status: 204 })
      return undefined
    },
  })
  await app.ready
  await app.waitForFrame((frame) => frame.includes("History message 0059") && frame.includes("Demo Model"))
  const scroll = findScroll(app.renderer.root)
  if (!scroll) throw new Error("Session scrollbox not found")
  await app.waitForVisualIdle({ quietFrames: 3 })
  const before = scroll.scrollTop
  const beforeHeight = scroll.scrollHeight
  expect(before).toBe(Math.max(0, beforeHeight - scroll.viewport.height))

  app.events.emit({
    id: "evt_step_started",
    created: 100,
    type: "session.step.started",
    durable: durable(1),
    data: {
      started: 100,
      sessionID,
      assistantMessageID: "message-stream",
      agent: "build",
      model: { id: "model", providerID: "demo" },
    },
  })
  app.events.emit({
    id: "evt_text_started",
    created: 101,
    type: "session.text.started",
    durable: durable(2),
    data: { sessionID, assistantMessageID: "message-stream", ordinal: 0 },
  })
  app.events.emit({
    id: "evt_text_delta",
    created: 102,
    type: "session.text.delta",
    data: { sessionID, assistantMessageID: "message-stream", ordinal: 0, delta: streamed },
  })
  await app.waitForVisualIdle({ quietFrames: 3 })
  const bottom = Math.max(0, scroll.scrollHeight - scroll.viewport.height)
  expect(bottom).toBeGreaterThan(before)
  if (follows) {
    expect(scroll.scrollTop).toBe(bottom)
    expect(app.captureCharFrame()).not.toContain("Jump to latest")
    return
  }
  expect(scroll.scrollTop).toBe(before)
  expect(app.captureCharFrame()).toContain("Jump to latest")
})
