import { expect, test } from "bun:test"
import { directory, json } from "./fixture/tui-client"
import { tmpdir } from "./fixture/fixture"
import { createAppFixture } from "./fixture/app"
import { waitForHighlightedFrame } from "./fixture/frame"
import { Locale } from "../src/util/locale"

// Times a couple of minutes in the past, so todayTimeOrDateTime renders a plain
// local time rather than a date.
const sentAt = Date.now() - 120_000
const completedAt = Date.now() - 60_000

async function render(transcript: boolean) {
  await using state = await tmpdir()
  const session = {
    id: "ses_timestamps",
    title: "Timestamp fixture",
    projectID: "project",
    location: { directory },
    agent: "build",
    model: { providerID: "fixture", id: "model" },
    cost: 0,
    tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
    time: { created: sentAt, updated: completedAt },
  }
  const setup = await createAppFixture({
    width: 100,
    height: 40,
    state: state.path,
    config: {
      animations: false,
      tabs: { mode: "off" },
      session: { sidebar: "hide", timestamps: transcript },
    },
    args: { sessionID: session.id },
    fetch: (url) => {
      if (url.pathname === `/api/session/${session.id}`) return json({ data: session })
      if (url.pathname === `/api/session/${session.id}/message`)
        return json({
          data: [
            {
              id: "msg_0003",
              type: "assistant",
              agent: session.agent,
              model: session.model,
              time: { created: sentAt + 10_000, streamed: completedAt - 10_000, completed: completedAt },
              finish: "stop",
              cost: 0,
              tokens: { ...session.tokens, output: 20 },
              content: [{ type: "text", text: "Answer text" }],
            },
            { id: "msg_0002", type: "user", text: "Question text", time: { created: sentAt } },
          ],
          cursor: {},
        })
      if (
        url.pathname === `/api/session/${session.id}/inbox` ||
        url.pathname === `/api/session/${session.id}/permission`
      )
        return json({ data: [] })
      return undefined
    },
  })
  try {
    await setup.ready
    // The assertions only read the captured frame, so the fixture is safe to
    // tear down before returning it.
    return await waitForHighlightedFrame(setup, (frame) =>
      frame.includes("Question text") && frame.includes("Answer text"),
    )
  } finally {
    await setup[Symbol.asyncDispose]()
  }
}

test("shows the sent time on user messages and the finish time on the assistant footer", async () => {
  const frame = await render(true)
  const sent = Locale.todayTimeOrDateTime(sentAt)
  const done = Locale.todayTimeOrDateTime(completedAt)
  expect(frame).toContain(sent)
  expect(frame.split("\n").some((line) => line.includes("done") && line.includes(done))).toBe(true)
})

test("hides timestamps unless session.timestamps is on", async () => {
  const frame = await render(false)
  expect(frame).not.toContain(Locale.todayTimeOrDateTime(sentAt))
  expect(frame).not.toContain("done ")
})
