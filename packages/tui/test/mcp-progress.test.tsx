import { expect, test } from "bun:test"
import { createAppFixture } from "./fixture/app"
import { directory, json } from "./fixture/tui-client"

test("shows progress on direct and nested MCP rows through background handoff", async () => {
  const session = {
    id: "ses_progress",
    title: "MCP progress",
    projectID: "proj_test",
    location: { directory },
    cost: 0,
    tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
    time: { created: 1, updated: 1 },
  }
  const tool = (id: string, name: string, metadata: Record<string, unknown>) => ({
    type: "tool",
    id,
    name,
    state: { status: "running", input: {}, metadata },
    time: { created: 2, ran: 2 },
  })
  const call = (mcpProgress: { progress: number; message: string; total?: number }) => ({
    tool: "fixture.index",
    status: "running",
    input: { path: "docs" },
    metadata: { mcpProgress },
  })
  const assistant = {
    id: "msg_progress",
    type: "assistant",
    agent: "build",
    model: { providerID: "demo", id: "demo-model" },
    time: { created: 2 },
    content: [
      tool("call_direct", "fixture_sync", { mcpProgress: { progress: 1, total: 4, message: "Syncing" } }),
      tool("call_execute", "execute", { toolCalls: [call({ progress: 2, message: "Indexing" })] }),
    ],
  }
  await using app = await createAppFixture({
    width: 70,
    height: 24,
    args: { sessionID: session.id },
    config: { animations: false, session: { verbosity: "high" } },
    fetch: (url) => {
      if (url.pathname === "/api/session") return json({ data: [session], cursor: {} })
      if (url.pathname === `/api/session/${session.id}`) return json({ data: session })
      if (url.pathname === `/api/session/${session.id}/message`) return json({ data: [assistant], cursor: {} })
      if (url.pathname === `/api/session/${session.id}/inbox`) return json({ data: [] })
    },
  })
  const foreground = await app.waitForFrame((frame) => frame.includes("1/4 Syncing") && frame.includes("2 Indexing"))
  expect(foreground).toMatch(/fixture_sync[^\n]*\n\s*━━━─────────  1\/4 Syncing/)
  expect(foreground).toMatch(/fixture\.index[^\n]*\n\s*2 Indexing/)
  app.resize(44, 24)

  app.events.emit({
    id: "evt_background",
    created: 3,
    type: "session.tool.success",
    durable: { aggregateID: session.id, seq: 1, version: 2 },
    data: {
      sessionID: session.id,
      assistantMessageID: assistant.id,
      id: "call_execute",
      metadata: { jobID: "cm_progress" },
      content: [{ type: "text", text: "The script moved to the background." }],
      executed: false,
    },
  })
  const job = { kind: "codemode", id: "cm_progress", sessionID: session.id, time: { started: 3 } } as const
  app.events.emit({
    id: "evt_job_progress",
    created: 4,
    type: "experimental.job.updated",
    data: {
      info: { ...job, status: "running", progress: { toolCalls: [call({ progress: 3, total: 6, message: "Finishing" })] } },
    },
  })
  const background = await app.waitForFrame((frame) => frame.includes("3/6 Finishing"))
  expect(background).toMatch(/fixture\.index[^\n]*\n\s*━━━━━━──────  3\/6 Finishing/)
  expect(background).not.toContain("2 Indexing")
  app.events.emit({
    id: "evt_direct_interrupted",
    created: 5,
    type: "session.tool.failed",
    durable: { aggregateID: session.id, seq: 2, version: 2 },
    data: {
      sessionID: session.id,
      assistantMessageID: assistant.id,
      id: "call_direct",
      error: { type: "aborted", message: "Interrupted" },
      executed: false,
    },
  })
  app.events.emit({
    id: "evt_direct_late",
    created: 6,
    type: "session.tool.progress",
    data: {
      sessionID: session.id,
      assistantMessageID: assistant.id,
      id: "call_direct",
      metadata: { mcpProgress: { progress: 999 } },
    },
  })
  app.events.emit({
    id: "evt_job_completed",
    created: 7,
    type: "experimental.job.updated",
    data: { info: { ...job, status: "completed" } },
  })
  const settled = await app.waitForFrame(
    (frame) => frame.includes("execute") && frame.includes("✗ fixture_sync") && !frame.includes("3/6 Finishing"),
  )
  expect(settled).not.toContain("1/4 Syncing")
  expect(settled).not.toContain("999")
})
