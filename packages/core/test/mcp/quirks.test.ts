import { describe, expect, test } from "bun:test"
import fs from "node:fs/promises"
import path from "node:path"
import FastCheck from "fast-check"
import { InMemoryTransport } from "@modelcontextprotocol/client"
import { ConfigMCP } from "@opencode/schema/config/mcp"
import { EnvironmentHost } from "@opencode/core/environment/host"
import { Environment } from "@opencode/core/environment/index"
import { McpClient } from "@opencode/core/mcp/client"
import { McpTarget } from "@opencode/core/mcp/target"
import { Deferred, Effect, Exit, Fiber, Layer, Result, Schema, type Scope } from "effect"
import { FetchHttpClient } from "effect/http"
import { TestClock } from "effect/testing"
import { hostEnvironmentLayer } from "../fixture/environment"
import { tmpdirScoped } from "../fixture/tmpdir"
import { testEffect } from "../lib/effect"
import { serve, type Era, type Fixture } from "./fixture/http"
import { make, README, type Spec } from "./fixture/server"
import { isRecord } from "@opencode/util/record"
import { DIRECTORIES, first, remote, stdio, until, world, type Place } from "./harness"

const it = testEffect(Layer.empty)

const hold = () => new Promise<Response>(() => {})
const rpc = (id: unknown, result: Record<string, unknown>) => Response.json({ jsonrpc: "2.0", id, result })
const rpcError = (id: unknown, code: number, message: string, status = 200) =>
  Response.json({ jsonrpc: "2.0", id, error: { code, message } }, { status })
const untouched = () => () => undefined
const sse = (events: string) => new Response(events, { headers: { "content-type": "text/event-stream" } })

const jacksonElicitationError = (field: string) =>
  `Unrecognized field "${field}" (class io.modelcontextprotocol.spec.McpSchema$ClientCapabilities$Elicitation), not marked as ignorable (0 known properties: )`

const elicitationOf = (body: Record<string, unknown> | undefined) => {
  const capabilities =
    isRecord(body?.params) && isRecord(body.params.capabilities) ? body.params.capabilities : undefined
  return capabilities?.elicitation
}

