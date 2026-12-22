import { InMemoryTransport } from "@modelcontextprotocol/client"
import type { StdioServerParameters } from "@modelcontextprotocol/client/stdio"
import { type CallToolResult, McpServer } from "@modelcontextprotocol/server"
import { Credential } from "@opencode/core/credential"
import { Integration } from "@opencode/core/integration"
import { KV } from "@opencode/core/kv"
import { Plugin } from "@opencode/core/plugin"
import { PluginHost } from "@opencode/core/plugin/host"
import { ClaudeAccounts } from "@opencode/core/plugin/provider/claude-agent/claude/accounts"
import type { ClaudeIO } from "@opencode/core/plugin/provider/claude-agent/claude/io"
import { ClaudeProbe } from "@opencode/core/plugin/provider/claude-agent/claude/probe"
import { ClaudeSessions } from "@opencode/core/plugin/provider/claude-agent/claude/sessions"
import { ClaudeWebSearch } from "@opencode/core/plugin/provider/claude-agent/claude/websearch"
import { ID, make } from "@opencode/core/plugin/provider/claude-agent/index"
import { ClaudeIntegration } from "@opencode/core/plugin/provider/claude-agent/integration"
import { ClaudeProvider } from "@opencode/core/plugin/provider/claude-agent/provider"
import { WebSearchMcp } from "@opencode/core/plugin/websearch/mcp"
import { Provider } from "@opencode/core/provider"
import { WebSearch } from "@opencode/core/websearch"
import { Global } from "@opencode/util/global"
import { describe, expect } from "bun:test"
import { Effect } from "effect"
import { TestClock } from "effect/testing"
import { existsSync } from "node:fs"
import path from "node:path"
import { FakeClaude } from "./lib/fake-claude"
import { FakeIO } from "./lib/fake-io"
import { eventually } from "../../../lib/eventually"
import { testEffect } from "../../../lib/effect"
import { PluginTestLayer } from "../../fixture"

const it = testEffect(PluginTestLayer)
const integrationID = Integration.ID.make(ClaudeProvider.ID)
const providerID = WebSearch.ID.make(ClaudeProvider.ID)

const addPlugin = Effect.fn(function* (io: ClaudeIO.Interface) {
  const registry = ClaudeSessions.registry()
  yield* Effect.addFinalizer(() => registry.close())
  const host = yield* PluginHost.make(yield* Plugin.Service, ID)
  yield* make(io, registry).effect(host)
})

const connect = Effect.gen(function* () {
  const credentials = yield* Credential.Service
  return yield* credentials.create({
    integrationID,
    value: Credential.External.make({
      type: "external",
      methodID: Integration.MethodID.make(ClaudeIntegration.METHOD_ID),
    }),
  })
})

const offered = Effect.gen(function* () {
  const websearch = yield* WebSearch.Service
  return (yield* websearch.providers()).some((provider) => provider.id === providerID)
})

const settings = Effect.fn(function* (value: Record<string, unknown>) {
  const providers = yield* Provider.Service
  yield* providers.transform((editor) => {
    editor.update(ClaudeProvider.ID, (provider) => {
      provider.settings = value
    })
  })
})

const query = Effect.gen(function* () {
  const websearch = yield* WebSearch.Service
  return yield* websearch.query({ query: "Node.js release schedule", providerID })
})

// Stands in for `claude mcp serve`. Records every start and answers searches with `reply`.
const fakeServe = (reply: CallToolResult = found, properties: Record<string, {}> = { query: {}, mode: {} }) => {
  const starts: { readonly server: StdioServerParameters; readonly exit: () => Promise<void>; closed: boolean }[] = []
  const calls: unknown[] = []
  const transport = async (server: StdioServerParameters) => {
    const [client, transport] = InMemoryTransport.createLinkedPair()
    const claude = new McpServer({ name: "claude", version: "1" }, { capabilities: { tools: {} } })
    claude.server.setRequestHandler("tools/list", () => ({
      tools: [{ name: "WebSearch", inputSchema: { type: "object" as const, properties } }],
    }))
    claude.server.setRequestHandler("tools/call", (request) => {
      calls.push(request.params)
      return reply
    })
    const start = { server, exit: () => claude.close(), closed: false }
    claude.server.onclose = () => (start.closed = true)
    await claude.connect(transport)
    starts.push(start)
    return client
  }
  return { starts, calls, io: FakeIO.make({ claude: FakeClaude.make([], { probes: true }), transport }) }
}

