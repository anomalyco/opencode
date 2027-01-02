import { expect, test } from "bun:test"
import { Locale } from "../src/util/locale"
import { stringWidth } from "../src/util/string-width"
import { createAppFixture } from "./fixture/app"
import { waitForHighlightedFrame } from "./fixture/frame"
import { directory, json } from "./fixture/tui-client"

const sent = new Date(2026, 10, 6, 21, 41, 7).getTime()
const model = "claude-opus-5-5-xhigh"

test("shows one clock for short actions, a range for long ones and toggles both off", async () => {
  const completed = sent + 124_000
  await using setup = await fixture({ width: 100, completed, tools: true })
  const clock = Locale.clock(sent)
  const initial = await waitForHighlightedFrame(
    setup,
    (frame) => frame.includes("Finished the checks") && frame.includes(`Glob "*.ts" (1 match) · ${clock}`),
  )
  expect(initial).toContain(`Sent · ${clock}`)
  expect(initial).toContain(`Thought: 250ms · ${clock}`)
  expect(initial).not.toContain(`${clock} → ${clock}`)
  expect(initial).toContain(`${Locale.time(sent)} → ${Locale.clock(completed)}`)
  expect(initial).toContain(
    `Build · anthropic/${model} · ${Locale.duration(completed - sent)} · ${Locale.clock(completed)}`,
  )

  const narrow = await resize(setup, 36)
  expect(narrow).toContain(`Glob "*.ts" (1 match)`)
  expect(narrow).not.toContain(`Glob "*.ts" (1 match) ·`)
  expect(narrow).toContain("Thought: 250ms")
  expect(narrow).toContain("printf hello")
  expect(narrow).toContain("checks.txt")
  expect(narrow).not.toContain("checks.txt ·")

  await resize(setup, 100)
  await setup.mockInput.typeText("/timestamps")
  await setup.waitForFrame((frame) => frame.includes("Hide timestamps"))
  await setup.mockInput.pressEnter()
  const toggled = await setup.waitForFrame((frame) => frame.includes("Finished the checks") && !frame.includes("Sent ·"))
  expect(toggled).not.toContain(Locale.time(sent))
  expect(toggled).not.toContain(Locale.time(completed))
  expect(setup.config().session?.timestamps).toBe(false)
})

test("fits the collapsed activity range after the summary", async () => {
  const completed = sent + 124_000
  await using setup = await fixture({ width: 100, completed, tools: true, grouped: true })
  const summary = "1 command, 1 edit, 1 thought, 1 tool"
  const frame = await waitForHighlightedFrame(setup, (frame) => frame.includes(`${summary} ·`))
  expect(frame).toContain(`${summary} · ${Locale.time(sent)} → ${Locale.clock(completed)}`)
  const narrow = await resize(setup, 48)
  expect(narrow).toContain(summary)
  expect(narrow).not.toContain(`${summary} ·`)
})

test("leaves the full model and throughput visible with timestamps off", async () => {
  await using setup = await fixture({ width: 44, completed: sent + 4000, timestamps: false, tps: true })
  const frame = await ready(setup)
  expect(frame.replace(/\s+/g, "")).toContain(`Build·anthropic/${model}·4.0s·40.0tok/s`)
  expect(frame).toContain("40.0 tok/s")
  expect(frame).not.toContain("Sent ·")
})

test("keeps the assistant footer on one line with long and wide model names", async () => {
  for (const id of [model, "中文模型名称长版本测试"]) {
    await using setup = await fixture({ width: 60, completed: sent + 4000, id })
    await ready(setup)
    for (const width of [60, 50, 44, 40]) {
      const frame = await resize(setup, width)
      const footer = frame.split("\n").find((line) => line.includes("Build ·"))
      expect(footer?.trimEnd(), frame).toEndWith("4.0s")
      if (width < 60) expect(footer).toContain("…")
    }
  }
})

test("drops the date before the time and keeps throughput on resize", async () => {
  const completed = sent + 4000
  const base = `Build · anthropic/${model} · 4.0s · 40.0 tok/s`
  const compact = `${base} · ${Locale.time(completed)}`
  const full = `${base} · ${Locale.clock(completed)}`
  await using setup = await fixture({ width: 100, completed, tps: true })
  await ready(setup)
  for (const expected of [full, compact, base, full]) {
    const frame = await resize(setup, stringWidth(expected) + 7)
    expect(frame.split("\n").find((line) => line.includes("Build ·"))?.trim(), frame).toBe(expected)
  }
})

type Setup = Awaited<ReturnType<typeof fixture>>

function ready(setup: Setup) {
  return waitForHighlightedFrame(setup, (frame) => frame.includes("Finished the checks") && frame.includes("Build ·"))
}

async function resize(setup: Setup, width: number) {
  setup.resize(width, 40)
  await setup.renderOnce()
  await setup.waitForVisualIdle()
  return ready(setup)
}

function fixture(input: {
  width: number
  completed: number
  id?: string
  timestamps?: boolean
  tps?: boolean
  tools?: boolean
  grouped?: boolean
}) {
  const started = input.tools ? sent : input.completed - 4000
  const session = {
    id: "ses_timestamps",
    title: "Timestamp fixture",
    projectID: "project",
    location: { directory },
    agent: "build",
    model: { providerID: "anthropic", id: input.id ?? model },
    cost: 0,
    tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
    time: { created: started, updated: input.completed },
  }
  const tools = [
    { type: "reasoning", text: "Plan the checks", time: { created: started, completed: started + 250 } },
    {
      type: "tool",
      id: "tool_glob",
      name: "glob",
      time: { created: started + 300, ran: started + 400, completed: started + 500 },
      state: {
        status: "completed",
        input: { pattern: "*.ts" },
        metadata: { count: 1 },
        content: [{ type: "text", text: "index.ts" }],
      },
    },
    {
      type: "tool",
      id: "tool_write",
      name: "write",
      time: { created: started + 500, completed: started + 600 },
      state: {
        status: "completed",
        input: { path: "reports/summary/checks.txt", content: "Ready" },
        metadata: {},
        content: [],
      },
    },
    {
      type: "tool",
      id: "tool_shell",
      name: "shell",
      time: { created: started + 600, ran: started + 700, completed: input.completed },
      state: {
        status: "completed",
        input: { command: "printf hello" },
        metadata: {},
        content: [{ type: "text", text: "hello" }],
      },
    },
  ]
  const message = {
    id: "msg_timestamps",
    type: "assistant",
    agent: session.agent,
    model: session.model,
    time: { created: started, firstToken: started + 500, streamed: started + 1000, completed: input.completed },
    finish: "stop",
    cost: 0,
    tokens: { ...session.tokens, output: 20 },
    content: [...(input.tools ? tools : []), { type: "text", text: "Finished the checks" }],
  }
  return createAppFixture({
    width: input.width,
    height: 40,
    config: {
      animations: false,
      tabs: { mode: "off" },
      session: {
        sidebar: "hide",
        scrollbar: false,
        tps: input.tps ?? false,
        timestamps: input.timestamps ?? true,
        thinking: "show",
        grouping: input.grouped ? "auto" : "none",
        verbosity: input.grouped ? "low" : "high",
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
      if (url.pathname === `/api/session/${session.id}/inbox` || url.pathname === `/api/session/${session.id}/permission`)
        return json({ data: [] })
      return undefined
    },
  })
}
