import { describe, expect } from "bun:test"
import { InMemoryTransport, type JSONRPCMessage } from "@modelcontextprotocol/client"
import { McpClient } from "@opencode/core/mcp/client"
import { Effect } from "effect"
import { TestClock } from "effect/testing"
import { hostEnvironmentLayer } from "../fixture/environment"
import { testEffect } from "../lib/effect"

const it = testEffect(hostEnvironmentLayer)

const reached = (check: () => boolean) =>
  Effect.promise(async () => {
    const deadline = Date.now() + 5_000
    while (!check()) {
      if (Date.now() > deadline) throw new Error("timed out")
      await Bun.sleep(1)
    }
  })

describe("MCP list-changed listen", () => {
  it.effect("reopens a listen the server ended and keeps delivering tool list changes", () =>
    Effect.gen(function* () {
      const [client, server] = InMemoryTransport.createLinkedPair()
      const listens: (string | number)[] = []
      const reply = (id: string | number, result: Record<string, unknown>) =>
        server.send({ jsonrpc: "2.0", id, result: { resultType: "complete", ...result } })
      server.onmessage = (message: JSONRPCMessage) => {
        if (!("method" in message) || !("id" in message)) return
        if (message.method === "server/discover")
          void reply(message.id, {
            _meta: { "io.modelcontextprotocol/serverInfo": { name: "tools", version: "1.0.0" } },
            supportedVersions: ["2026-07-28"],
            capabilities: { tools: { listChanged: true } },
          })
        if (message.method === "subscriptions/listen") {
          listens.push(message.id)
          void server.send({
            jsonrpc: "2.0",
            method: "notifications/subscriptions/acknowledged",
            params: {
              notifications: message.params?.notifications,
              _meta: { "io.modelcontextprotocol/subscriptionId": message.id },
            },
          })
        }
      }
      yield* Effect.promise(() => server.start())
      const connection = yield* McpClient.connect({
        server: "tools",
        target: { type: "attached", transport: client, protocol: "2026-07-28" },
        directory: import.meta.dir,
      })
      const changes = { count: 0 }
      connection.onToolsChanged(() => changes.count++)
      yield* reached(() => listens.length === 1)

      yield* Effect.promise(() => reply(listens[0], {}))
      // The listen reopens after a backoff on the test clock, then relists once to catch missed changes.
      while (!(listens.length === 2 && changes.count === 1)) {
        yield* Effect.promise(() => Bun.sleep(1))
        yield* TestClock.adjust("200 millis")
      }

      yield* Effect.promise(() =>
        server.send({
          jsonrpc: "2.0",
          method: "notifications/tools/list_changed",
          params: { _meta: { "io.modelcontextprotocol/subscriptionId": listens[1] } },
        }),
      )
      yield* reached(() => changes.count === 2)
      expect(listens).toHaveLength(2)
    }),
  )
  it.effect("delivers a tool list change that arrived before registration, during the first tools/list", () =>
    Effect.gen(function* () {
      const [client, server] = InMemoryTransport.createLinkedPair()
      const listens: (string | number)[] = []
      let lists = 0
      const reply = (id: string | number, result: Record<string, unknown>) =>
        server.send({ jsonrpc: "2.0", id, result: { resultType: "complete", ...result } })
      server.onmessage = (message: JSONRPCMessage) => {
        if (!("method" in message) || !("id" in message)) return
        if (message.method === "server/discover")
          void reply(message.id, {
            _meta: { "io.modelcontextprotocol/serverInfo": { name: "tools", version: "1.0.0" } },
            supportedVersions: ["2026-07-28"],
            capabilities: { tools: { listChanged: true } },
          })
        if (message.method === "subscriptions/listen") {
          listens.push(message.id)
          void server.send({
            jsonrpc: "2.0",
            method: "notifications/subscriptions/acknowledged",
            params: {
              notifications: message.params?.notifications,
              _meta: { "io.modelcontextprotocol/subscriptionId": message.id },
            },
          })
        }
        if (message.method === "tools/list") {
          lists++
          // The server registers another tool while answering the first list, and says so first.
          if (lists === 1)
            void server.send({
              jsonrpc: "2.0",
              method: "notifications/tools/list_changed",
              params: { _meta: { "io.modelcontextprotocol/subscriptionId": listens[0] } },
            })
          void reply(message.id, {
            tools: [{ name: lists === 1 ? "first" : "late", inputSchema: { type: "object" } }],
          })
        }
      }
      yield* Effect.promise(() => server.start())
      const connection = yield* McpClient.connect({
        server: "tools",
        target: { type: "attached", transport: client, protocol: "2026-07-28" },
        directory: import.meta.dir,
      })
      yield* reached(() => listens.length === 1)
      // No consumer registered yet, as in connection.ts / Mcp.attach, which list first and watch after.
      expect((yield* connection.tools()).map((tool) => tool.name)).toEqual(["first"])
      yield* Effect.promise(() => Bun.sleep(10))

      const changes = { count: 0 }
      connection.onToolsChanged(() => changes.count++)
      expect(changes.count).toBe(1)
    }),
  )
})
