import { describe, expect, test } from "bun:test"
import type { McpServer } from "@agentclientprotocol/sdk"
import { Schema } from "effect"
import { currentValue } from "./select-options"
import {
  assistantMessage,
  durableEvent,
  ephemeralEvent,
  makeSession,
  rpcError,
  secondModel,
  startSession,
  startWire,
  tokens,
  type Wire,
} from "./wire-fixture"

describe("acp session lifecycle over the wire", () => {
  test("initialize advertises capabilities, negotiates the version, and offers terminal auth only when asked", async () => {
    await using acp = await startWire()

    const plain = await acp.initialize()
    const terminal = await acp.initialize({ terminalAuth: true, childSessionUpdates: true })
    const standard = await acp.request("initialize", {
      protocolVersion: 1,
      clientCapabilities: { auth: { terminal: true } },
    })

    expect(plain).toMatchObject({
      protocolVersion: 1,
      agentCapabilities: {
        loadSession: true,
        mcpCapabilities: { http: true, sse: false },
        promptCapabilities: { embeddedContext: true, image: true },
        sessionCapabilities: { additionalDirectories: {}, close: {}, delete: {}, fork: {}, list: {}, resume: {} },
        _meta: { "opencode/child-session-updates": true },
      },
      agentInfo: { name: "OpenCode" },
      _meta: { steering: { supported: true } },
    })
    expect(plain.authMethods).toEqual([
      { id: "opencode-login", name: "Login with opencode", description: "Run `opencode auth login` in the terminal" },
    ])
    expect(terminal.authMethods?.[0]?._meta).toEqual({
      "terminal-auth": { command: "opencode", args: ["auth", "login"], label: "OpenCode Login" },
    })
    expect(standard.authMethods).toEqual([
      {
        id: "opencode-login",
        name: "Login with opencode",
        description: "Run `opencode auth login` in the terminal",
        type: "terminal",
        args: ["--login"],
      },
    ])
    expect(await acp.request("authenticate", { methodId: "opencode-login" })).toEqual({})
    expect(await rpcError(acp.request("authenticate", { methodId: "missing" }))).toMatchObject({
      code: -32602,
      data: { methodId: "missing" },
    })
    expect((await acp.request("initialize", { protocolVersion: 99 })).protocolVersion).toBe(1)
  })

  test("loads with paginated replay while resume and fork do not replay", async () => {
    await using acp = await startWire()
    const history = Array.from({ length: 201 }, (_, index) => ({
      id: `msg_${index}`,
      type: "user" as const,
      text: `message ${index}`,
      time: { created: index },
    }))
    acp.server.sessions.set(
      "ses_loaded",
      makeSession("ses_loaded", {
        agent: "plan",
        model: { providerID: "test", id: secondModel.id, variant: "medium" },
      }),
    )
    acp.server.messages.set("ses_loaded", history)
    acp.server.sessions.set(
      "ses_resume",
      makeSession("ses_resume", { agent: "plan", model: { providerID: "test", id: secondModel.id, variant: "low" } }),
    )
    acp.server.messages.set("ses_resume", [{ id: "msg_resume", type: "user", text: "hidden", time: { created: 1 } }])
    await acp.initialize()

    const loaded = await acp.request("session/load", { cwd: "/workspace", sessionId: "ses_loaded", mcpServers: [] })
    const resumed = await acp.request("session/resume", { cwd: "/workspace", sessionId: "ses_resume", mcpServers: [] })
    const forked = await acp.request("session/fork", { cwd: "/workspace", sessionId: "ses_loaded", mcpServers: [] })

    expect(
      await rpcError(acp.request("session/load", { cwd: "/elsewhere", sessionId: "ses_loaded", mcpServers: [] })),
    ).toMatchObject({ code: -32602, data: { sessionId: "ses_loaded", cwd: "/elsewhere" } })
    const sessions = new Set(acp.server.sessions.keys())
    expect(
      await rpcError(acp.request("session/fork", { cwd: "/elsewhere", sessionId: "ses_loaded", mcpServers: [] })),
    ).toMatchObject({ code: -32602, data: { sessionId: "ses_loaded", cwd: "/elsewhere" } })
    expect(new Set(acp.server.sessions.keys())).toEqual(sessions)
    expect(
      await rpcError(acp.request("session/load", { cwd: "/workspace", sessionId: "ses_missing", mcpServers: [] })),
    ).toMatchObject({ code: -32602, data: { sessionId: "ses_missing" } })
    expect(currentValue(loaded, "model")).toBe("test/second-model")
    expect(currentValue(loaded, "effort")).toBe("medium")
    expect(currentValue(loaded, "mode")).toBe("plan")
    expect(loaded.modes).toEqual({
      currentModeId: "plan",
      availableModes: [
        { id: "build", name: "Build" },
        { id: "plan", name: "Plan", description: "Plan first" },
      ],
    })
    expect(currentValue(resumed, "effort")).toBe("low")
    expect(resumed.modes?.currentModeId).toBe("plan")
    expect(currentValue(forked, "effort")).toBe("medium")
    expect(forked.modes?.currentModeId).toBe("plan")
    expect(acp.server.sessions.has(forked.sessionId)).toBe(true)
    const replayed = (sessionId: string) =>
      acp.updates.flatMap((item) =>
        item.sessionId === sessionId && item.update.sessionUpdate === "user_message_chunk"
          ? [item.update.messageId]
          : [],
      )
    expect(replayed("ses_loaded")).toEqual(history.map((message) => message.id))
    expect(replayed(forked.sessionId)).toEqual([])
    expect(replayed("ses_resume")).toEqual([])
    expect(
      acp.updates.find((item) => item.sessionId === "ses_loaded" && item.update.sessionUpdate === "user_message_chunk")
        ?.update,
    ).toEqual({
      sessionUpdate: "user_message_chunk",
      messageId: "msg_0",
      content: { type: "text", text: "message 0" },
    })
  })

  test("publishes commands and current context usage after each attach response", async () => {
    await using acp = await startWire()
    acp.server.sessions.set(
      "ses_loaded",
      makeSession("ses_loaded", { cost: 2, model: { providerID: "test", id: secondModel.id } }),
    )
    acp.server.messages.set("ses_loaded", [
      assistantMessage("msg_1"),
      assistantMessage("msg_2", { tokens: { input: 20, output: 3, reasoning: 4, cache: { read: 5, write: 6 } } }),
      { id: "msg_3", type: "user", text: "hello", time: { created: 3 } },
      assistantMessage("msg_4", { tokens: undefined }),
    ])
    await acp.initialize()
    const params = { cwd: "/workspace", sessionId: "ses_loaded", mcpServers: [] }

    const attached = ["response", "available_commands_update", "usage_update"]
    expect(await untilUsage(acp, () => acp.newSession())).toEqual(attached)
    expect(await untilUsage(acp, () => acp.request("session/load", params))).toEqual([
      "user_message_chunk",
      ...attached,
    ])
    expect(await untilUsage(acp, () => acp.request("session/resume", params))).toEqual(attached)
    expect(await untilUsage(acp, () => acp.request("session/fork", params))).toEqual(attached)
    const restored = { used: 38, size: secondModel.limit.context, cost: { amount: 2, currency: "USD" } }
    expect(
      acp.updates.flatMap(({ update }) => (update.sessionUpdate === "usage_update" ? [update] : [])),
    ).toMatchObject([{ used: 0, size: 100_000, cost: { amount: 0, currency: "USD" } }, restored, restored, restored])
  })

  test.each([
    { state: "after completed compaction", messageID: undefined, latest: undefined, used: 0 },
    { state: "during the next compaction", messageID: undefined, latest: tokens(5), used: 10 },
    { state: "before a reverted user prompt", messageID: "msg_user", latest: tokens(5), used: 46 },
    { state: "before a reverted assistant step", messageID: "msg_reverted", latest: tokens(5), used: 46 },
    { state: "with a missing revert boundary", messageID: "msg_missing", latest: tokens(5), used: 0 },
  ])("session/load reports $used tokens $state", async ({ messageID, latest, used }) => {
    await using acp = await startWire()
    const sessionId = "ses_history"
    acp.server.sessions.set(sessionId, { ...makeSession(sessionId), revert: messageID ? { messageID } : undefined })
    acp.server.messages.set(sessionId, [
      assistantMessage("msg_kept", { tokens: tokens(23) }),
      { id: "msg_user", type: "user", text: "Reverted prompt", time: { created: 2 } },
      assistantMessage("msg_reverted", { tokens: tokens(45_000) }),
      // Keep the pre-revert usage and boundary on an older page than the latest steps.
      ...Array.from({ length: 20 }, (_, i) => assistantMessage(`msg_step_${i}`, { tokens: tokens(45_000) })),
      {
        id: "msg_compacted",
        type: "compaction",
        status: "completed",
        reason: "auto",
        summary: "Summary of earlier messages",
        tokens: tokens(500),
        time: { created: 3 },
      },
      assistantMessage("msg_latest", { tokens: latest }),
      {
        id: "msg_compacting",
        type: "compaction",
        status: "running",
        reason: "manual",
        summary: "",
        time: { created: 4 },
      },
    ])
    await acp.initialize()
    await acp.request("session/load", { cwd: "/workspace", sessionId, mcpServers: [] })

    expect(await acp.waitForUpdate((item) => item.update.sessionUpdate === "usage_update")).toMatchObject({
      sessionId,
      update: { used },
    })
  })

  test("converts MCP configs and deduplicates registrations per session and config", async () => {
    const local: McpServer = {
      name: "tools",
      command: "bun",
      args: ["server.ts"],
      env: [{ name: "TOKEN", value: "x" }],
    }
    const changed: McpServer = { ...local, args: ["changed.ts"] }
    const remote: McpServer = {
      type: "http",
      name: "docs",
      url: "https://example.com/mcp",
      headers: [{ name: "Authorization", value: "Bearer x" }],
    }
    await using acp = await startWire()
    await acp.initialize()

    const first = await acp.newSession("/workspace", [local, local, remote])
    await acp.request("session/resume", { cwd: "/workspace", sessionId: first.sessionId, mcpServers: [local, remote] })
    await acp.request("session/resume", { cwd: "/workspace", sessionId: first.sessionId, mcpServers: [changed] })
    await acp.request("session/resume", { cwd: "/workspace", sessionId: first.sessionId, mcpServers: [local] })

    const localConfig = (args: string[]) => ({
      name: "tools",
      directory: "/workspace",
      config: { type: "local", command: ["bun", ...args], environment: { TOKEN: "x" } },
    })
    expect(acp.server.mcp.filter((item) => item.name === "tools")).toEqual([
      localConfig(["server.ts"]),
      localConfig(["changed.ts"]),
      localConfig(["server.ts"]),
    ])

    await acp.newSession("/workspace", [local])

    expect(acp.server.mcp).toHaveLength(5)
    expect(acp.server.mcp.filter((item) => item.name === "tools")).toEqual([
      localConfig(["server.ts"]),
      localConfig(["changed.ts"]),
      localConfig(["server.ts"]),
      localConfig(["server.ts"]),
    ])
    expect(acp.server.mcp.find((item) => item.name === "docs")).toEqual({
      name: "docs",
      directory: "/workspace",
      config: { type: "remote", url: "https://example.com/mcp", headers: { Authorization: "Bearer x" }, oauth: false },
    })
  })

  test("removes a closed session's MCP servers once no session in the same directory registers them", async () => {
    const tools: McpServer = { name: "tools", command: "bun", args: ["server.ts"], env: [] }
    const docs: McpServer = { name: "docs", command: "bun", args: ["docs.ts"], env: [] }
    await using acp = await startWire()
    await acp.initialize()

    const first = await acp.newSession("/workspace", [tools, docs])
    const second = await acp.newSession("/workspace/", [tools])
    await acp.newSession("/elsewhere", [docs])

    expect(await acp.request("session/close", { sessionId: first.sessionId })).toEqual({})
    expect(acp.server.mcpRemoved).toEqual([{ name: "docs", directory: "/workspace" }])

    expect(await acp.request("session/close", { sessionId: second.sessionId })).toEqual({})
    expect(acp.server.mcpRemoved).toEqual([
      { name: "docs", directory: "/workspace" },
      { name: "tools", directory: "/workspace/" },
    ])
  })

  test("removes MCP servers a session load or resume no longer supplies", async () => {
    const tools: McpServer = { name: "tools", command: "bun", args: ["server.ts"], env: [] }
    const docs: McpServer = { name: "docs", command: "bun", args: ["docs.ts"], env: [] }
    await using acp = await startWire()
    acp.server.sessions.set("ses_saved", makeSession("ses_saved"))
    await acp.initialize()

    const first = await acp.newSession("/workspace", [tools, docs])
    await acp.newSession("/workspace", [docs])

    await acp.request("session/resume", { cwd: "/workspace", sessionId: first.sessionId, mcpServers: [tools] })
    expect(acp.server.mcpRemoved).toEqual([])

    await acp.request("session/resume", { cwd: "/workspace", sessionId: first.sessionId, mcpServers: [docs] })
    expect(acp.server.mcpRemoved).toEqual([{ name: "tools", directory: "/workspace" }])

    await acp.request("session/load", { cwd: "/workspace", sessionId: "ses_saved", mcpServers: [tools] })
    await acp.request("session/resume", { cwd: "/workspace", sessionId: "ses_saved" })
    expect(acp.server.mcpRemoved).toEqual([
      { name: "tools", directory: "/workspace" },
      { name: "tools", directory: "/workspace" },
    ])

    await acp.request("session/load", { cwd: "/workspace", sessionId: "ses_saved", mcpServers: [tools] })
    await acp.request("session/load", { cwd: "/workspace", sessionId: "ses_saved", mcpServers: [] })
    expect(acp.server.mcpRemoved).toEqual([
      { name: "tools", directory: "/workspace" },
      { name: "tools", directory: "/workspace" },
      { name: "tools", directory: "/workspace" },
    ])
  })

  test("does not add a dropped MCP server again after its Location shuts down", async () => {
    const tools: McpServer = { name: "tools", command: "bun", args: ["server.ts"], env: [] }
    const docs: McpServer = { name: "docs", command: "bun", args: ["docs.ts"], env: [] }
    await using acp = await startWire()
    await acp.initialize()

    const session = await acp.newSession("/workspace", [tools, docs])
    await acp.request("session/resume", {
      cwd: "/workspace",
      sessionId: session.sessionId,
      mcpServers: [docs],
    })
    expect(acp.server.mcpRemoved).toEqual([{ name: "tools", directory: "/workspace" }])

    acp.server.send(ephemeralEvent("location.shutdown", {}, { directory: "/workspace" }))
    acp.server.send(durableEvent("session.renamed", { sessionID: session.sessionId, title: "after" }))
    await acp.waitForUpdate((item) => item.update.sessionUpdate === "session_info_update")
    await acp.prompt(session.sessionId, "after")

    expect(acp.server.mcp.filter((item) => item.name === "tools")).toHaveLength(1)
    expect(acp.server.mcp.filter((item) => item.name === "docs")).toHaveLength(2)
  })

  test("removes a deleted session's MCP servers", async () => {
    const tools: McpServer = { name: "tools", command: "bun", args: ["server.ts"], env: [] }
    await using acp = await startWire()
    await acp.initialize()

    const deleted = await acp.newSession("/workspace", [tools])
    expect(await acp.request("session/delete", { sessionId: deleted.sessionId })).toEqual({})
    expect(acp.server.mcpRemoved).toEqual([{ name: "tools", directory: "/workspace" }])
  })

  test("removes MCP servers registered by a session load that fails", async () => {
    const tools: McpServer = { name: "tools", command: "bun", args: ["server.ts"], env: [] }
    await using acp = await startWire({
      fetch: (request) => {
        if (request.method === "GET" && request.path === "/api/session/ses_saved/message") {
          return new Response("boom", { status: 500 })
        }
      },
    })
    acp.server.sessions.set("ses_saved", makeSession("ses_saved"))
    await acp.initialize()

    await rpcError(acp.request("session/load", { cwd: "/workspace", sessionId: "ses_saved", mcpServers: [tools] }))
    expect(acp.server.mcpRemoved).toEqual([{ name: "tools", directory: "/workspace" }])
  })

  test("closes a session even when removing its MCP servers fails", async () => {
    const tools: McpServer = { name: "tools", command: "bun", args: ["server.ts"], env: [] }
    await using acp = await startWire({
      fetch: (request) => {
        if (request.method === "DELETE" && request.path === "/api/experimental/mcp/tools") {
          return new Response("boom", { status: 500 })
        }
      },
    })
    await acp.initialize()

    const failing = await acp.newSession("/workspace", [tools])
    expect(await acp.request("session/close", { sessionId: failing.sessionId })).toEqual({})
  })

  test("does not remove MCP servers for a location that has shut down", async () => {
    const tools: McpServer = { name: "tools", command: "bun", args: ["server.ts"], env: [] }
    await using acp = await startWire()
    await acp.initialize()

    const evicted = await acp.newSession("/workspace", [tools])
    acp.server.send(ephemeralEvent("location.shutdown", {}, { directory: "/workspace" }))
    acp.server.send(durableEvent("session.renamed", { sessionID: evicted.sessionId, title: "after" }))
    await acp.waitForUpdate((item) => item.update.sessionUpdate === "session_info_update")
    expect(await acp.request("session/close", { sessionId: evicted.sessionId })).toEqual({})
    expect(acp.server.mcpRemoved).toEqual([])
  })

  test("waits for an in-flight MCP removal before re-adding the server for a new session in the same directory", async () => {
    const tools: McpServer = { name: "tools", command: "bun", args: ["server.ts"], env: [] }
    const deleteStarted = Promise.withResolvers<void>()
    const releaseDelete = Promise.withResolvers<void>()
    const secondCreated = Promise.withResolvers<void>()
    const order: string[] = []
    let creates = 0
    await using acp = await startWire({
      fetch: async (request) => {
        if (request.method === "POST" && request.path === "/api/session") {
          creates += 1
          if (creates === 2) secondCreated.resolve()
          return
        }
        if (request.method === "PUT" && request.path === "/api/experimental/mcp/tools") {
          order.push("PUT")
          return
        }
        if (request.method === "DELETE" && request.path === "/api/experimental/mcp/tools") {
          deleteStarted.resolve()
          await releaseDelete.promise
          order.push("DELETE")
          return
        }
      },
    })
    await acp.initialize()

    const first = await acp.newSession("/workspace", [tools])
    const closing = acp.request("session/close", { sessionId: first.sessionId })
    await deleteStarted.promise

    const opening = acp.newSession("/workspace", [tools])
    await secondCreated.promise
    await acp.request("session/list", { cwd: "/workspace" })
    const during = [...order]

    releaseDelete.resolve()
    await Promise.all([closing, opening])
    expect(during).toEqual(["PUT"])
    expect(order).toEqual(["PUT", "DELETE", "PUT"])
  })

  test("does not add a replacement MCP server when the session closes during its removal", async () => {
    const tools: McpServer = { name: "tools", command: "bun", args: ["server.ts"], env: [] }
    const docs: McpServer = { name: "docs", command: "bun", args: ["docs.ts"], env: [] }
    const deleteStarted = Promise.withResolvers<void>()
    const releaseDelete = Promise.withResolvers<void>()
    await using acp = await startWire({
      fetch: async (request) => {
        if (request.method === "DELETE" && request.path === "/api/experimental/mcp/tools") {
          deleteStarted.resolve()
          await releaseDelete.promise
        }
      },
    })
    await acp.initialize()

    const session = await acp.newSession("/workspace", [tools])
    const resuming = acp.request("session/resume", {
      cwd: "/workspace",
      sessionId: session.sessionId,
      mcpServers: [docs],
    })
    await deleteStarted.promise

    const closing = acp.request("session/close", { sessionId: session.sessionId })
    while (
      !(await acp.request("session/set_mode", { sessionId: session.sessionId, modeId: "plan" }).then(
        () => false,
        () => true,
      ))
    ) {}
    await acp.request("session/list", { cwd: "/workspace" })
    releaseDelete.resolve()
    await closing
    await resuming.catch(() => {})

    expect(acp.server.mcp.map((item) => item.name)).toEqual(["tools"])
    expect(acp.server.mcpRemoved).toEqual([{ name: "tools", directory: "/workspace" }])
  })

  test("removes the original MCP server when re-adding it with a changed config fails while the session closes", async () => {
    const original: McpServer = { name: "tools", command: "bun", args: ["server.ts"], env: [] }
    const changed: McpServer = { ...original, args: ["changed.ts"] }
    const putStarted = Promise.withResolvers<void>()
    const releasePut = Promise.withResolvers<void>()
    let puts = 0
    await using acp = await startWire({
      fetch: async (request) => {
        if (request.method === "PUT" && request.path === "/api/experimental/mcp/tools") {
          puts += 1
          if (puts === 2) {
            putStarted.resolve()
            await releasePut.promise
            return new Response("boom", { status: 500 })
          }
        }
      },
    })
    await acp.initialize()

    const session = await acp.newSession("/workspace", [original])
    const resuming = acp.request("session/resume", {
      cwd: "/workspace",
      sessionId: session.sessionId,
      mcpServers: [changed],
    })
    await putStarted.promise

    const closing = acp.request("session/close", { sessionId: session.sessionId })
    while (
      !(await acp.request("session/set_mode", { sessionId: session.sessionId, modeId: "plan" }).then(
        () => false,
        () => true,
      ))
    ) {}
    await acp.request("session/list", { cwd: "/workspace" })
    releasePut.resolve()
    await Promise.allSettled([resuming, closing])

    expect(acp.server.mcpRemoved).toEqual([{ name: "tools", directory: "/workspace" }])
  })

  test("rejects relative cwds, MCP-over-ACP, and SSE servers before creating or loading a session", async () => {
    await using acp = await startWire()
    acp.server.sessions.set("ses_saved", makeSession("ses_saved"))
    await acp.initialize()
    const existing = new Set(acp.server.sessions.keys())
    const mcpServers: McpServer[] = [{ type: "acp", name: "client", serverId: "mcp_client" }]
    const sse: McpServer[] = [{ type: "sse", name: "events", url: "https://example.com/sse", headers: [] }]
    const invalid = {
      code: -32602,
      message: "Invalid params: Only stdio and HTTP MCP servers are supported",
      data: { field: "mcpServers" },
    }
    const relative = {
      code: -32602,
      message: "Invalid params: cwd must be an absolute path: workspace",
      data: { field: "cwd" },
    }

    expect(await rpcError(acp.newSession("/workspace", mcpServers))).toEqual(invalid)
    expect(await rpcError(acp.newSession("/workspace", sse))).toEqual(invalid)
    expect(
      await rpcError(acp.request("session/load", { cwd: "/workspace", sessionId: "ses_saved", mcpServers })),
    ).toEqual(invalid)
    expect(await rpcError(acp.newSession("workspace"))).toEqual(relative)
    expect(
      await rpcError(acp.request("session/load", { cwd: "workspace", sessionId: "ses_saved", mcpServers: [] })),
    ).toEqual(relative)
    expect(await rpcError(acp.request("session/list", { cwd: "workspace" }))).toEqual(relative)
    expect(await rpcError(acp.request("session/list", { cwd: "" }))).toMatchObject({
      code: -32602,
      data: { field: "cwd" },
    })
    expect(new Set(acp.server.sessions.keys())).toEqual(existing)
    expect(acp.server.requests.filter((request) => request.path.includes("ses_saved"))).toEqual([])
    expect(acp.logs).toEqual([])
  })

  test("pushes a session's new title to the client (#56894)", async () => {
    await using acp = await startSession()
    acp.server.send(durableEvent("session.renamed", { sessionID: acp.sessionId, title: "Fix the build" }))

    expect(
      await acp.waitForUpdate((item) => item.update.sessionUpdate === "session_info_update", "title update"),
    ).toEqual({ sessionId: acp.sessionId, update: { sessionUpdate: "session_info_update", title: "Fix the build" } })
  })

  test("pushes a session's goal changes to the client (#68372)", async () => {
    await using acp = await startSession()
    const goal = {
      id: "goal_1",
      objective: "keep the pool healthy",
      status: "active",
      rounds: 0,
      maxRounds: 50,
      boot: "boot_1",
      updatedAt: 1,
    } as const
    const changed = (sessionID: string, value: typeof goal | null) => ({
      id: "",
      created: 0,
      type: "rpc.opencode.goal.changed" as const,
      location: { directory: "/workspace" },
      data: { sessionID, goal: value },
    })
    const goalUpdates = () => acp.updates.filter((item) => item.update._meta?.["opencode/goal"] !== undefined)

    acp.server.send(changed("ses_other", goal), changed(acp.sessionId, goal))
    await acp.waitForUpdate((item) => item.update._meta?.["opencode/goal"] !== undefined, "goal update")
    acp.server.send(changed(acp.sessionId, null))
    await acp.waitForUpdate((item) => item.update._meta?.["opencode/goal"] === null, "goal cleared")

    expect(goalUpdates()).toEqual([
      { sessionId: acp.sessionId, update: { sessionUpdate: "session_info_update", _meta: { "opencode/goal": goal } } },
      { sessionId: acp.sessionId, update: { sessionUpdate: "session_info_update", _meta: { "opencode/goal": null } } },
    ])
  })

  test("links subagent sessions to their parent in session/list (#59406)", async () => {
    await using acp = await startWire()
    acp.server.sessions.set("ses_root", makeSession("ses_root", { time: { created: 0, updated: 2 } }))
    acp.server.sessions.set(
      "ses_child",
      makeSession("ses_child", { parentID: "ses_root", time: { created: 0, updated: 1 } }),
    )
    await acp.initialize()

    const listed = await acp.request("session/list", { cwd: "/workspace" })

    expect(listed.sessions.map((session) => [session.sessionId, session._meta])).toEqual([
      ["ses_root", undefined],
      [
        "ses_child",
        { "opencode/child-session": { id: "ses_child", parentID: "ses_root", title: "Session ses_child" } },
      ],
    ])
  })

  test("loads a session moved into a worktree of the cwd's project and names the directory otherwise (#66573)", async () => {
    await using acp = await startWire()
    acp.server.sessions.set("ses_moved", makeSession("ses_moved", { cwd: "/worktrees/fix", projectID: "prj_app" }))
    await acp.initialize()
    const load = () => acp.request("session/load", { cwd: "/workspace", sessionId: "ses_moved", mcpServers: [] })

    expect(await rpcError(load())).toEqual({
      code: -32602,
      message: "Invalid params: session ses_moved does not belong to cwd: /workspace",
      data: { sessionId: "ses_moved", cwd: "/workspace", directory: "/worktrees/fix" },
    })
    acp.server.catalog.projectID = "prj_app"
    expect(currentValue(await load(), "model")).toBe("test/test-model")
  })

  test("adds a session's MCP servers again after its Location shuts down (#57902)", async () => {
    const server: McpServer = { name: "tools", command: "bun", args: ["server.ts"], env: [] }
    await using acp = await startWire()
    await acp.initialize()
    const session = await acp.newSession("/workspace", [server])
    const other = await acp.newSession("/elsewhere", [server])
    await acp.prompt(session.sessionId, "before")
    expect(acp.server.mcp.map((item) => item.directory)).toEqual(["/workspace", "/elsewhere"])

    acp.server.send(ephemeralEvent("location.shutdown", {}, { directory: "/workspace" }))
    // Selection and title events share one stream, so the title arriving means the shutdown was seen.
    acp.server.send(durableEvent("session.renamed", { sessionID: session.sessionId, title: "after" }))
    await acp.waitForUpdate((item) => item.update.sessionUpdate === "session_info_update")
    await acp.prompt(session.sessionId, "after")
    await acp.prompt(other.sessionId, "elsewhere")

    expect(acp.server.mcp.map((item) => item.directory)).toEqual(["/workspace", "/elsewhere", "/workspace"])
  })

  test("close removes a new session that was never prompted and keeps every other session", async () => {
    await using acp = await startWire()
    acp.server.sessions.set("ses_saved", makeSession("ses_saved"))
    await acp.initialize()
    const unused = await acp.newSession()
    const prompted = await acp.newSession()
    const elsewhere = await acp.newSession()
    await acp.prompt(prompted.sessionId, "hello")
    acp.server.messages.set(elsewhere.sessionId, [{ id: "msg_1", type: "user", text: "hi", time: { created: 1 } }])
    await acp.request("session/load", { cwd: "/workspace", sessionId: "ses_saved", mcpServers: [] })

    for (const sessionId of [unused.sessionId, prompted.sessionId, elsewhere.sessionId, "ses_saved"])
      expect(await acp.request("session/close", { sessionId })).toEqual({})

    expect(acp.server.sessions.has(unused.sessionId)).toBe(false)
    expect(acp.server.sessions.has(prompted.sessionId)).toBe(true)
    expect(acp.server.sessions.has(elsewhere.sessionId)).toBe(true)
    expect(acp.server.sessions.has("ses_saved")).toBe(true)
    expect(acp.logs).toEqual([])
  })
})

const isSessionUpdate = Schema.is(
  Schema.Struct({
    method: Schema.Literal("session/update"),
    params: Schema.Struct({ update: Schema.Struct({ sessionUpdate: Schema.String }) }),
  }),
)

// Labels the replay, response, and post-attach notifications in wire order.
async function untilUsage(acp: Wire, send: () => Promise<unknown>) {
  const start = acp.received.length
  const updates = acp.updates.length
  await send()
  await acp.until(
    () => acp.updates.slice(updates).some((item) => item.update.sessionUpdate === "usage_update"),
    "initial usage",
  )
  return acp.received.slice(start).map((message) => {
    if (isSessionUpdate(message)) return message.params.update.sessionUpdate
    return "method" in message ? message.method : "response"
  })
}
