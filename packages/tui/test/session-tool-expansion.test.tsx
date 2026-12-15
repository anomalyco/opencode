import { expect, test } from "bun:test"
import { SystemClock, TextRenderable, type Renderable } from "@opentui/core"
import { createTestRenderer, ManualClock } from "@opentui/core/testing"
import type { SessionMessageAssistantTool, SessionMessageInfo, ShellInfo } from "@opencode/client"
import { createAppFixture } from "./fixture/app"
import { directory, json } from "./fixture/tui-client"
import { waitForHighlightedFrame } from "./fixture/frame"
import { turn, until } from "./fixture/turn"

const session = {
  id: "ses_tool_expansion",
  title: "Tool expansion",
  projectID: "proj_test",
  location: { directory },
  cost: 0,
  tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
  time: { created: 0, updated: 0 },
}

function messages(tools: SessionMessageAssistantTool[]): SessionMessageInfo[] {
  return [
    { type: "user", id: "user-1", text: "Show the tools", time: { created: 0 } },
    {
      type: "assistant",
      id: "assistant-1",
      agent: "build",
      model: { providerID: "fixture", id: "fixture" },
      finish: "stop",
      time: { created: 1, completed: 3 },
      content: [...tools, { type: "text", text: "Finished the tools" }],
    },
  ]
}

function tool(
  id: string,
  name: string,
  input: Exclude<SessionMessageAssistantTool["state"]["input"], string>,
  output: string,
  metadata = {},
) {
  return {
    type: "tool",
    id,
    name,
    time: { created: 1, completed: 2 },
    state: { input, status: "completed", content: [{ type: "text", text: output }], metadata },
  } satisfies SessionMessageAssistantTool
}

function sessionResponse(url: URL, content: SessionMessageInfo[]) {
  if (url.pathname === "/api/session") return json({ data: [session], cursor: {} })
  if (url.pathname === `/api/session/${session.id}`) return json({ data: session })
  if (url.pathname === `/api/session/${session.id}/message`) return json({ data: content.toReversed(), cursor: {} })
  if (url.pathname === `/api/session/${session.id}/inbox`) return json({ data: [] })
}

test.each([
  { width: 96, grouping: "auto" as const },
  { width: 48, grouping: "none" as const },
])("always opens tool results at low verbosity and retains manual collapse (%o)", async ({ width, grouping }) => {
  const content = messages([
    tool("read-1", "read", { path: "example.txt" }, "READ_RESULT"),
    tool("shell-short", "shell", { command: "short-command" }, "SHORT_STDOUT"),
    tool("mcp-1", "mcp.echo", { text: "hello" }, "MCP_RESULT"),
    tool("mcp-empty", "mcp.empty", {}, width === 96 ? "" : " \r\n"),
    {
      ...tool("mcp-error", "mcp.fail", {}, ""),
      state: { status: "error", input: {}, error: { type: "tool.execution", message: "MCP_FAILURE" } },
    },
    tool("execute-1", "execute", { code: "await tools.echo()" }, "EXECUTE_RESULT", {
      toolCalls: [{ tool: "mcp.child", status: "completed", input: { text: "nested" }, output: "CHILD_RESULT" }],
    }),
  ])
  await using setup = await createAppFixture({
    width,
    height: 64,
    config: {
      animations: false,
      tabs: { enabled: false },
      session: { tool_expansion: "always", verbosity: "low", grouping },
    },
    args: { sessionID: session.id },
    fetch: (url) => sessionResponse(url, content),
  })
  await setup.ready
  await waitForHighlightedFrame(setup, (frame) => frame.includes("READ_RESULT") && frame.includes("CHILD_RESULT"))
  expect(setup.captureCharFrame()).toContain("MCP_RESULT")
  expect(setup.captureCharFrame()).toContain("EXECUTE_RESULT")
  expect(setup.captureCharFrame()).toContain("SHORT_STDOUT")
  expect(setup.captureCharFrame()).toContain("(empty output)")
  expect(texts(setup.renderer.root).filter((text) => text.includes("MCP_FAILURE"))).toHaveLength(1)

  const click = async (label: string) => {
    const row = setup
      .captureCharFrame()
      .split("\n")
      .findIndex((line) => line.includes(label))
    expect(row).toBeGreaterThanOrEqual(0)
    setup.renderer.clearSelection()
    await setup.mockMouse.click(12, row)
  }
  await click("mcp.echo")
  await setup.waitForFrame((frame) => !frame.includes("MCP_RESULT"))
  await click("mcp.child")
  await setup.waitForFrame((frame) => !frame.includes("CHILD_RESULT"))
  await click("mcp.empty")
  await setup.waitForFrame((frame) => !frame.includes("(empty output)"))
  await click("mcp.fail")
  await setup.waitForFrame((frame) => !frame.includes("MCP_FAILURE"))
  await click("short-command")
  await setup.waitForFrame((frame) => !frame.includes("SHORT_STDOUT"))

  // Collapsing the containing activity unmounts its tools, as transcript windowing does.
  await click("1 command, 1 read, 4 tools")
  await setup.waitForFrame((frame) => !frame.includes("READ_RESULT"))
  await click("1 command, 1 read, 4 tools")
  await setup.waitForFrame((frame) => frame.includes("READ_RESULT"))
  expect(setup.captureCharFrame()).not.toContain("MCP_RESULT")
  expect(setup.captureCharFrame()).not.toContain("CHILD_RESULT")
  expect(setup.captureCharFrame()).not.toContain("(empty output)")
  expect(setup.captureCharFrame()).not.toContain("MCP_FAILURE")
  expect(setup.captureCharFrame()).not.toContain("SHORT_STDOUT")
  await click("mcp.echo")
  await setup.waitForFrame((frame) => frame.includes("MCP_RESULT"))
  await click("short-command")
  await setup.waitForFrame((frame) => frame.includes("SHORT_STDOUT"))
})