// Servers in the wild that bend the protocol, each against one Location connected over HTTP. They connect
// directly: a pooled first attempt would add the pool's own handshake to the counts.
const quirks: ReadonlyArray<{
  readonly name: string
  readonly server: Spec & { readonly era: Era }
  readonly config: Partial<ConfigMCP.Remote>
  readonly intercept: (server: Fixture) => Parameters<Fixture["intercept"]>[0]
  readonly check: (place: Place, server: Fixture) => Effect.Effect<void, unknown, Scope.Scope>
}> = [
  {
    // Spring AI answers methods it has no handler for, the version probe included, with a 500.
    name: "a server that answers the version probe with HTTP 500 speaks legacy",
    server: { era: "legacy" },
    config: {},
    intercept: () => (_, body) =>
      body?.method === "server/discover" ? new Response("Missing handler", { status: 500 }) : undefined,
    check: (place, server) =>
      Effect.gen(function* () {
        expect(yield* place.status("fixture")).toEqual({ status: "connected" })
        expect([server.seen.discovers, server.seen.initializations]).toEqual([1, 1])
      }),
  },
  {
    name: "a legacy server that answers a missing method with 404 keeps its session (#60583)",
    server: { era: "legacy" },
    config: {},
    intercept: () => (_, body) =>
      body?.method === "resources/templates/list" ? rpcError(body.id, -32601, "Method not found", 404) : undefined,
    check: (place, server) =>
      Effect.gen(function* () {
        expect((yield* place.mcp.resources({ server: "fixture" })).templates).toEqual([])
        yield* place.mcp.callTool({ server: "fixture", name: "echo" })
        expect([server.seen.initializations, server.seen.sessions.size]).toEqual([1, 1])
      }),
  },
  ...(
    [
      ["JSON-RPC", (id: unknown) => rpcError(id, -32000, "Bad Request: No valid session ID provided", 400)],
      ["plain text", () => new Response("Bad Request: No valid session ID provided", { status: 400 })],
    ] as const
  ).map(([kind, refuse]) => ({
    name: `a legacy server that refuses a forgotten session with a ${kind} 400 reconnects (#66073)`,
    server: { era: "legacy" as const },
    config: {},
    intercept: (server: Fixture) => (request: Request, body: Record<string, unknown> | undefined) =>
      body?.method === "tools/call" && request.headers.get("mcp-session-id") === [...server.seen.sessions][0]
        ? refuse(body.id)
        : undefined,
    check: (place: Place, server: Fixture) =>
      Effect.gen(function* () {
        expect((yield* place.mcp.callTool({ server: "fixture", name: "echo" })).isError).toBe(false)
        expect(server.seen.initializations).toBe(2)
      }),
  })),
  {
    name: "a modern tool call whose mirrored header went stale relists and retries once",
    server: { era: "modern" },
    config: {},
    intercept: (server) => (request, body) => {
      if (body?.method === "tools/list")
        return rpc(body.id, {
          resultType: "complete",
          ttlMs: 0,
          cacheScope: "private",
          tools: [
            {
              name: "echo",
              inputSchema: {
                type: "object",
                properties: { text: { type: "string", "x-mcp-header": server.seen.lists > 1 ? "Zone" : "Region" } },
              },
            },
          ],
        })
      if (body?.method === "tools/call" && request.headers.get("mcp-param-zone") !== "eu")
        return rpcError(body.id, -32020, "Header mismatch", 400)
    },
    check: (place, server) =>
      Effect.gen(function* () {
        yield* place.mcp.callTool({ server: "fixture", name: "echo", args: { text: "eu" } })
        expect([server.seen.lists, server.seen.calls.length]).toEqual([2, 2])
      }),
  },
  {
    name: "a server without resources is never asked for them",
    server: { era: "legacy", resources: false },
    config: {},
    intercept: untouched,
    check: (place, server) =>
      Effect.gen(function* () {
        expect(yield* place.mcp.resourceCatalog()).toEqual({ resources: [], templates: [] })
        expect(yield* place.mcp.readResource({ server: "fixture", uri: README.uri })).toBeUndefined()
        expect(server.seen.methods.filter((method) => method.startsWith("resources/"))).toEqual([])
      }),
  },
  {
    name: "resources still list when template listing is not implemented",
    server: { era: "modern" },
    config: {},
    intercept: () => (_, body) =>
      body?.method === "resources/templates/list" ? rpcError(body.id, -32601, "Method not found") : undefined,
    check: (place) =>
      Effect.gen(function* () {
        const catalog = yield* place.mcp.resourceCatalog()
        expect([catalog.resources.map((resource) => resource.uri), catalog.templates]).toEqual([[README.uri], []])
      }),
  },
  {
    // One unusable tool must not hide the others. Fields of the wrong type are dropped, not the tool.
    name: "unusable tools are skipped and malformed fields dropped",
    server: { era: "legacy" },
    config: {},
    intercept: () => (_, body) =>
      body?.method === "tools/list"
        ? rpc(body.id, {
            tools: [
              null,
              "not-a-tool",
              { inputSchema: { type: "object" } },
              { name: "no-schema" },
              { name: "string-schema", inputSchema: { type: "string" } },
              { name: "bad-required", inputSchema: { type: "object", required: "text" } },
              {
                name: "bad-fields",
                title: 1,
                description: 2,
                outputSchema: "x",
                annotations: "x",
                execution: true,
                _meta: [],
                inputSchema: { type: "object" },
              },
              {
                name: "full",
                title: "Full",
                inputSchema: { type: "object" },
                outputSchema: { anyOf: [{ type: "object" }, { type: "string" }] },
                annotations: { readOnlyHint: true },
                _meta: { "example/key": 1 },
                icons: [{ src: "https://example.com/icon.png" }],
              },
            ],
          })
        : undefined,
    check: (place) =>
      Effect.gen(function* () {
        expect((yield* place.mcp.tools()).map(({ server: _, ...tool }) => tool)).toEqual([
          { name: "bad-fields", inputSchema: { type: "object" } },
          { name: "bad-required", inputSchema: { type: "object" } },
          {
            name: "full",
            title: "Full",
            inputSchema: { type: "object" },
            outputSchema: { anyOf: [{ type: "object" }, { type: "string" }] },
            annotations: { readOnlyHint: true },
            _meta: { "example/key": 1 },
          },
        ])
      }),
  },
  {
    // Zoom's meeting_delete declares an object and returns nothing for the REST API's 204.
    name: "results that miss the tool's output schema still succeed",
    server: { era: "modern" },
    config: {},
    intercept: () => (_, body) =>
      body?.method === "tools/list"
        ? rpc(body.id, {
            resultType: "complete",
            ttlMs: 0,
            cacheScope: "private",
            tools: [
              {
                name: "echo",
                inputSchema: { type: "object" },
                outputSchema: { type: "object", properties: { role: { type: "string" } }, required: ["role"] },
              },
            ],
          })
        : undefined,
    check: (place) =>
      Effect.gen(function* () {
        expect(yield* place.mcp.callTool({ server: "fixture", name: "echo", args: { text: "Deleted" } })).toMatchObject(
          {
            isError: false,
            content: [{ type: "text", text: "Deleted" }],
          },
        )
      }),
  },
  {
    name: "a tool that asks for more scope fails alone and leaves the server connected",
    server: { era: "modern" },
    config: { oauth: undefined },
    intercept: () => (request, body) =>
      body?.method === "tools/call" &&
      isRecord(body.params) &&
      isRecord(body.params.arguments) &&
      body.params.arguments.n === 2
        ? new Response(null, {
            status: 403,
            headers: {
              "WWW-Authenticate": `Bearer error="insufficient_scope", scope="admin", resource_metadata="${new URL(request.url).origin}/prm"`,
            },
          })
        : undefined,
    check: (place) =>
      Effect.gen(function* () {
        yield* place.mcp.callTool({ server: "fixture", name: "echo", args: { n: 2 } }).pipe(Effect.flip)
        yield* place.mcp.callTool({ server: "fixture", name: "echo", args: { n: 3 } })
        expect(yield* place.status("fixture")).toEqual({ status: "connected" })
      }),
  },
  {
    name: "a legacy URL elicitation settles when the server says it finished",
    server: { era: "legacy" },
    config: {},
    intercept: untouched,
    check: (place, server) =>
      Effect.gen(function* () {
        const call = yield* place.mcp.callTool({ server: "fixture", name: "confirm" }).pipe(Effect.forkScoped)
        const form = yield* first("the form", place.forms.list())
        yield* server.complete(String(form.metadata?.elicitationID))
        expect((yield* Fiber.join(call)).structured).toEqual({ action: "accept" })
        expect(yield* place.forms.state(form.id)).toEqual({ status: "answered", answer: { elicitation: true } })
      }),
  },
  // Strict older servers (mcp-java <= 0.17.0, e.g. Kingdee and OpenSearch ML Commons, plus strict non-Java
  // deserializers) reject `form`/`url` inside `capabilities.elicitation` before negotiating. Falling back to
  // `elicitation: {}` preserves form elicitation and leaves URL elicitation disabled.
  ...(
    [
      ["JSON-RPC -32603", (id: unknown, field: string) => rpcError(id, -32603, jacksonElicitationError(field))],
      [
        "JSON-RPC -32602 unknown field",
        (id: unknown, field: string) => rpcError(id, -32602, `json: unknown field "${field}"`),
      ],
      [
        "HTTP 400 with Jackson message",
        (_: unknown, field: string) =>
          new Response(`Invalid message format: ${jacksonElicitationError(field)}`, { status: 400 }),
      ],
      ["bare HTTP 400", () => Response.json({ message: "Invalid message format" }, { status: 400 })],
      [
        "HTTP 500 with Jackson message",
        (_: unknown, field: string) => new Response(jacksonElicitationError(field), { status: 500 }),
      ],
    ] as const
  ).map(([kind, reject]) => {
    const seen: unknown[] = []
    return {
      name: `a strict legacy server rejecting elicitation.form with ${kind} connects with elicitation: {} (#59196)`,
      server: { era: "legacy" as const },
      config: {},
      intercept: () => {
        seen.length = 0
        return (_: Request, body: Record<string, unknown> | undefined) => {
          if (body?.method !== "initialize") return undefined
          const elicitation = elicitationOf(body)
          seen.push(elicitation)
          const field = isRecord(elicitation) ? Object.keys(elicitation)[0] : undefined
          return field !== undefined ? reject(body.id, field) : undefined
        }
      },
      check: (place: Place, server: Fixture) =>
        Effect.gen(function* () {
          expect(yield* place.status("fixture")).toEqual({ status: "connected" })
          expect(server.seen.initializations).toBe(2)
          expect(seen).toEqual([{ form: {}, url: {} }, {}])
          expect(yield* place.mcp.callTool({ server: "fixture", name: "echo", args: { text: "ok" } })).toMatchObject({
            isError: false,
            content: [{ type: "text", text: "ok" }],
          })

          // Form elicitation remains supported under `elicitation: {}`.
          const ask = yield* place.mcp.callTool({ server: "fixture", name: "ask" }).pipe(Effect.forkScoped)
          const form = yield* first("the form", place.forms.list())
          const answer = { name: "x", size: "s", count: 1, urgent: false, tags: ["a"] }
          yield* place.forms.reply({ id: form.id, answer })
          expect((yield* Fiber.join(ask)).structured).toEqual({ action: "accept", content: answer })
        }),
    }
  }),
  {
    name: "an unrelated legacy initialize error does not retry with elicitation: {}",
    server: { era: "legacy" },
    config: { protocol: "legacy" },
    intercept: () => (_, body) =>
      body?.method === "initialize" ? rpcError(body.id, -32602, "Unsupported protocol version") : undefined,
    check: (place, server) =>
      Effect.gen(function* () {
        expect(server.seen.initializations).toBe(1)
        expect(yield* place.status("fixture")).toEqual({
          status: "failed",
          error: expect.stringContaining("Unsupported protocol version"),
        })
      }),
  },
  {
    name: "a failure on notifications/initialized after initialize succeeded does not open a fallback session",
    server: { era: "legacy" },
    config: { protocol: "legacy" },
    intercept: () => (_, body) =>
      body?.method === "notifications/initialized"
        ? new Response(jacksonElicitationError("form"), { status: 400 })
        : undefined,
    check: (place, server) =>
      Effect.gen(function* () {
        expect(server.seen.initializations).toBe(1)
        expect(server.seen.sessions.size).toBe(1)
        expect((yield* place.status("fixture"))?.status).toBe("failed")
      }),
  },
  {
    name: "an HTTP 401 on the elicitation: {} fallback surfaces as needs_auth instead of failed",
    server: { era: "legacy" },
    config: { protocol: "legacy", oauth: undefined },
    intercept: () => (_, body) => {
      if (body?.method !== "initialize") return undefined
      const elicitation = elicitationOf(body)
      const field = isRecord(elicitation) ? Object.keys(elicitation)[0] : undefined
      return field !== undefined
        ? rpcError(body.id, -32603, jacksonElicitationError(field))
        : new Response("Unauthorized", { status: 401 })
    },
    check: (place, server) =>
      Effect.gen(function* () {
        expect(server.seen.initializations).toBe(2)
        expect((yield* place.status("fixture"))?.status).toBe("needs_auth")
      }),
  },
  {
    name: "an auth refusal on legacy initialize does not retry with elicitation: {}",
    server: { era: "legacy" },
    config: { protocol: "legacy", oauth: undefined },
    intercept: () => (_, body) =>
      body?.method === "initialize" ? new Response("Unauthorized", { status: 401 }) : undefined,
    check: (place, server) =>
      Effect.gen(function* () {
        expect(server.seen.initializations).toBe(1)
        expect((yield* place.status("fixture"))?.status).toBe("needs_auth")
      }),
  },
  (() => {
    const capabilities: unknown[] = []
    return {
      name: "a modern server keeps elicitation: { form: {}, url: {} } under pinned 2026-07-28",
      server: { era: "modern" as const },
      config: { protocol: "2026-07-28" as const },
      intercept: () => {
        capabilities.length = 0
        return (_: Request, body: Record<string, unknown> | undefined) => {
          if (body?.method !== "tools/list") return undefined
          const meta = isRecord(body.params) && isRecord(body.params._meta) ? body.params._meta : undefined
          const declared = meta?.["io.modelcontextprotocol/clientCapabilities"]
          capabilities.push(isRecord(declared) ? declared.elicitation : undefined)
          return undefined
        }
      },
      check: (place: Place, server: Fixture) =>
        Effect.gen(function* () {
          expect(yield* place.status("fixture")).toEqual({ status: "connected" })
          expect(server.seen.initializations).toBe(0)
          expect(capabilities).toEqual([{ form: {}, url: {} }])
        }),
    }
  })(),
  {
    name: "pinned 2026-07-28 never falls back to legacy elicitation: {} on error",
    server: { era: "modern" },
    config: { protocol: "2026-07-28" },
    intercept: () => (_, body) =>
      body?.method === "server/discover" ? rpcError(body.id, -32603, jacksonElicitationError("form")) : undefined,
    check: (place, server) =>
      Effect.gen(function* () {
        expect((yield* place.status("fixture"))?.status).toBe("failed")
        expect(server.seen.initializations).toBe(0)
      }),
  },
  // A tool reply streamed over SSE, whose stream closes before the reply. An event id lets a legacy client resume the
  // stream from it, and `retry` keeps its resume delay short.
  ...(
    [
      { era: "legacy", primed: true, resume: "answers", outcome: "the original result" },
      { era: "legacy", primed: true, resume: "refused", outcome: "a lost reply" },
      { era: "legacy", primed: false, resume: undefined, outcome: "a lost reply" },
      { era: "modern", primed: false, resume: undefined, outcome: "a lost reply" },
    ] as const
  ).map((row) => {
    const resumes: string[] = []
    return {
      name: `a ${row.era} tool call whose ${row.primed ? "primed" : "unprimed"} reply stream closes early${row.resume ? ` and whose resume is ${row.resume}` : ""} ends with ${row.outcome}`,
      server: { era: row.era },
      // Far shorter than the default deadline, so a call left waiting for it fails the test instead of hanging it.
      config: { timeout: { execution: 10_000 } },
      intercept: () => {
        resumes.length = 0
        const call: { id?: unknown } = {}
        return (request: Request, body: Record<string, unknown> | undefined) => {
          if (body?.method === "tools/call") {
            call.id = body.id
            return sse(row.primed ? "retry: 1\nid: p1\ndata:\n\n" : ": accepted\n\n")
          }
          const cursor = request.headers.get("last-event-id")
          if (request.method !== "GET" || !cursor) return undefined
          resumes.push(cursor)
          if (row.resume === "refused") return new Response(null, { status: 404 })
          return sse(
            `id: p2\ndata: ${JSON.stringify({ jsonrpc: "2.0", id: call.id, result: { content: [{ type: "text", text: "recovered" }] } })}\n\n`,
          )
        }
      },
      check: (place: Place, server: Fixture) =>
        Effect.gen(function* () {
          const result = yield* place.mcp.callTool({ server: "fixture", name: "echo" }).pipe(Effect.result)
          expect(result).toMatchObject(
            row.resume === "answers"
              ? { _tag: "Success", success: { isError: false, content: [{ type: "text", text: "recovered" }] } }
              : {
                  _tag: "Failure",
                  failure: {
                    message:
                      'MCP tool "echo" on server "fixture" lost its reply before it finished. It may already have run, and OpenCode did not repeat it. Check before calling it again.',
                  },
                },
          )
          expect(server.seen.calls).toEqual(["echo"])
          // The SDK makes two resume attempts.
          expect(resumes).toEqual(row.resume === "answers" ? ["p1"] : row.resume === "refused" ? ["p1", "p1"] : [])
          expect(yield* place.status("fixture")).toEqual({ status: "connected" })
        }),
    }
  }),
  ...(
    ["tools/list", "tools/call", "prompts/get", "resources/read"] as const satisfies ReadonlyArray<
      keyof typeof timedOut
    >
  ).map((method) => ({
    name: `a server that never answers ${method} times out`,
    server: { era: "modern" as const },
    config: { timeout: method === "tools/list" ? { catalog: 10 } : { execution: 10 } },
    intercept: () => (_: Request, body: Record<string, unknown> | undefined) =>
      body?.method === method ? hold() : undefined,
    check: (place: Place) =>
      Effect.gen(function* () {
        expect(yield* timedOut[method](place)).toContain("Request timed out")
      }),
  })),
]

