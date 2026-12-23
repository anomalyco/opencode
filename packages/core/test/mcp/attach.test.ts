import { describe, expect } from "bun:test"
import { InMemoryTransport, type JSONRPCMessage, type Transport } from "@modelcontextprotocol/client"
import { McpEvent } from "@opencode/schema/mcp-event"
import { ConfigMCP } from "@opencode/schema/config/mcp"
import { Mcp } from "@opencode/core/mcp/index"
import { Session } from "@opencode/core/session"
import { Effect, Exit, Layer, Scope } from "effect"
import { testEffect } from "../lib/effect"
import { INSTRUCTIONS, make } from "./fixture/server"
import { serve } from "./fixture/http"
import { remote, until, world, type Place } from "./harness"

const it = testEffect(Layer.empty)

// A client-hosted fixture listing `tools` after its own, attached to `place` in `scope`.
const attach = (place: Place, tools: string[], scope?: Scope.Scope) =>
  Effect.gen(function* () {
    const [client, transport] = InMemoryTransport.createLinkedPair()
    const state = { added: tools }
    const server = make({}, state, () => void server.sendToolListChanged())
    yield* Effect.promise(() => server.connect(transport))
    const attached = place.mcp.attach("client", client)
    yield* scope ? attached.pipe(Scope.provide(scope)) : attached
    return { server, state, disconnect: Effect.promise(() => server.close()) }
  })

const names = (place: Place) =>
  place.mcp
    .tools()
    .pipe(Effect.map((tools) => tools.filter((tool) => tool.server === "client").map((tool) => tool.name)))
const changes = (place: Place) =>
  place.published(McpEvent.ToolsChanged).filter((event) => event.data.server === "client").length

