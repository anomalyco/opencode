import { describe, expect } from "bun:test"
import { Permission } from "@opencode/core/permission"
import { Session } from "@opencode/core/session"
import { McpTool } from "@opencode/core/tool/mcp"
import { Clock, Effect, Layer } from "effect"
import { testEffect } from "../lib/effect"
import { permissionLayer } from "../lib/permission"
import { executeTool, toolIdentity } from "../lib/tool"
import { serve } from "./fixture/http"
import { CHART } from "./fixture/server"
import { remote, world } from "./harness"

const it = testEffect(Layer.empty)
const SESSION = Session.ID.make("ses_mcp_app")

// A Location connected to a fixture that offers an MCP App, with MCP Apps on unless `flags` says otherwise.
const setup = (flags = "mcp_apps") =>
  Effect.gen(function* () {
    const server = yield* serve({ era: "legacy", apps: true })
    const initialized: unknown[] = []
    server.intercept((_, body) => {
      if (body?.method === "initialize") initialized.push(body.params)
      return undefined
    })
    const asked: Permission.AssertInput[] = []
    const decision: { current: Effect.Effect<void, Permission.Error> } = { current: Effect.void }
    const place = yield* (yield* world).open({
      servers: { charts: remote(server.url, { codemode: false }) },
      permission: permissionLayer({ assert: (input) => Effect.suspend(() => (asked.push(input), decision.current)) }),
      flags,
    })
    yield* place.settled("charts")
    yield* place.mcpTool.flush
    const call = (name: string) =>
      executeTool(place.tools, {
        sessionID: SESSION,
        ...toolIdentity,
        call: { type: "tool-call", id: `call_${name}`, name, input: {} },
      })
    return { server, place, initialized, asked, decision, call }
  })

