// A fake ACP agent for the harness tests. The prompt's first word picks what it does, and every reply
// reports what the agent received, so tests assert on the streamed text.
//   bun acp-agent.ts [--auth] [--load]   --auth: session/new fails with `auth_required`; --load: advertises loadSession
import {
  AgentSideConnection,
  PROTOCOL_VERSION,
  RequestError,
  ndJsonStream,
  type Agent,
  type NewSessionRequest,
  type PromptRequest,
} from "@agentclientprotocol/sdk"

const auth = process.argv.includes("--auth")
const load = process.argv.includes("--load")
const sessions = new Map<string, { model: string; meta: unknown; mcp: ReadonlyArray<unknown>; prompts: number; loaded: boolean }>()
const cancelled = new Set<string>()

const input = new ReadableStream<Uint8Array>({
  start: (controller) => {
    process.stdin.on("data", (chunk) => controller.enqueue(new Uint8Array(chunk)))
    process.stdin.on("end", () => controller.close())
  },
})
const output = new WritableStream<Uint8Array>({
  write: (chunk) => {
    process.stdout.write(chunk)
  },
})

const models = [
  { value: "fast", name: "Fast" },
  { value: "smart", name: "Smart" },
]

new AgentSideConnection((conn): Agent => {
  const say = (sessionId: string, text: string, kind: "agent_message_chunk" | "agent_thought_chunk" = "agent_message_chunk") =>
    conn.sessionUpdate({ sessionId, update: { sessionUpdate: kind, content: { type: "text", text } } })
  return {
    initialize: async () => ({
      protocolVersion: PROTOCOL_VERSION,
      agentCapabilities: { loadSession: load, mcpCapabilities: { http: true, sse: false } },
      authMethods: auth ? [{ id: "login", name: "Login" }] : [],
    }),
    authenticate: async () => ({}),
    newSession: async (params: NewSessionRequest) => {
      if (auth) throw new RequestError(-32000, "Authentication required")
      const sessionId = `s-${sessions.size + 1}`
      sessions.set(sessionId, { model: "fast", meta: params._meta, mcp: params.mcpServers, prompts: 0, loaded: false })
      return {
        sessionId,
        configOptions: [
          { id: "model", name: "Model", category: "model", type: "select", currentValue: "fast", options: models },
        ],
      }
    },
    // A restored session replays its history as updates before it answers, which opencode must not show.
    loadSession: async (params) => {
      sessions.set(params.sessionId, { model: "fast", meta: params._meta, mcp: params.mcpServers, prompts: 0, loaded: true })
      await say(params.sessionId, "REPLAYED HISTORY")
      return {
        configOptions: [
          { id: "model", name: "Model", category: "model", type: "select", currentValue: "fast", options: models },
        ],
      }
    },
    setSessionConfigOption: async (params) => {
      const session = sessions.get(params.sessionId)
      if (session && typeof params.value === "string") session.model = params.value
      return { configOptions: [] }
    },
    cancel: async (params) => {
      cancelled.add(params.sessionId)
    },
    prompt: async (params: PromptRequest) => {
      const session = sessions.get(params.sessionId)
      if (!session) throw RequestError.invalidParams(undefined, "unknown session")
      session.prompts++
      const blocks = params.prompt.flatMap((block) => (block.type === "text" ? [block.text] : []))
      const last = blocks[blocks.length - 1] ?? ""
      const [command, ...rest] = last.split(":")
      if (command === "crash") process.exit(3)
      if (command === "hang") {
        await say(params.sessionId, "waiting")
        while (!cancelled.has(params.sessionId)) await Bun.sleep(5)
        cancelled.delete(params.sessionId)
        return { stopReason: "cancelled" }
      }
      if (command === "ignore") {
        // Never answers and ignores session/cancel, like a wedged harness.
        await say(params.sessionId, "waiting")
        return new Promise(() => undefined)
      }
      if (command === "think") {
        await say(params.sessionId, "pondering ", "agent_thought_chunk")
        await conn.sessionUpdate({
          sessionId: params.sessionId,
          update: { sessionUpdate: "tool_call", toolCallId: "t1", title: "Read file", kind: "read", status: "pending", locations: [{ path: "/work/a.ts" }, { path: "rel.ts" }] },
        })
        await conn.sessionUpdate({
          sessionId: params.sessionId,
          update: { sessionUpdate: "tool_call_update", toolCallId: "t1", status: "completed" },
        })
        await say(params.sessionId, "done")
        return { stopReason: "end_turn", usage: { totalTokens: 15, inputTokens: 10, outputTokens: 5, thoughtTokens: 2 } }
      }
      if (command === "perm") {
        const [kind, ...tail] = rest
        const response = await conn.requestPermission({
          sessionId: params.sessionId,
          toolCall: {
            toolCallId: "p1",
            title: `Tool ${kind}`,
            kind: kind as "edit",
            rawInput: { command: tail.join(":") },
            locations: [{ path: "/work/file.txt" }],
          },
          options: [
            { optionId: "always", name: "Always", kind: "allow_always" },
            { optionId: "yes", name: "Yes", kind: "allow_once" },
            { optionId: "no", name: "No", kind: "reject_once" },
          ],
        })
        await say(params.sessionId, `outcome=${response.outcome.outcome === "selected" ? response.outcome.optionId : "cancelled"}`)
        return { stopReason: "end_turn" }
      }
      const report = JSON.stringify({
        blocks,
        model: session.model,
        prompts: session.prompts,
        meta: session.meta,
        mcp: session.mcp.length,
        loaded: session.loaded,
      })
      const half = Math.floor(report.length / 2)
      await say(params.sessionId, report.slice(0, half))
      await say(params.sessionId, report.slice(half))
      return { stopReason: "end_turn" }
    },
  }
}, ndJsonStream(output, input))
