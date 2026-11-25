import { describe, expect } from "bun:test"
import { InMemoryTransport, type JSONRPCMessage } from "@modelcontextprotocol/client"
import { McpClient } from "@opencode/core/mcp/client"
import { Effect } from "effect"
import { hostEnvironmentLayer } from "../fixture/environment"
import { testEffect } from "../lib/effect"

const it = testEffect(hostEnvironmentLayer)

// A server whose tools omit `properties`, the shape some providers reject without it.
const noArgsServer = () => {
  const [client, server] = InMemoryTransport.createLinkedPair()
  server.onmessage = (message: JSONRPCMessage) => {
    if (!("method" in message) || !("id" in message)) return
    const reply = (result: Record<string, unknown>) =>
      server.send({ jsonrpc: "2.0", id: message.id, result: { resultType: "complete", ...result } })
    if (message.method === "server/discover")
      void reply({
        _meta: { "io.modelcontextprotocol/serverInfo": { name: "noargs", version: "1.0.0" } },
        supportedVersions: ["2026-07-28"],
        capabilities: { tools: {} },
      })
    if (message.method === "tools/list")
      void reply({
        ttlMs: 0,
        cacheScope: "private",
        tools: [
          { name: "ping", inputSchema: { type: "object" } },
          { name: "status", inputSchema: { type: "object" } },
        ],
      })
  }
  return { client, server }
}

describe("MCP tool input schemas", () => {
  it.effect("describes a no-argument tool with an empty properties map", () =>
    Effect.gen(function* () {
      const { client, server } = noArgsServer()
      yield* Effect.promise(() => server.start())
      const connection = yield* McpClient.connect({
        server: "noargs",
        target: { type: "attached", transport: client, protocol: "2026-07-28" },
        directory: import.meta.dir,
      })
      const schemas = (yield* connection.tools()).map((tool) => tool.inputSchema)
      expect(schemas).toEqual([
        { type: "object", properties: {} },
        { type: "object", properties: {} },
      ])
    }),
  )
})
