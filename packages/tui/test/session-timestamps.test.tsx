import { expect, test } from "bun:test"
import { Locale } from "../src/util/locale"
import { stringWidth } from "../src/util/string-width"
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

test("keeps the assistant footer on one line at narrow widths", async () => {
  await using state = await tmpdir()
  const completed = Date.now()
  await using setup = await createFooterFixture({ width: 60, state: state.path, completed })

  for (const width of [60, 50, 44, 40]) {
    setup.resize(width, 20)
    await setup.renderOnce()
    await setup.waitForVisualIdle()
    const frame = await waitForHighlightedFrame(
      setup,
      (frame) => frame.includes("Finished the checks") && frame.includes("Build"),
    )
    const lines = frame.split("\n")
    const index = lines.findIndex((line) => line.includes("4.0s"))
    expect(index, frame).toBeGreaterThanOrEqual(0)
    const footer = lines[index]
    const wrapped = lines[index + 1] ?? ""
    expect(footer, frame).toContain("Build")
    expect(footer).not.toContain(Locale.time(completed))
    expect(footer).not.toMatch(/ · \d{1,2}:\d{0,2}$/)
    expect(wrapped).not.toContain(Locale.time(completed))
    expect(stringWidth(footer.trimEnd())).toBeLessThanOrEqual(width)
    if (width < 60) expect(footer).toContain("…")
  }
})

test("drops the assistant footer date before the time as space narrows", async () => {
  await using state = await tmpdir()
  const completed = new Date()
  completed.setDate(completed.getDate() - 1)
  completed.setHours(21, 41, 7, 0)
  const base = "Build · anthropic/claude-opus-5-5-xhigh · 4.0s"
  const compact = `${base} · ${Locale.time(completed.getTime())}`
  const full = `${compact} · ${Locale.date(completed.getTime())}`
  const widthFor = (value: string) => stringWidth(value) + 7
  await using setup = await createFooterFixture({
    width: widthFor(full),
    state: state.path,
    completed: completed.getTime(),
  })

  const footer = async () => {
    const frame = await waitForHighlightedFrame(
      setup,
      (frame) => frame.includes("Finished the checks") && frame.includes("Build"),
    )
    return frame
      .split("\n")
      .find((line) => line.includes("Build"))
      ?.trim()
  }

  expect(await footer()).toBe(full)
  setup.resize(widthFor(compact), 20)
  await setup.renderOnce()
  await setup.waitForVisualIdle()
  expect(await footer()).toBe(compact)
  setup.resize(widthFor(base), 20)
  await setup.renderOnce()
  await setup.waitForVisualIdle()
  expect(await footer()).toBe(base)
})

async function createFooterFixture(input: { width: number; state: string; completed: number }) {
  const started = input.completed - 4_000
  const session = {
    id: "ses_timestamp_footer",
    title: "Timestamp footer fixture",
    projectID: "project",
    location: { directory },
    agent: "build",
    model: { providerID: "anthropic", id: "claude-opus-5-5-xhigh" },
    cost: 0,
    tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
    time: { created: started, updated: input.completed },
  }
  const message = {
    id: "msg_timestamp_footer",
    type: "assistant",
    agent: session.agent,
    model: session.model,
    time: { created: started, completed: input.completed },
    finish: "stop",
    cost: 0,
    tokens: { ...session.tokens, output: 20 },
    content: [{ type: "text", text: "Finished the checks" }],
  }
  return createAppFixture({
    width: input.width,
    height: 20,
    state: input.state,
    config: {
      animations: false,
      tabs: { mode: "off" },
      session: {
        sidebar: "hide",
        scrollbar: false,
        tps: false,
        timestamps: true,
        grouping: "none",
      },
    },
    args: { sessionID: session.id },
    fetch: (url) => {
      if (url.pathname === `/api/session/${session.id}`) return json({ data: session })
      if (url.pathname === `/api/session/${session.id}/message`)
        return json({
          data: [message, { id: "msg_user", type: "user", text: "Run the checks", time: { created: started } }],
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
}