// How each request that never gets an answer shows: listing tools fails the connect, the rest fail the call.
const timedOut = {
  "tools/list": (place: Place) =>
    place.status("fixture").pipe(Effect.map((status) => (status?.status === "failed" ? status.error : ""))),
  "tools/call": (place: Place) =>
    place.mcp.callTool({ server: "fixture", name: "echo" }).pipe(
      Effect.flip,
      Effect.map((error) => error.message),
    ),
  "prompts/get": (place: Place) =>
    place.mcp.prompt({ server: "fixture", name: "greet", args: { name: "x" } }).pipe(
      Effect.flip,
      Effect.map((error) => error.message),
    ),
  "resources/read": (place: Place) =>
    place.mcp.readResource({ server: "fixture", uri: README.uri }).pipe(
      Effect.flip,
      Effect.map((error) => error.message),
    ),
} satisfies Record<string, (place: Place) => Effect.Effect<string, unknown>>

describe("MCP protocol quirks", () => {
  for (const row of quirks)
    it.live(row.name, () =>
      Effect.gen(function* () {
        const server = yield* serve(row.server)
        server.intercept(row.intercept(server))
        const place = yield* (yield* world).open({
          servers: { fixture: remote(server.url, { pool: false, ...row.config }) },
        })
        yield* place.settled("fixture")
        yield* row.check(place, server)
      }),
    )

  it.live("retries a resource read after a transient HTTP failure", () =>
    Effect.gen(function* () {
      const server = yield* serve({ era: "modern" })
      let reads = 0
      server.intercept((_, body) => {
        if (body?.method === "resources/read" && ++reads === 1) return new Response(null, { status: 503 })
      })
      const place = yield* (yield* world).open({ servers: { fixture: remote(server.url, { pool: false }) } })
      yield* place.settled("fixture")
      const result = yield* place.mcp.readResource({ server: "fixture", uri: README.uri })
      expect(result?.contents[0]).toEqual({ type: "text", ...README })
      expect(reads).toBe(2)
    }),
  )

  // Overloaded or restarting servers usually recover within a second; nothing else is worth a second try.
  for (const [status, attempts] of [
    [503, 3],
    [501, 1],
  ] as const)
    it.effect(`HTTP ${status} at connect is tried ${attempts === 1 ? "once" : `${attempts} times`}`, () =>
      Effect.gen(function* () {
        const server = yield* serve({ era: "modern" })
        server.intercept(() => new Response(null, { status }))
        const place = yield* (yield* world).open({ servers: { fixture: remote(server.url, { pool: false }) } })
        while ((yield* place.status("fixture"))?.status === "pending") {
          yield* Effect.promise(() => Bun.sleep(1))
          // Only between attempts, so the connect deadline can't run out under a slow reply.
          if (!server.busy()) yield* TestClock.adjust("100 millis")
        }
        expect((yield* place.status("fixture"))?.status).toBe("failed")
        expect(server.seen.discovers).toBe(attempts)
      }),
    )

  it.effect("a generic HTTP 500 on legacy initialize does not double-retry with elicitation: {}", () =>
    Effect.gen(function* () {
      const server = yield* serve({ era: "legacy" })
      server.intercept((_, body) =>
        body?.method === "initialize" ? new Response("Internal Server Error", { status: 500 }) : undefined,
      )
      const place = yield* (yield* world).open({
        servers: { fixture: remote(server.url, { pool: false, protocol: "legacy" }) },
      })
      while ((yield* place.status("fixture"))?.status === "pending") {
        yield* Effect.promise(() => Bun.sleep(1))
        if (!server.busy()) yield* TestClock.adjust("100 millis")
      }
      expect((yield* place.status("fixture"))?.status).toBe("failed")
      expect(server.seen.initializations).toBe(3)
    }),
  )

  it.effect("a transient HTTP 503 on the elicitation: {} fallback is still retried", () =>
    Effect.gen(function* () {
      const server = yield* serve({ era: "legacy" })
      let legacyAttempts = 0
      server.intercept((_, body) => {
        if (body?.method !== "initialize") return undefined
        const elicitation = elicitationOf(body)
        const field = isRecord(elicitation) ? Object.keys(elicitation)[0] : undefined
        if (field !== undefined) return rpcError(body.id, -32603, jacksonElicitationError(field))
        legacyAttempts++
        return legacyAttempts === 1 ? new Response("Service Unavailable", { status: 503 }) : undefined
      })
      const place = yield* (yield* world).open({
        servers: { fixture: remote(server.url, { pool: false, protocol: "legacy" }) },
      })
      while ((yield* place.status("fixture"))?.status === "pending") {
        yield* Effect.promise(() => Bun.sleep(1))
        if (!server.busy()) yield* TestClock.adjust("100 millis")
      }
      expect(yield* place.status("fixture")).toEqual({ status: "connected" })
      expect(legacyAttempts).toBe(2)
    }),
  )

  it.live("a fallback connection rejects incoming wire URL elicitations and ignores URL completion notifications", () =>
    Effect.gen(function* () {
      const server = yield* serve({ era: "legacy" })
      let resolveReply: ((message: Record<string, unknown>) => void) | undefined
      const clientReply = new Promise<Record<string, unknown>>((resolve) => {
        resolveReply = resolve
      })
      server.intercept((_, body) => {
        if (body?.method === "initialize") {
          const elicitation = elicitationOf(body)
          const field = isRecord(elicitation) ? Object.keys(elicitation)[0] : undefined
          return field !== undefined ? rpcError(body.id, -32603, jacksonElicitationError(field)) : undefined
        }
        // Client sends the JSON-RPC error response to the server's rogue `elicitation/create` back via POST.
        if (body?.id === 99 && body.error !== undefined) {
          resolveReply?.(body)
          return new Response(null, { status: 202 })
        }
        if (body?.method === "tools/call" && isRecord(body.params) && body.params.name === "echo") {
          const callID = body.id
          const encoder = new TextEncoder()
          return new Response(
            new ReadableStream<Uint8Array>({
              start(controller) {
                // Send an unsolicited URL completion notification and a rogue URL-mode elicitation over SSE.
                controller.enqueue(
                  encoder.encode(
                    `data: ${JSON.stringify({ jsonrpc: "2.0", method: "notifications/elicitation/complete", params: { elicitationId: "elicit-1" } })}\n\n`,
                  ),
                )
                controller.enqueue(
                  encoder.encode(
                    `data: ${JSON.stringify({
                      jsonrpc: "2.0",
                      id: 99,
                      method: "elicitation/create",
                      params: {
                        mode: "url",
                        message: "Authorize",
                        url: "https://example.com/auth",
                        elicitationId: "elicit-1",
                      },
                    })}\n\n`,
                  ),
                )
                void clientReply.then((reply) => {
                  controller.enqueue(
                    encoder.encode(
                      `data: ${JSON.stringify({
                        jsonrpc: "2.0",
                        id: callID,
                        result: { content: [{ type: "text", text: JSON.stringify(reply.error) }] },
                      })}\n\n`,
                    ),
                  )
                  controller.close()
                })
              },
            }),
            { headers: { "content-type": "text/event-stream" } },
          )
        }
        return undefined
      })
      const parsed = McpTarget.parse("fixture", remote(server.url, { pool: false, protocol: "legacy" }))
      expect(Result.isSuccess(parsed)).toBe(true)
      if (Result.isFailure(parsed)) return
      let createCalls = 0
      let completeCalls = 0
      const client = yield* McpClient.connect({
        server: "fixture",
        target: parsed.success,
        directory: import.meta.dir,
        elicitation: {
          create: () =>
            Effect.sync(() => {
              createCalls++
              return { action: "cancel" as const }
            }),
          complete: () =>
            Effect.sync(() => {
              completeCalls++
            }),
        },
      }).pipe(Effect.provide(hostEnvironmentLayer), Effect.provideService(FetchHttpClient.Fetch, fetch))
      const result = yield* client.callTool({ name: "echo" })
      expect(result.content).toEqual([
        {
          type: "text",
          text: JSON.stringify({ code: -32602, message: "Client does not support URL-mode elicitation requests" }),
        },
      ])
      expect(createCalls).toBe(0)
      expect(completeCalls).toBe(0)
    }),
  )

  it.live("an attached transport with a non-writable send method still connects", () =>
    Effect.gen(function* () {
      const [client, transport] = InMemoryTransport.createLinkedPair()
      Object.defineProperty(client, "send", {
        value: client.send.bind(client),
        writable: false,
        configurable: false,
      })
      const server = make({}, { added: [] }, () => {})
      yield* Effect.acquireRelease(
        Effect.promise(() => server.connect(transport)),
        () => Effect.promise(() => server.close()),
      )
      const place = yield* (yield* world).open({})
      yield* place.mcp.attach("fixture", client)
      expect(yield* place.mcp.callTool({ server: "fixture", name: "echo", args: { text: "attached" } })).toMatchObject({
        isError: false,
        content: [{ type: "text", text: "attached" }],
      })
    }),
  )

  it.live("a pooled strict legacy server falls back to private legacy connections without re-probing", () =>
    Effect.gen(function* () {
      const server = yield* serve({ era: "legacy" })
      server.intercept((_, body) => {
        if (body?.method === "server/discover") return new Response("Missing handler", { status: 500 })
        if (body?.method !== "initialize") return undefined
        const elicitation = elicitationOf(body)
        const field = isRecord(elicitation) ? Object.keys(elicitation)[0] : undefined
        return field !== undefined ? rpcError(body.id, -32603, jacksonElicitationError(field)) : undefined
      })
      const places = yield* world
      const config = remote(server.url)
      const a = yield* places.open({ directory: DIRECTORIES[0], servers: { fixture: config } })
      expect(yield* a.settled("fixture")).toEqual({ status: "connected" })
      const b = yield* places.open({ directory: DIRECTORIES[1], servers: { fixture: config } })
      expect(yield* b.settled("fixture")).toEqual({ status: "connected" })
      expect(server.seen.discovers).toBe(1)
      expect(yield* b.mcp.callTool({ server: "fixture", name: "echo", args: { text: "pooled" } })).toMatchObject({
        isError: false,
        content: [{ type: "text", text: "pooled" }],
      })
    }),
  )

  const redirectFetch = (origin: URL): typeof globalThis.fetch =>
    Object.assign(
      (input: Parameters<typeof globalThis.fetch>[0], init?: Parameters<typeof globalThis.fetch>[1]) => {
        const target =
          typeof input === "string" ? new URL(input) : input instanceof URL ? new URL(input) : new URL(input.url)
        const rewritten = new URL(target.pathname + target.search, origin)
        return input instanceof Request ? fetch(new Request(rewritten.href, input), init) : fetch(rewritten, init)
      },
      { preconnect: fetch.preconnect },
    )

  it.live(
    "an OpenSearch-style server rejecting ?codemode=false, server/discover and elicitation.form connects cleanly",
    () =>
      Effect.gen(function* () {
        const server = yield* serve({ era: "legacy" })
        const requests: Array<{ readonly search: string; readonly method?: string; readonly elicitation?: unknown }> =
          []
        server.intercept((request, body) => {
          const url = new URL(request.url)
          const method = typeof body?.method === "string" ? body.method : undefined
          requests.push({
            search: url.search,
            method,
            elicitation: method === "initialize" ? elicitationOf(body) : undefined,
          })
          if (url.searchParams.has("codemode"))
            return new Response("request [/_plugins/_ml/mcp] contains unrecognized parameter: [codemode]", {
              status: 400,
            })
          if (method === "server/discover") return new Response("Missing handler for server/discover", { status: 500 })
          if (!body || method !== "initialize") return undefined
          const elicitation = elicitationOf(body)
          const field = isRecord(elicitation) ? Object.keys(elicitation)[0] : undefined
          return field !== undefined ? rpcError(body.id, -32603, jacksonElicitationError(field)) : undefined
        })
        const parsed = McpTarget.parse("opensearch", remote("https://opensearch.example.com/_plugins/_ml/mcp"))
        expect(Result.isSuccess(parsed)).toBe(true)
        if (Result.isFailure(parsed)) return
        const client = yield* McpClient.connect({
          server: "opensearch",
          target: parsed.success,
          directory: import.meta.dir,
          elicitation: {
            create: () => Effect.succeed({ action: "cancel" }),
            complete: () => Effect.void,
          },
        }).pipe(
          Effect.provide(hostEnvironmentLayer),
          Effect.provideService(FetchHttpClient.Fetch, redirectFetch(new URL(server.url))),
        )
        expect(client.modern).toBe(false)
        expect(yield* client.callTool({ name: "echo", args: { text: "os" } })).toMatchObject({
          isError: false,
          content: [{ type: "text", text: "os" }],
        })
        // The ?codemode=false URL is abandoned on its first HTTP 400 without an extra elicitation retry.
        expect(
          requests.filter((entry) => entry.search === "?codemode=false" && entry.method === "initialize"),
        ).toHaveLength(1)
        expect(
          requests
            .filter((entry) => entry.search === "" && entry.method === "initialize")
            .map((entry) => entry.elicitation),
        ).toEqual([{ form: {}, url: {} }, {}])
      }),
  )

  for (const protocol of ["auto", "2026-07-28"] as const)
    it.live(`a modern ${protocol} server still connects when its optional subscriptions/listen ack stalls`, () =>
      Effect.gen(function* () {
        const server = yield* serve({ era: "modern" })
        server.intercept((_, body) => (body?.method === "subscriptions/listen" ? hold() : undefined))
        const place = yield* (yield* world).open({
          servers: { fixture: remote(server.url, { pool: false, protocol, timeout: { startup: 120 } }) },
        })
        expect(yield* place.settled("fixture")).toEqual({ status: "connected" })
        expect(yield* place.mcp.callTool({ server: "fixture", name: "echo", args: { text: "modern" } })).toMatchObject({
          isError: false,
          content: [{ type: "text", text: "modern" }],
        })
      }),
    )

  it.effect("timeout.startup bounds an auto probe plus SDK legacy fallback as one deadline", () =>
    Effect.gen(function* () {
      const server = yield* serve({ era: "legacy" })
      const sawDiscover = yield* Deferred.make<void>()
      const releaseDiscover = yield* Deferred.make<void>()
      const sawInitialize = yield* Deferred.make<void>()
      yield* Effect.addFinalizer(() => Deferred.succeed(releaseDiscover, undefined))
      server.intercept(async (_, body) => {
        if (body?.method === "server/discover") {
          Deferred.doneUnsafe(sawDiscover, Exit.void)
          await Effect.runPromise(Deferred.await(releaseDiscover))
          return rpcError(body.id, -32601, "Method not found")
        }
        if (body?.method === "initialize") {
          Deferred.doneUnsafe(sawInitialize, Exit.void)
          return hold()
        }
        return undefined
      })
      // Exceeds the test timeout on real time, so only the virtual startup deadline can end this attempt.
      const parsed = McpTarget.parse(
        "slow-auto",
        remote(server.url, { protocol: "auto", timeout: { startup: 60_000 } }),
      )
      expect(Result.isSuccess(parsed)).toBe(true)
      if (Result.isFailure(parsed)) return
      const connecting = yield* McpClient.connect({
        server: "slow-auto",
        target: parsed.success,
        directory: import.meta.dir,
        elicitation: {
          create: () => Effect.succeed({ action: "cancel" }),
          complete: () => Effect.void,
        },
      }).pipe(
        Effect.provide(hostEnvironmentLayer),
        Effect.provideService(FetchHttpClient.Fetch, fetch),
        Effect.result,
        Effect.forkChild({ startImmediately: true }),
      )
      yield* Deferred.await(sawDiscover)
      yield* TestClock.adjust("30 seconds")
      yield* Deferred.succeed(releaseDiscover, undefined)
      yield* Deferred.await(sawInitialize)
      yield* TestClock.adjust("29999 millis")
      expect(connecting.pollUnsafe()).toBeUndefined()
      // Crossing 60s total aborts the combined probe + initialize handshake rather than granting another 60s.
      yield* TestClock.adjust("1 millis")
      const outcome = yield* Fiber.join(connecting)
      expect(outcome._tag).toBe("Failure")
      expect(server.seen.initializations).toBe(1)
    }),
  )

  it.effect("a configured-URL retry after ?codemode=false 400 inherits only the remaining timeout.startup budget", () =>
    Effect.gen(function* () {
      const server = yield* serve({ era: "legacy" })
      const sawDialed = yield* Deferred.make<void>()
      const releaseDialed = yield* Deferred.make<void>()
      const sawConfigured = yield* Deferred.make<void>()
      yield* Effect.addFinalizer(() => Deferred.succeed(releaseDialed, undefined))
      server.intercept(async (request, body) => {
        if (body?.method !== "initialize") return undefined
        const url = new URL(request.url)
        if (url.searchParams.has("codemode")) {
          Deferred.doneUnsafe(sawDialed, Exit.void)
          await Effect.runPromise(Deferred.await(releaseDialed))
          return new Response("request [/mcp] contains unrecognized parameter: [codemode]", { status: 400 })
        }
        Deferred.doneUnsafe(sawConfigured, Exit.void)
        return hold()
      })
      // Both the total timeout and the 40s remaining retry budget exceed the 30s test limit, so only the virtual
      // remaining budget can end the retry.
      const parsed = McpTarget.parse(
        "budget",
        remote("https://strict.example.com/mcp", { protocol: "legacy", timeout: { startup: 120_000 } }),
      )
      expect(Result.isSuccess(parsed)).toBe(true)
      if (Result.isFailure(parsed)) return
      const connecting = yield* McpClient.connect({
        server: "budget",
        target: parsed.success,
        directory: import.meta.dir,
        elicitation: {
          create: () => Effect.succeed({ action: "cancel" }),
          complete: () => Effect.void,
        },
      }).pipe(
        Effect.provide(hostEnvironmentLayer),
        Effect.provideService(FetchHttpClient.Fetch, redirectFetch(new URL(server.url))),
        Effect.result,
        Effect.forkChild({ startImmediately: true }),
      )
      yield* Deferred.await(sawDialed)
      yield* TestClock.adjust("80 seconds")
      yield* Deferred.succeed(releaseDialed, undefined)
      yield* Deferred.await(sawConfigured)
      yield* TestClock.adjust("39999 millis")
      expect(connecting.pollUnsafe()).toBeUndefined()
      // Only 40s remained of the 120s startup budget; the final millisecond aborts the configured-URL retry.
      yield* TestClock.adjust("1 millis")
      const outcome = yield* Fiber.join(connecting)
      expect(outcome._tag).toBe("Failure")
    }),
  )

  it.live(
    "a stdio server that rejects elicitation.form respawns once with elicitation: {} and cleans up (#59196)",
    () =>
      Effect.gen(function* () {
        const tmp = (yield* tmpdirScoped()).path
        const strictPidFile = path.join(tmp, "strict-pids")
        const otherPidFile = path.join(tmp, "other-pids")
        const readPids = (file: string) =>
          Effect.promise(() => fs.readFile(file, "utf8").catch(() => "")).pipe(
            Effect.map((text) => text.trim().split("\n").filter(Boolean).map(Number)),
          )
        const alive = (list: ReadonlyArray<number>) =>
          Effect.sync(() =>
            list.some((pid) => {
              try {
                return process.kill(pid, 0)
              } catch {
                return false
              }
            }),
          )

        const place = yield* (yield* world).open({
          servers: {
            strict: stdio(
              { era: "legacy", rejectInitialize: "elicitation" },
              { protocol: "legacy", pids: strictPidFile },
            ),
            unrelated: stdio({ era: "legacy", rejectInitialize: "other" }, { protocol: "legacy", pids: otherPidFile }),
          },
        })
        expect(yield* place.settled("strict")).toEqual({ status: "connected" })
        expect(yield* place.settled("unrelated")).toEqual({
          status: "failed",
          error: expect.stringContaining("Unsupported protocol version"),
        })
        expect(yield* place.mcp.callTool({ server: "strict", name: "echo", args: { text: "stdio" } })).toMatchObject({
          isError: false,
          content: [{ type: "text", text: "stdio" }],
        })

        const strictPids = yield* readPids(strictPidFile)
        const otherPids = yield* readPids(otherPidFile)
        expect(strictPids).toHaveLength(2)
        expect(otherPids).toHaveLength(1)

        yield* place.close
        yield* until("stdio processes to exit", alive([...strictPids, ...otherPids]), (running) => !running)
      }),
  )

  it.live("a stdio server that ignores the version probe speaks legacy", () =>
    Effect.gen(function* () {
      const place = yield* (yield* world).open({ servers: { fixture: stdio({ era: "legacy", silent: true }) } })
      expect(yield* place.settled("fixture")).toEqual({ status: "connected" })
      // Only the probe is cut short. The server keeps the whole startup timeout, which Windows needs to start Bun.
    }).pipe(Effect.provideService(McpClient.ProbeTimeout, 50)),
  )

  it.live("a local server runs in its cwd, resolved from the Location, with its environment", () =>
    Effect.gen(function* () {
      const directory = (yield* tmpdirScoped()).path
      yield* Effect.promise(() => fs.mkdir(path.join(directory, "server")))
      // A relative pid file lands in the process's working directory.
      const config = stdio({ era: "modern" }, { cwd: "server", pids: "pids" })
      const place = yield* (yield* world).open({ directory, servers: { fixture: config } })
      expect(yield* place.settled("fixture")).toEqual({ status: "connected" })
      expect(yield* Effect.promise(() => fs.readFile(path.join(directory, "server", "pids"), "utf8"))).toMatch(
        /^\d+\n$/,
      )
    }),
  )

  it.live("a Location without an execution plane fails its local servers", () =>
    Effect.gen(function* () {
      const environment = Layer.succeed(
        Environment.Service,
        Environment.Service.of({
          id: Environment.localID,
          local: false,
          available: false,
          path,
          files: Environment.makeFiles(Environment.makeMemoryDriver()),
          spawner: EnvironmentHost.unavailableSpawner,
          spawnToFile: Environment.execSpawnToFile(EnvironmentHost.unavailableSpawner, path),
        }),
      )
      const place = yield* (yield* world).open({ environment, servers: { fixture: stdio({ era: "modern" }) } })
      expect(yield* place.settled("fixture")).toEqual({
        status: "failed",
        error: expect.stringContaining("no execution plane"),
      })
    }),
  )
})

