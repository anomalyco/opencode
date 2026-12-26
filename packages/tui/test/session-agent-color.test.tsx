import { expect, test } from "bun:test"
import { RGBA } from "@opentui/core"
import { SplitBorder } from "../src/ui/border"
import { createAppFixture } from "./fixture/app"
import { agent, model, session } from "./fixture/local"
import { directory, json } from "./fixture/tui-client"

test("preserves send-time agent colors and falls back to switch history", async () => {
  const sessionID = "ses_agent_colors"
  const location = { directory }
  const build = { ...agent("build"), color: "#44aaff" }
  const plan = { ...agent("plan"), color: "#ff8844" }
  const messages = [
    { type: "user", text: "First prompt", metadata: { agent: "build" } },
    { type: "agent-switched", agent: "build" },
    { type: "user", text: "Legacy prompt" },
    { type: "user", text: "Invalid metadata", metadata: { agent: 42 } },
    { type: "user", text: "Recorded prompt", metadata: { agent: "plan" } },
  ].map((message, i) => ({ ...message, id: `msg_${i}`, time: { created: i } }))
  const prompt = Promise.withResolvers<{ id: string; metadata?: unknown }>()
  await using app = await createAppFixture({
    width: 100,
    height: 40,
    args: { sessionID },
    fetch: async (url, request) => {
      if (url.pathname === "/api/agent") return json({ location, data: [build, plan] })
      if (url.pathname === "/api/model") return json({ location, data: [model("Demo Model")] })
      if (url.pathname === `/api/session/${sessionID}`) return json({ data: session(sessionID, undefined, "plan") })
      if (url.pathname === `/api/session/${sessionID}/message`) return json({ data: messages.toReversed(), cursor: {} })
      if (url.pathname === `/api/session/${sessionID}/inbox`) return json({ data: [] })
      if (url.pathname === `/api/session/${sessionID}/prompt`) {
        prompt.resolve(await request.json())
        return json({ data: {} })
      }
    },
  })
  await app.ready
  await app.waitForFrame((frame) => frame.includes("Recorded prompt") && frame.includes("Demo Model"))
  const expectBorder = (text: string, color: string) => {
    const line = app.captureSpans().lines.find((line) => line.spans.some((span) => span.text.includes(text)))
    const border = line?.spans.find((span) => span.text.includes(SplitBorder.customBorderChars.vertical))
    expect(border?.fg.equals(RGBA.fromHex(color))).toBe(true)
  }
  expectBorder("First prompt", build.color)
  expectBorder("Legacy prompt", build.color)
  expectBorder("Invalid metadata", build.color)
  expectBorder("Recorded prompt", plan.color)

  await app.mockInput.typeText("Follow-up")
  app.mockInput.pressEnter()
  const sent = await prompt.promise
  expect(sent.metadata).toMatchObject({ agent: "plan" })
  app.events.emit({
    id: "evt_delivered",
    created: Date.now(),
    type: "session.inbox.delivered",
    durable: { aggregateID: sessionID, seq: 1, version: 1 },
    location,
    data: { sessionID, inboxID: sent.id },
  })
  app.events.emit({
    id: "evt_switch",
    created: Date.now(),
    type: "session.agent.selected",
    durable: { aggregateID: sessionID, seq: 2, version: 1 },
    location,
    data: { sessionID, agent: "build" },
  })
  await app.waitForFrame((frame) => frame.includes("Switched agent from"))
  expectBorder("Follow-up", plan.color)
  expectBorder("Recorded prompt", plan.color)
})