describe("MCP Apps", () => {
  it.live("declare the extension, hide app-only tools from the model and record the view on calls", () =>
    Effect.gen(function* () {
      const { place, initialized, call } = yield* setup()
      expect(initialized).toContainEqual(
        expect.objectContaining({
          capabilities: expect.objectContaining({
            extensions: expect.objectContaining({
              "io.modelcontextprotocol/ui": { mimeTypes: ["text/html;profile=mcp-app"] },
            }),
          }),
        }),
      )
      const names = (yield* place.tools.snapshot()).definitions.map((tool) => tool.name)
      expect(names).toContain("charts_chart")
      expect(names).not.toContain("charts_refresh")
      expect(yield* call("charts_chart")).toMatchObject({
        status: "completed",
        content: [{ type: "text", text: "chart: 3 points" }],
        metadata: {
          mcpApp: {
            server: "charts",
            tool: "chart",
            resourceUri: CHART.uri,
            structuredContent: { points: [1, 2, 3] },
            meta: { rendered: "chart" },
          },
        },
      })
    }),
  )

  it.live("call the server's tools for its view, asking as the model's calls do", () =>
    Effect.gen(function* () {
      const { server, place, asked, decision } = yield* setup()
      const appCall = (name: string) =>
        place.mcpTool.appCall({ sessionID: SESSION, server: "charts", name, args: { range: "week" } })

      expect(yield* appCall("refresh")).toEqual({
        isError: false,
        content: [{ type: "text", text: "refresh: 3 points" }],
        structuredContent: { points: [1, 2, 3] },
        _meta: { rendered: "refresh" },
      })
      // A result without `_meta` or structured content, as most servers send.
      expect(
        yield* place.mcpTool.appCall({
          sessionID: SESSION,
          server: "charts",
          name: "result",
          args: { result: { content: [{ type: "text", text: "plain" }] } },
        }),
      ).toEqual({ isError: false, content: [{ type: "text", text: "plain" }] })
      expect(asked.at(-1)).toMatchObject({
        action: "charts_result",
      })
      yield* appCall("refresh")
      expect(asked.at(-1)).toMatchObject({
        action: "charts_refresh",
        metadata: { input: { range: "week" }, app: true },
        sessionID: SESSION,
      })

      const refused = (name: string) =>
        appCall(name).pipe(
          Effect.flip,
          Effect.map((error) => error.message),
        )
      expect(yield* refused("missing")).toBe('MCP server "charts" has no tool "missing" its app can call')
      decision.current = Effect.fail(
        new Permission.BlockedError({
          rules: [],
          permission: "charts_chart",
          resources: ["*"],
          reason: "Charts are off",
        }),
      )
      expect(yield* refused("chart")).toBe("Charts are off")
      decision.current = Effect.die(new Permission.DeclinedError())
      expect(yield* refused("chart")).toBe("The user declined the request")
      expect(server.seen.calls).toEqual(["refresh", "result", "refresh"])
    }),
  )

  it.live("read the view freely and other resources with permission", () =>
    Effect.gen(function* () {
      const { place, asked } = yield* setup()
      const read = (uri: string) => place.mcpTool.appResource({ sessionID: SESSION, server: "charts", uri })

      expect(yield* read(CHART.uri)).toEqual({
        server: "charts",
        uri: CHART.uri,
        contents: [{ type: "text", ...CHART }],
      })
      expect(asked).toEqual([])
      yield* read("docs://readme")
      expect(asked).toMatchObject([{ action: "opencode_read_mcp_resource", resources: ["charts:docs://readme"] }])
    }),
  )

  it.live("offer tools with a view only to Sessions a client that draws views shows", () =>
    Effect.gen(function* () {
      const { place } = yield* setup()
      const CHILD = Session.ID.make("ses_mcp_app_child")
      const hidden = yield* place.mcpTool.viewless([SESSION])
      expect([...hidden]).toEqual(["charts_chart"])
      // The names are the registry's own, so the model's tool list loses exactly these.
      const listed = (yield* place.tools.snapshot(undefined, { tools: { hidden } })).definitions.map(
        (tool) => tool.name,
      )
      expect(listed).not.toContain("charts_chart")
      expect(listed).toContain("charts_echo")

      yield* place.mcpTool.viewing([SESSION])
      expect([...(yield* place.mcpTool.viewless([SESSION]))]).toEqual([])
      // A subagent's Session shows inside its parent's.
      expect([...(yield* place.mcpTool.viewless([CHILD, SESSION]))]).toEqual([])
      expect([...(yield* place.mcpTool.viewless([CHILD]))]).toEqual(["charts_chart"])

      // Once the client stops reporting, the lease runs out.
      const live = Clock.Clock.defaultValue()
      const skip = McpTool.VIEWING_LEASE_MS + 1
      const later: Clock.Clock = {
        currentTimeMillisUnsafe: () => live.currentTimeMillisUnsafe() + skip,
        currentTimeMillis: Effect.sync(() => live.currentTimeMillisUnsafe() + skip),
        currentTimeNanosUnsafe: () => live.currentTimeNanosUnsafe() + BigInt(skip) * 1_000_000n,
        currentTimeNanos: Effect.sync(() => live.currentTimeNanosUnsafe() + BigInt(skip) * 1_000_000n),
        monotonicTimeNanosUnsafe: () => live.monotonicTimeNanosUnsafe(),
        monotonicTimeNanos: live.monotonicTimeNanos,
        sleep: (duration) => live.sleep(duration),
      }
      expect([...(yield* place.mcpTool.viewless([SESSION]).pipe(Effect.provideService(Clock.Clock, later)))]).toEqual([
        "charts_chart",
      ])
    }),
  )

  it.live("leave tools and calls as they were while the flag is off", () =>
    Effect.gen(function* () {
      const { place, initialized, call } = yield* setup("mcp_skills")
      expect(JSON.stringify(initialized)).not.toContain("io.modelcontextprotocol/ui")
      expect((yield* place.tools.snapshot()).definitions.map((tool) => tool.name)).toContain("charts_refresh")
      expect((yield* call("charts_chart")).metadata).toBeUndefined()
      expect([...(yield* place.mcpTool.viewless([SESSION]))]).toEqual([])
      const error = yield* place.mcpTool
        .appCall({ sessionID: SESSION, server: "charts", name: "chart", args: {} })
        .pipe(Effect.flip)
      expect(error).toBeInstanceOf(McpTool.AppRefusedError)
    }),
  )
})