test("always drains a finished background shell on its first mount", async () => {
  const content = messages([
    tool("shell-1", "shell", { command: "render-frames", timeout: 30000 }, "", {
      shellID: "sh_finished",
      status: "running",
    }),
  ])
  const cursors: number[] = []
  await using setup = await createAppFixture({
    width: 96,
    height: 40,
    config: { animations: false, tabs: { enabled: false }, session: { tool_expansion: "always", verbosity: "low" } },
    args: { sessionID: session.id },
    fetch: (url) => {
      if (url.pathname === "/api/shell/sh_finished/output") {
        const cursor = Number(url.searchParams.get("cursor"))
        cursors.push(cursor)
        return json({
          data: { output: cursor === 0 ? "STDOUT\nSTDERR\n" : "", cursor: 14, size: 14, truncated: false },
        })
      }
      return sessionResponse(url, content)
    },
  })
  await setup.ready
  await until(() => texts(setup.renderer.root).some((text) => text.includes("STDERR")))
  await setup.renderOnce()
  expect(setup.captureCharFrame()).toContain("STDOUT")
  expect(setup.captureCharFrame()).toContain("STDERR")
  expect(setup.captureCharFrame()).toContain("timeout: 30000")
  expect(cursors).toEqual([0])
})

test("folding a background shell pauses polling and reopening resumes its cursor", async () => {
  const clock = new ManualClock()
  const system = new SystemClock()
  const renderer = await createTestRenderer({
    width: 96,
    height: 40,
    kittyKeyboard: true,
    // App startup awaits terminal negotiation; drive only the repeating polls manually.
    clock: {
      now: () => system.now(),
      setTimeout: (fn, delay) => system.setTimeout(fn, delay),
      clearTimeout: (timer) => system.clearTimeout(timer),
      setInterval: (fn, delay) => clock.setInterval(fn, delay),
      clearInterval: (timer) => clock.clearInterval(timer),
    },
  })
  await renderer.renderer.setupTerminal()
  const shell: ShellInfo = {
    id: "sh_running",
    command: "render-frames",
    cwd: directory,
    shell: "/bin/sh",
    file: "capture.out",
    status: "running",
    metadata: { sessionID: session.id },
    time: { started: 0 },
  }
  const content = messages([
    tool("shell-1", "shell", { command: shell.command, timeout: 30000 }, "", {
      shellID: shell.id,
      status: "running",
    }),
  ])
  const state = { output: "FIRST\n" }
  const cursors: number[] = []
  await using setup = await createAppFixture({
    setup: renderer,
    config: { animations: false, tabs: { enabled: false }, session: { tool_expansion: "always", verbosity: "low" } },
    args: { sessionID: session.id },
    fetch: (url) => {
      if (url.pathname === "/api/shell") return json({ location: { directory }, data: [shell] })
      if (url.pathname === `/api/shell/${shell.id}/output`) {
        const cursor = Number(url.searchParams.get("cursor"))
        cursors.push(cursor)
        return json({
          data: {
            output: state.output.slice(cursor),
            cursor: state.output.length,
            size: state.output.length,
            truncated: false,
          },
        })
      }
      return sessionResponse(url, content)
    },
  })
  await setup.ready
  setup.renderer.pause()
  await until(() => texts(setup.renderer.root).includes("FIRST"))
  await setup.renderOnce()
  const row = setup
    .captureCharFrame()
    .split("\n")
    .findIndex((line) => line.includes(shell.command))
  expect(row).toBeGreaterThanOrEqual(0)
  state.output += "SECOND\n"
  clock.advance(1_000)
  await until(() => texts(setup.renderer.root).includes("FIRST\nSECOND"))
  await setup.renderOnce()
  expect(cursors.at(-1)).toBe(6)

  setup.renderer.clearSelection()
  await setup.mockMouse.click(12, row)
  await setup.renderOnce()
  expect(texts(setup.renderer.root)).not.toContain("FIRST\nSECOND")
  const reads = cursors.length
  state.output += "THIRD\n"
  clock.advance(3_000)
  await turn()
  expect(cursors).toHaveLength(reads)

  setup.renderer.clearSelection()
  await setup.mockMouse.click(12, row)
  await until(() => texts(setup.renderer.root).includes("FIRST\nSECOND\nTHIRD"))
  await setup.renderOnce()
  expect(cursors.at(-1)).toBe(13)
  expect(setup.captureCharFrame()).toContain("timeout: 30000")
  setup.renderer.destroy()
  const stopped = cursors.length
  clock.advance(3_000)
  await turn()
  expect(cursors).toHaveLength(stopped)
})

function texts(node: Renderable): string[] {
  return [
    ...(node instanceof TextRenderable ? [node.plainText] : []),
    ...node.getChildren().flatMap((child) => texts(child as Renderable)),
  ]
}