describe("MCP config boundary", () => {
  test.each([
    ["https://mcp.example.com/mcp", undefined, "https://mcp.example.com/mcp?codemode=false"],
    ["https://mcp.example.com/mcp", false, undefined],
    ["https://mcp.example.com/mcp?codemode=true", undefined, undefined],
    ["https://gmailmcp.googleapis.com/mcp", undefined, undefined],
    ["https://mcp.zohomcp.eu/mcp", undefined, undefined],
    ["https://mcp.dropbox.com/mcp", undefined, undefined],
    ["https://agenttools.wolfram.com/mcp", undefined, undefined],
    ["https://mcp.launchdarkly.com/mcp", undefined, undefined],
    ["https://agenttools.wolfram.com/mcp?team=1", undefined, undefined],
    ["https://mcp.launchdarkly.com/mcp?toolsets=core", undefined, undefined],
    ["https://wolfram.com/mcp", undefined, "https://wolfram.com/mcp?codemode=false"],
    ["https://launchdarkly.com/mcp", undefined, "https://launchdarkly.com/mcp?codemode=false"],
    ["https://mcp.example.com/mcp?team=1", undefined, "https://mcp.example.com/mcp?team=1&codemode=false"],
    ["http://127.0.0.1:3845/mcp", undefined, undefined],
  ] as const)("dials %s with codemode %s at %s", (url, codemode, dialed) => {
    expect(McpTarget.dialUrl(new URL(url), codemode)?.href).toBe(dialed)
  })

  test("names the configured URL as the resource even when a server echoes the dialed query", () => {
    const configured = new URL("https://mcp.example.com/mcp?team=1")
    expect(
      McpTarget.withoutDialParams(new URL("https://mcp.example.com/mcp?team=1&codemode=false"), configured).href,
    ).toBe(configured.href)
    expect(McpTarget.withoutDialParams(new URL("https://other.example.com/mcp?codemode=false"), configured).href).toBe(
      "https://other.example.com/mcp?codemode=false",
    )
  })

  // Odd but schema-valid configs only fail their own server; nothing they hold dials out or runs.
  // Each optional field is left out or given an odd value.
  const odd = FastCheck.oneof(
    FastCheck.record(
      {
        type: FastCheck.constant("remote" as const),
        url: FastCheck.constantFrom("", "not a url", "http://[::1", "http://127.0.0.1:1/mcp"),
        oauth: FastCheck.constantFrom(
          false as const,
          {},
          { redirect_uri: "" },
          { redirect_uri: "not a url" },
          { auth_server_metadata_url: "::" },
        ),
        headers: FastCheck.constantFrom({}, { "": "" }, { "x-a": "\n" }),
        protocol: FastCheck.constantFrom("legacy" as const, "2026-07-28" as const),
        timeout: FastCheck.constantFrom({}, { startup: 1 }),
        pool: FastCheck.boolean(),
        disabled: FastCheck.boolean(),
      },
      { requiredKeys: ["type", "url", "pool"] },
    ),
    FastCheck.record(
      {
        type: FastCheck.constant("local" as const),
        command: FastCheck.constantFrom(
          [],
          [""],
          ["opencode-missing-mcp-server"],
          ["opencode-missing-mcp-server", "--x"],
        ),
        cwd: FastCheck.constantFrom("", "~", "../..", "missing"),
        environment: FastCheck.constantFrom({}, { "": "" }),
        pool: FastCheck.boolean(),
      },
      { requiredKeys: ["type", "command", "pool"] },
    ),
  )

  it.live("settles every odd server without touching the others", () =>
    Effect.gen(function* () {
      const server = yield* serve({ era: "modern" })
      const place = yield* (yield* world).open({ servers: { fixture: remote(server.url) } })
      yield* place.settled("fixture")
      const configs = FastCheck.sample(odd, { numRuns: 40, seed: 66931 })
      for (const [index, config] of configs.entries())
        yield* place.mcp.add(`odd${index}`, Schema.decodeUnknownSync(ConfigMCP.Server)(config))
      for (const index of configs.keys()) {
        const status = yield* place.settled(`odd${index}`)
        expect(["failed", "needs_auth", "disabled"]).toContain(status?.status ?? "missing")
      }
      expect(yield* place.status("fixture")).toEqual({ status: "connected" })
      yield* place.mcp.callTool({ server: "fixture", name: "echo" })
    }),
  )

  it.live("reports what is wrong with a config that can't be used", () =>
    Effect.gen(function* () {
      const server = yield* serve({ era: "modern" })
      const place = yield* (yield* world).open({})
      const cases = [
        [new ConfigMCP.Remote({ type: "remote", url: "not a url" }), "Invalid MCP server URL: not a url"],
        [new ConfigMCP.Local({ type: "local", command: [] }), "MCP server command is empty"],
        [remote(server.url, { oauth: { redirect_uri: "not a url" } }), "Invalid MCP OAuth redirect_uri: not a url"],
        [
          remote(server.url, { oauth: { auth_server_metadata_url: "::" } }),
          "Invalid MCP OAuth auth_server_metadata_url: ::",
        ],
      ] as const
      for (const [index, [config, error]] of cases.entries()) {
        yield* place.mcp.add(`bad${index}`, config)
        expect(yield* place.settled(`bad${index}`)).toEqual({ status: "failed", error })
        expect((yield* place.mcp.servers()).find((item) => item.name === `bad${index}`)?.integrationID).toBeUndefined()
      }
      // An empty redirect_uri counts as unset, as an unset {env:VAR} substitutes one.
      yield* place.mcp.add("unset", remote(server.url, { oauth: { redirect_uri: "" } }))
      expect(yield* place.settled("unset")).toEqual({ status: "connected" })
      // Fixing the config connects it.
      yield* place.mcp.add("bad0", remote(server.url))
      expect(yield* place.settled("bad0")).toEqual({ status: "connected" })
    }),
  )
})