const found: CallToolResult = {
  content: [
    {
      type: "text",
      text: JSON.stringify({
        results: [
          { content: [{ title: "Releases", url: "https://nodejs.org/releases" }] },
          "Node.js 24 is the current LTS.",
        ],
      }),
    },
  ],
}

describe("Claude Agent web search", () => {
  it.live("is offered only while connected, and runs every search in one claude", () =>
    Effect.gen(function* () {
      const claude = fakeServe()
      yield* addPlugin(claude.io)
      yield* settings({ baseURL: "https://gateway.example" })
      expect(yield* offered).toBe(false)

      const credential = yield* connect
      yield* eventually(offered, (offered) => offered)
      const [first] = yield* Effect.all([query, query], { concurrency: "unbounded" })
      expect(first.results).toEqual([
        {
          url: "https://nodejs.org/releases",
          title: "Summary of all results below, written by Claude (top source: Releases)",
          content: "Node.js 24 is the current LTS.",
          time: {},
        },
      ])
      expect(claude.starts).toHaveLength(1)
      // Claude Code lists every file in its folder on startup, so a shared one like the temp folder makes searches slow
      const folder = path.join(Global.Path.cache, "claude-websearch")
      expect(existsSync(folder)).toBe(true)
      expect(claude.starts[0]?.server).toMatchObject({
        args: ["--setting-sources=", "mcp", "serve"],
        cwd: folder,
        // Searches go through the same connection as chats
        env: { ANTHROPIC_BASE_URL: "https://gateway.example", ANTHROPIC_MODEL: "haiku" },
      })

      const credentials = yield* Credential.Service
      yield* credentials.remove(credential.id)
      yield* eventually(offered, (offered) => !offered)
    }),
  )

  it.live("searches on the account folder chats used last", () =>
    Effect.gen(function* () {
      const a = path.resolve("/accounts/a")
      const b = path.resolve("/accounts/b")
      yield* PluginHost.storage(yield* KV.Service, ID).set(ClaudeAccounts.LAST, b)
      const claude = fakeServe()
      yield* addPlugin(claude.io)
      yield* settings({ configDir: [a, b] })
      yield* connect
      yield* eventually(offered, (offered) => offered)
      yield* query
      expect(claude.starts[0]?.server.env?.CLAUDE_CONFIG_DIR).toBe(b)
    }),
  )

  it.live("asks for the standard search only where Claude Code has one", () =>
    Effect.gen(function* () {
      const search = yield* ClaudeWebSearch.Service
      const current = fakeServe()
      const older = fakeServe(found, { query: {} })
      yield* search.search({ executable: FakeIO.EXECUTABLE, io: current.io }, "first")
      yield* search.search({ executable: FakeIO.EXECUTABLE, io: older.io }, "first")
      expect(current.calls).toEqual([{ name: "WebSearch", arguments: { query: "first", mode: "standard" } }])
      expect(older.calls).toEqual([{ name: "WebSearch", arguments: { query: "first" } }])
    }),
  )

  it.live("starts another claude after one exits", () =>
    Effect.gen(function* () {
      const search = yield* ClaudeWebSearch.Service
      const claude = fakeServe()
      const launch = { executable: FakeIO.EXECUTABLE, io: claude.io }
      yield* search.search(launch, "first")
      yield* Effect.promise(() => claude.starts[0]!.exit())
      yield* search.search(launch, "second")
      expect(claude.starts).toHaveLength(2)
    }),
  )

  it.effect("closes claude after 5 minutes without a search", () =>
    Effect.gen(function* () {
      const search = yield* ClaudeWebSearch.Service
      const claude = fakeServe()
      yield* search.search({ executable: FakeIO.EXECUTABLE, io: claude.io }, "first")
      yield* TestClock.adjust("4 minutes")
      expect(claude.starts[0]?.closed).toBe(false)
      yield* TestClock.adjust("1 minute")
      expect(claude.starts[0]?.closed).toBe(true)
    }),
  )

  it.live("says how to log in", () =>
    Effect.gen(function* () {
      const search = yield* ClaudeWebSearch.Service
      const claude = fakeServe({
        isError: true,
        content: [{ type: "text", text: "Not logged in · Please run /login" }],
      })
      const launch = {
        executable: FakeIO.EXECUTABLE,
        io: claude.io,
        connection: { CLAUDE_CONFIG_DIR: "/accounts/b" },
      }
      const error = yield* search.search(launch, "first").pipe(Effect.flip)
      expect(error).toEqual(new WebSearchMcp.ToolError({ message: ClaudeProbe.loginMessage("/accounts/b") }))
    }),
  )
})
