export * as AcpMcp from "./mcp.js"

import type { McpServer } from "@agentclientprotocol/sdk"

export const TOOL = "subagent"

export interface ToolOutput {
  readonly text: string
  readonly failed: boolean
}

/** Runs opencode's subagent tool for an opencode session. */
export type Dispatch = (sessionID: string, input: unknown) => Promise<ToolOutput>

export interface Bridge {
  readonly server: McpServer
  readonly close: () => void
}

const definition = {
  name: TOOL,
  description: [
    "Spawns an agent in a child session to work on the specified task.",
    "Subagents run in the background: the call returns immediately with a sessionID, and you receive a message each time the child goes idle.",
    "New child sessions start with fresh context, so include all relevant context and instructions when you don't pass a sessionID.",
    "Pass the returned sessionID to continue that specific child conversation.",
  ].join("\n"),
  inputSchema: {
    type: "object",
    properties: {
      agent: { type: "string", description: "The subagent to run, as listed in your instructions." },
      description: { type: "string", description: "A short 3-5 word label for the task, displayed to the user" },
      prompt: { type: "string", description: "The task for the subagent to perform" },
      model: { type: "string", description: "Only set when the user asks for a particular model: providerID/modelID" },
      sessionID: { type: "string", description: "Send a follow-up to an existing subagent. Omit to start a new one." },
    },
    required: ["agent", "description", "prompt"],
    additionalProperties: false,
  },
}

interface Rpc {
  readonly id?: string | number | null
  readonly method?: string
  readonly params?: Record<string, unknown>
}

/**
 * A local MCP server over streamable HTTP that exposes only the `subagent` tool. It listens on a random loopback
 * port and wants a bearer token only the harness is told about.
 */
export function serve(sessionID: string, dispatch: Dispatch): Bridge {
  const token = crypto.randomUUID()
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    // A subagent call may wait on a permission prompt for as long as the user takes.
    idleTimeout: 0,
    fetch: async (request) => {
      if (request.headers.get("authorization") !== `Bearer ${token}`) return new Response("Unauthorized", { status: 401 })
      if (request.method !== "POST") return new Response("Method Not Allowed", { status: 405 })
      const message = (await request.json().catch(() => undefined)) as Rpc | undefined
      if (!message?.method) return Response.json({ jsonrpc: "2.0", id: null, error: { code: -32700, message: "Invalid request" } })
      // Notifications have no id and get no answer.
      if (message.id === undefined) return new Response(null, { status: 202 })
      const reply = (result: unknown) => Response.json({ jsonrpc: "2.0", id: message.id, result })
      const fail = (code: number, text: string) =>
        Response.json({ jsonrpc: "2.0", id: message.id, error: { code, message: text } })
      if (message.method === "initialize") {
        const version = message.params?.protocolVersion
        return reply({
          protocolVersion: typeof version === "string" ? version : "2025-03-26",
          capabilities: { tools: {} },
          serverInfo: { name: "hive", version: "1.0.0" },
        })
      }
      if (message.method === "ping") return reply({})
      if (message.method === "tools/list") return reply({ tools: [definition] })
      if (message.method !== "tools/call") return fail(-32601, `Method not found: ${message.method}`)
      if (message.params?.name !== TOOL) return fail(-32602, `Unknown tool: ${String(message.params?.name)}`)
      const output = await dispatch(sessionID, message.params.arguments ?? {}).catch(
        (error: unknown): ToolOutput => ({ text: error instanceof Error ? error.message : String(error), failed: true }),
      )
      return reply({ content: [{ type: "text", text: output.text }], isError: output.failed })
    },
  })
  return {
    server: {
      type: "http",
      name: "hive",
      url: `http://127.0.0.1:${server.port}/mcp`,
      headers: [{ name: "Authorization", value: `Bearer ${token}` }],
    },
    close: () => void server.stop(true),
  }
}