describe("MCP attached clients", () => {
  it.live("stack under one name: the newest serves, and the one below takes over when it goes", () =>
    Effect.gen(function* () {
      const place = yield* (yield* world).open({})
      const first = yield* attach(place, ["first"])
      const second = yield* attach(place, ["second"])
      expect(yield* names(place)).toContain("second")
      expect(yield* names(place)).not.toContain("first")
      yield* until(
        "both attaches announced",
        Effect.sync(() => changes(place)),
        (count) => count === 2,
      )

      // Changes below the top stay hidden until it takes over, which lists its tools again.
      first.state.added.push("later")
      yield* second.disconnect
      yield* until("the fallback", names(place), (list) => list.includes("later"))
      expect((yield* place.mcp.callTool({ server: "client", name: "later" })).content).toEqual([
        { type: "text", text: "later" },
      ])

      // The top relists when it announces a change.
      yield* place.mcp.callTool({ server: "client", name: "change" })
      yield* until("the change", names(place), (list) => list.includes("added_3"))

      yield* first.disconnect
      yield* until("the last to go", names(place), (list) => list.length === 0)
      expect(yield* place.mcp.callTool({ server: "client", name: "echo" }).pipe(Effect.flip)).toBeInstanceOf(
        Mcp.NotFoundError,
      )
    }),
  )

  it.live("give their instructions for the model while attached", () =>
    Effect.gen(function* () {
      const place = yield* (yield* world).open({})
      const client = yield* attach(place, ["first"])
      expect(yield* place.mcp.instructions()).toEqual([
        { server: Mcp.ServerName.make("client"), instructions: INSTRUCTIONS },
      ])
      yield* client.disconnect
      yield* until("the detach", place.mcp.instructions(), (list) => list.length === 0)
    }),
  )

  it.live("leave a configured server's instructions in place when they send none of their own", () =>
    Effect.gen(function* () {
      const server = yield* serve({ era: "modern" })
      const place = yield* (yield* world).open({ servers: { client: remote(server.url) } })
      yield* place.settled("client")
      const [client, transport] = InMemoryTransport.createLinkedPair()
      const silent = make({ instructions: false }, { added: ["mine"] }, () => {})
      yield* Effect.promise(() => silent.connect(transport))
      yield* place.mcp.attach("client", client)
      expect(yield* names(place)).toContain("mine")
      expect(yield* place.mcp.instructions()).toEqual([
        { server: Mcp.ServerName.make("client"), instructions: INSTRUCTIONS },
      ])
    }),
  )

  it.live("change nothing visible when the one below the top goes, or when one with the same tools takes over", () =>
    Effect.gen(function* () {
      const place = yield* (yield* world).open({})
      const below = yield* Scope.make()
      const top = yield* Scope.make()
      yield* attach(place, ["same"], below)
      yield* attach(place, ["same"])
      yield* attach(place, ["same"], top)
      yield* until(
        "the attaches announced",
        Effect.sync(() => changes(place)),
        (count) => count === 3,
      )
      yield* Scope.close(below, Exit.void)
      yield* Scope.close(top, Exit.void)
      // Events arrive in order, so once a later attach shows, any change the closes caused would have too.
      yield* attach(place, ["marker"])
      yield* until(
        "the marker",
        Effect.sync(() => changes(place)),
        (count) => count >= 4,
      )
      expect(changes(place)).toBe(4)
    }),
  )

  it.live("fail an attach whose first tool list fails, and close its transport", () =>
    Effect.gen(function* () {
      const place = yield* (yield* world).open({})
      const [client, transport] = InMemoryTransport.createLinkedPair()
      const server = make({}, { added: [] }, () => {})
      yield* Effect.promise(() => server.connect(transport))
      const state = { closed: false }
      // Answers tools/list with an error, as a client that broke mid-handshake would.
      const failing: Transport = {
        start: () => client.start(),
        close: () => ((state.closed = true), client.close()),
        send: (message: JSONRPCMessage, options) =>
          "method" in message && message.method === "tools/list" && "id" in message
            ? Promise.resolve(
                queueMicrotask(() =>
                  failing.onmessage?.({
                    jsonrpc: "2.0",
                    id: message.id,
                    error: { code: -32603, message: "list failed" },
                  }),
                ),
              )
            : client.send(message, options),
      }
      client.onmessage = (message, extra) => failing.onmessage?.(message, extra)
      client.onclose = () => failing.onclose?.()
      expect((yield* place.mcp.attach("client", failing).pipe(Effect.flip)).message).toContain("list failed")
      expect(state.closed).toBe(true)
      expect(yield* names(place)).toEqual([])
    }),
  )

  it.live("stay out of server status, and own their tools over a configured server of the same name", () =>
    Effect.gen(function* () {
      const place = yield* (yield* world).open({})
      yield* attach(place, ["mine"])
      expect(yield* place.mcp.servers()).toEqual([])
      // An unknown tool still goes to the client that holds the name, and fails there.
      expect(yield* place.mcp.callTool({ server: "client", name: "missing" }).pipe(Effect.flip)).toBeInstanceOf(
        Mcp.ToolCallError,
      )
      yield* place.mcp.add("client", new ConfigMCP.Local({ type: "local", command: ["unused"], disabled: true }))
      yield* place.mcp.reload()
      expect((yield* place.mcp.servers()).map((server) => [server.name, server.status.status])).toEqual([
        ["client", "disabled"],
      ])
      expect((yield* place.mcp.callTool({ server: "client", name: "mine" })).content).toEqual([
        { type: "text", text: "mine" },
      ])
      yield* place.mcp.remove("client")
      expect(yield* names(place)).toContain("mine")
    }),
  )

  it.live("falls back to an earlier attached client only on an explicit session-not-open decline", () =>
    Effect.gen(function* () {
      const place = yield* (yield* world).open({})
      const calls: Array<{ client: string; tool: string; sessionID?: unknown }> = []
      const attachCustom = (
        label: string,
        toolNames: string[],
        handle: (
          name: string,
          sessionID: unknown,
        ) => {
          content: Array<{ type: "text"; text: string }>
          isError?: boolean
          _meta?: Record<string, unknown>
        },
      ) =>
        Effect.gen(function* () {
          const [client, transport] = InMemoryTransport.createLinkedPair()
          const server = make({}, { added: [] }, () => {})
          server.server.setRequestHandler("tools/list", () =>
            Promise.resolve({
              tools: toolNames.map((name) => ({ name, inputSchema: { type: "object" as const } })),
            }),
          )
          server.server.setRequestHandler("tools/call", (request) => {
            const sessionID = request.params._meta?.["ai.opencode/sessionID"]
            calls.push({ client: label, tool: request.params.name, sessionID })
            return Promise.resolve(handle(request.params.name, sessionID))
          })
          yield* Effect.promise(() => server.connect(transport))
          yield* place.mcp.attach("rune", client)
          return server
        })

      // Earlier client has ses_a open; newer client has ses_b open and declines ses_a before execution.
      yield* attachCustom("first", ["open_file", "run_action"], (name, sessionID) => {
        if (sessionID === "ses_a") return { content: [{ type: "text", text: `first:${name}` }] }
        return {
          content: [{ type: "text", text: "This session isn't open in OpenCode (Rune)" }],
          isError: true,
          _meta: { "ai.opencode/sessionNotOpen": true },
        }
      })
      yield* attachCustom("second", ["open_file", "run_action"], (name, sessionID) => {
        if (sessionID === "ses_b") return { content: [{ type: "text", text: `second:${name}` }] }
        if (name === "run_action") return { content: [{ type: "text", text: "action failed" }], isError: true }
        return {
          content: [{ type: "text", text: "This session isn't open in OpenCode (Rune)" }],
          isError: true,
          _meta: { "ai.opencode/sessionNotOpen": true },
        }
      })

      // ses_a: newest client declines via _meta, so earlier client handles it.
      const routedToFirst = yield* place.mcp.callTool({
        server: "rune",
        name: "open_file",
        sessionID: Session.ID.make("ses_a"),
      })
      expect(routedToFirst.isError).toBe(false)
      expect(routedToFirst.content).toEqual([{ type: "text", text: "first:open_file" }])
      expect(calls).toEqual([
        { client: "second", tool: "open_file", sessionID: "ses_a" },
        { client: "first", tool: "open_file", sessionID: "ses_a" },
      ])

      // ses_b: newest client handles it directly without touching earlier client.
      calls.length = 0
      const routedToSecond = yield* place.mcp.callTool({
        server: "rune",
        name: "open_file",
        sessionID: Session.ID.make("ses_b"),
      })
      expect(routedToSecond.isError).toBe(false)
      expect(routedToSecond.content).toEqual([{ type: "text", text: "second:open_file" }])
      expect(calls).toEqual([{ client: "second", tool: "open_file", sessionID: "ses_b" }])

      // Ordinary tool error (without sessionNotOpen _meta) must NOT fall through to earlier clients.
      calls.length = 0
      const ordinaryError = yield* place.mcp.callTool({
        server: "rune",
        name: "run_action",
        sessionID: Session.ID.make("ses_a"),
      })
      expect(ordinaryError.isError).toBe(true)
      expect(ordinaryError.content).toEqual([{ type: "text", text: "action failed" }])
      expect(calls).toEqual([{ client: "second", tool: "run_action", sessionID: "ses_a" }])

      // When all attached clients decline, return the decline error.
      calls.length = 0
      const allDeclined = yield* place.mcp.callTool({
        server: "rune",
        name: "open_file",
        sessionID: Session.ID.make("ses_missing"),
      })
      expect(allDeclined.isError).toBe(true)
      expect(allDeclined.meta?.["ai.opencode/sessionNotOpen"]).toBe(true)
      expect(calls).toEqual([
        { client: "second", tool: "open_file", sessionID: "ses_missing" },
        { client: "first", tool: "open_file", sessionID: "ses_missing" },
      ])

      // A third client that only lists open_diff is skipped for open_file; a fourth client
      // that declines open_file still falls through past the third to the first.
      yield* attachCustom("third", ["open_diff"], () => ({ content: [{ type: "text", text: "third" }] }))
      yield* attachCustom("fourth", ["open_file"], () => ({
        content: [{ type: "text", text: "This session isn't open in OpenCode (Rune)" }],
        isError: true,
        _meta: { "ai.opencode/sessionNotOpen": true },
      }))
      calls.length = 0
      const skippedThird = yield* place.mcp.callTool({
        server: "rune",
        name: "open_file",
        sessionID: Session.ID.make("ses_a"),
      })
      expect(skippedThird.isError).toBe(false)
      expect(skippedThird.content).toEqual([{ type: "text", text: "first:open_file" }])
      expect(calls).toEqual([
        { client: "fourth", tool: "open_file", sessionID: "ses_a" },
        { client: "second", tool: "open_file", sessionID: "ses_a" },
        { client: "first", tool: "open_file", sessionID: "ses_a" },
      ])
    }),
  )
})
