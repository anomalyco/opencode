import { expect, test } from "bun:test"
import { Locale } from "../src/util/locale"
import { createAppFixture } from "./fixture/app"
import { waitForHighlightedFrame } from "./fixture/frame"
import { tmpdir } from "./fixture/fixture"
import { directory, json } from "./fixture/tui-client"

test("shows send and execution timestamps and toggles them off", async () => {
  await using state = await tmpdir()
  const sent = new Date(2026, 10, 6, 21, 41, 7).getTime()
  const started = sent + 1_000
  const globEnded = started + 500
  const shellStarted = globEnded + 200
  const completed = shellStarted + 2_500
  const session = {
    id: "ses_timestamps",
    title: "Timestamp fixture",
    projectID: "project",
    location: { directory },
    agent: "build",
    model: { providerID: "fixture", id: "model" },
    cost: 0,
    tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
    time: { created: sent, updated: completed },
  }
  const message = {
    id: "msg_timestamps",
    type: "assistant",
    agent: session.agent,
    model: session.model,
    time: { created: started, completed },
    finish: "stop",
    cost: 0,
    tokens: { ...session.tokens, output: 20 },
    content: [
      { type: "reasoning", text: "Plan the checks", time: { created: started, completed: started + 250 } },
      {
        type: "tool",
        id: "tool_glob",
        name: "glob",
        time: { created: started + 300, ran: started + 400, completed: globEnded },
        state: {
          status: "completed",
          input: { pattern: "*.ts" },
          metadata: { count: 1 },
          content: [{ type: "text", text: "index.ts" }],
        },
      },
      {
        type: "tool",
        id: "tool_shell",
        name: "shell",
        time: { created: shellStarted - 100, ran: shellStarted, completed },
        state: {
          status: "completed",
          input: { command: "printf hello" },
          metadata: {},
          content: [{ type: "text", text: "hello" }],
        },
      },
      { type: "text", text: "Finished the checks" },
    ],
  }
  await using setup = await createAppFixture({
    width: 100,
    height: 40,
    state: state.path,
    config: {
      animations: false,
      tabs: { mode: "off" },
      session: {
        sidebar: "hide",
        tps: false,
        timestamps: true,
        thinking: "show",
        grouping: "none",
        verbosity: "high",
      },
    },
    args: { sessionID: session.id },
    fetch: (url) => {
      if (url.pathname === `/api/session/${session.id}`) return json({ data: session })
      if (url.pathname === `/api/session/${session.id}/message`)
        return json({
          data: [message, { id: "msg_user", type: "user", text: "Run the checks", time: { created: sent } }],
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

  const initial = await waitForHighlightedFrame(
    setup,
    (frame) => frame.includes("Finished the checks") && frame.includes(`Sent · ${Locale.clock(sent)}`),
  )
  expect(initial).toContain(`Sent · ${Locale.clock(sent)}`)
  expect(initial).toContain(`${Locale.clock(started)} → ${Locale.clock(started + 250)}`)
  expect(initial).toContain(`${Locale.clock(started + 400)} → ${Locale.clock(globEnded)}`)
  expect(initial).toContain(`${Locale.clock(shellStarted)} → ${Locale.clock(completed)}`)
  expect(initial).toContain(Locale.clock(completed))

  await setup.mockInput.typeText("/timestamps")
  await setup.waitForFrame((frame) => frame.includes("Hide timestamps"))
  await setup.mockInput.pressEnter()
  const toggled = await setup.waitForFrame(
    (frame) =>
      !frame.includes(`Sent · ${Locale.clock(sent)}`) &&
      !frame.includes(`${Locale.clock(shellStarted)} → ${Locale.clock(completed)}`),
  )
  expect(toggled).toContain("Finished")
  expect(setup.config().session?.timestamps).toBe(false)
})
