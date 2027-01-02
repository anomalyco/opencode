import { Client, InMemoryTransport } from "@modelcontextprotocol/client"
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
import { describe, expect, spyOn } from "bun:test"
import { Context, Effect, Exit, Fiber, Layer, Scope } from "effect"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { TestClock } from "effect/testing"
import { existsSync } from "node:fs"
import path from "node:path"
import { FakeClaude } from "./lib/fake-claude"
import { FakeIO } from "./lib/fake-io"
import { eventually, waitUntil } from "../../../lib/eventually"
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
// The first `stuck` claudes never answer.
const fakeServe = (reply: CallToolResult = found, stuck = 0) => {
  const starts: { readonly server: StdioServerParameters; readonly exit: () => Promise<void>; closed: boolean }[] = []
  const calls: unknown[] = []
  const transport = async (server: StdioServerParameters) => {
    const [client, transport] = InMemoryTransport.createLinkedPair()
    const claude = new McpServer({ name: "claude", version: "1" }, { capabilities: { tools: {} } })
    claude.server.setRequestHandler("tools/call", (request) => {
      calls.push(request.params)
      return starts.indexOf(start) < stuck ? new Promise<CallToolResult>(() => {}) : reply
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
      // Older Claude Code versions reject any other argument
      expect(claude.calls[0]).toEqual({ name: "WebSearch", arguments: { query: "Node.js release schedule" } })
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

  it.effect("replaces a claude that stops answering, once", () =>
    Effect.gen(function* () {
      const search = yield* ClaudeWebSearch.Service
      const claude = fakeServe(found, 1)
      const launch = { executable: FakeIO.EXECUTABLE, io: claude.io }
      const first = yield* search.search(launch, "first").pipe(Effect.flip, Effect.forkChild)
      yield* waitUntil(Effect.sync(() => claude.calls.length === 1))
      yield* TestClock.adjust("30 seconds")
      const second = yield* search.search(launch, "second").pipe(Effect.flip, Effect.forkChild)
      yield* waitUntil(Effect.sync(() => claude.calls.length === 2))
      yield* TestClock.adjust("30 seconds")
      yield* Fiber.join(first)
      yield* search.search(launch, "third")
      // Times out on the old claude, which must not drop the new one
      yield* TestClock.adjust("30 seconds")
      yield* Fiber.join(second)
      yield* search.search(launch, "fourth")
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

  it.effect("retries after a failed startup instead of caching the error", () =>
    Effect.gen(function* () {
      const search = yield* ClaudeWebSearch.Service
      const claude = fakeServe()
      const state = { attempts: 0 }
      const io = FakeIO.make({
        claude: FakeClaude.make([], { probes: true }),
        transport: async (server) => {
          state.attempts++
          if (state.attempts === 1) throw new Error("spawn ENOENT")
          return claude.io.transport(server)
        },
      })
      const launch = { executable: FakeIO.EXECUTABLE, io }
      yield* search.search(launch, "first").pipe(Effect.flip)
      yield* search.search(launch, "second")
      expect(state.attempts).toBe(2)
      expect(claude.starts).toHaveLength(1)
    }),
  )

  it.effect("times out a hung startup and lets the next search start a fresh claude", () =>
    Effect.gen(function* () {
      const search = yield* ClaudeWebSearch.Service
      const claude = fakeServe()
      const state = { attempts: 0 }
      const io = FakeIO.make({
        claude: FakeClaude.make([], { probes: true }),
        transport: async (server) => {
          state.attempts++
          if (state.attempts === 1) return new Promise(() => {})
          return claude.io.transport(server)
        },
      })
      const launch = { executable: FakeIO.EXECUTABLE, io }
      const first = yield* search.search(launch, "first").pipe(Effect.flip, Effect.forkChild)
      yield* waitUntil(Effect.sync(() => state.attempts === 1))
      yield* TestClock.adjust("1 minute")
      yield* Fiber.join(first)
      yield* search.search(launch, "second")
      expect(state.attempts).toBe(2)
      expect(claude.starts).toHaveLength(1)
    }),
  )

  it.effect("does not drop a replacement claude when an idle-evicted one finishes closing", () =>
    Effect.gen(function* () {
      const search = yield* ClaudeWebSearch.Service
      const claude = fakeServe()
      const state: { release?: () => void; closing: boolean; done: boolean } = { closing: false, done: false }
      const io = FakeIO.make({
        claude: FakeClaude.make([], { probes: true }),
        transport: async (server) => {
          const inner = await claude.io.transport(server)
          if (claude.starts.length !== 1) return inner
          const original = inner.close.bind(inner)
          inner.close = () => {
            inner.close = original
            return new Promise<void>((resolve) => {
              state.closing = true
              state.release = () => {
                void original().then(() => {
                  state.done = true
                  resolve()
                })
              }
            })
          }
          return inner
        },
      })
      const launch = { executable: FakeIO.EXECUTABLE, io }
      yield* search.search(launch, "first")
      const evict = yield* TestClock.adjust("5 minutes").pipe(Effect.forkChild)
      yield* waitUntil(Effect.sync(() => state.closing))
      yield* search.search(launch, "second")
      expect(claude.starts).toHaveLength(2)
      state.release!()
      yield* waitUntil(Effect.sync(() => state.done))
      yield* Fiber.join(evict)
      yield* TestClock.adjust(0)
      yield* search.search(launch, "third")
      expect(claude.starts).toHaveLength(2)
    }),
  )

  it.effect("does not deadlock when all waiters cancel before startup fails", () =>
    Effect.gen(function* () {
      const search = yield* ClaudeWebSearch.Service
      const claude = fakeServe()
      const state: { attempts: number; fail?: (error: Error) => void; closeFiber?: Fiber.Fiber<unknown, unknown> } = {
        attempts: 0,
      }
      const closeSpy = spyOn(Client.prototype, "close").mockImplementation(async function (this: Client) {
        state.closeFiber = Fiber.getCurrent()
      })
      yield* Effect.addFinalizer(() => Effect.sync(() => closeSpy.mockRestore()))
      const io = FakeIO.make({
        claude: FakeClaude.make([], { probes: true }),
        transport: async (server) => {
          state.attempts++
          if (state.attempts === 1) {
            return new Promise((_resolve, reject) => {
              state.fail = reject
            })
          }
          return claude.io.transport(server)
        },
      })
      const launch = { executable: FakeIO.EXECUTABLE, io }
      const waiter = yield* search.search(launch, "first").pipe(Effect.forkChild)
      yield* waitUntil(Effect.sync(() => state.fail !== undefined))
      yield* Fiber.interrupt(waiter)
      state.fail!(new Error("spawn ENOENT"))
      yield* waitUntil(Effect.sync(() => state.closeFiber?.pollUnsafe() !== undefined))
      closeSpy.mockRestore()
      yield* search.search(launch, "second")
      expect(state.attempts).toBe(2)
      expect(claude.starts).toHaveLength(1)
    }),
  )
  it.effect("closes a transport that resolves after startup times out", () =>
    Effect.gen(function* () {
      const search = yield* ClaudeWebSearch.Service
      const claude = fakeServe()
      const state: {
        attempts: number
        resolve?: () => void
        closed: boolean
        started: boolean
      } = {
        attempts: 0,
        closed: false,
        started: false,
      }
      const io = FakeIO.make({
        claude: FakeClaude.make([], { probes: true }),
        transport: async (server) => {
          state.attempts++
          if (state.attempts === 1) {
            const inner = await claude.io.transport(server)
            const origStart = inner.start.bind(inner)
            inner.start = async () => {
              state.started = true
              return origStart()
            }
            const origClose = inner.close.bind(inner)
            inner.close = async () => {
              state.closed = true
              inner.close = origClose
              return origClose()
            }
            return new Promise((resolve) => {
              state.resolve = () => resolve(inner)
            })
          }
          return claude.io.transport(server)
        },
      })
      const launch = { executable: FakeIO.EXECUTABLE, io }
      const first = yield* search.search(launch, "first").pipe(Effect.flip, Effect.forkChild)
      yield* waitUntil(Effect.sync(() => state.resolve !== undefined))
      yield* TestClock.adjust("1 minute")
      yield* Fiber.join(first)
      state.resolve!()
      yield* waitUntil(Effect.sync(() => state.closed))
      expect(state.started).toBe(false)
      expect(state.closed).toBe(true)
    }),
  )

  it.effect("ignores a rejecting client.close on shutdown", () =>
    Effect.gen(function* () {
      const claude = fakeServe()
      const state = { closed: false }
      const io = FakeIO.make({
        claude: FakeClaude.make([], { probes: true }),
        transport: async (server) => {
          const inner = await claude.io.transport(server)
          inner.close = async () => {
            state.closed = true
            throw new Error("close failed")
          }
          return inner
        },
      })
      const scope = yield* Scope.make()
      const services = yield* Layer.buildWithScope(Layer.fresh(LayerNode.compile(ClaudeWebSearch.node)), scope)
      const search = Context.get(services, ClaudeWebSearch.Service)
      yield* search.search({ executable: FakeIO.EXECUTABLE, io }, "first")
      const exit = yield* Scope.close(scope, Exit.void).pipe(Effect.exit)
      expect(state.closed).toBe(true)
      expect(Exit.isSuccess(exit)).toBe(true)
    }),
  )

  it.live("searches in the active account's folder when no configDir is set, and follows a switch", () =>
    Effect.gen(function* () {
      const personal = path.resolve("/accounts/personal")
      const work = path.resolve("/accounts/work")
      const claude = fakeServe()
      yield* addPlugin(claude.io)
      const credentials = yield* Credential.Service
      const account = (configDir: string) =>
        credentials.create({
          integrationID,
          value: Credential.External.make({
            type: "external",
            methodID: Integration.MethodID.make(ClaudeIntegration.METHOD_ID),
            metadata: { [ClaudeProvider.CONFIG_DIR_KEY]: configDir },
          }),
        })
      const first = yield* account(personal)
      // The newest account is the active one
      yield* account(work)
      yield* eventually(offered, (offered) => offered)
      yield* query
      expect(claude.starts.map((start) => start.server.env?.CLAUDE_CONFIG_DIR)).toEqual([work])

      // Searches share one claude, so a switch must start another in the new account's folder
      yield* credentials.activate(first.id)
      yield* query
      expect(claude.starts.map((start) => start.server.env?.CLAUDE_CONFIG_DIR)).toEqual([work, personal])
    }),
  )
})
