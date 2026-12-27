import { describe, expect } from "bun:test"
import { Permission } from "@opencode/core/permission"
import { Session } from "@opencode/core/session"
import { McpTool } from "@opencode/core/tool/mcp"
import { Effect, Layer } from "effect"
import { testEffect } from "../lib/effect"
import { permissionLayer } from "../lib/permission"
import { executeTool, toolIdentity } from "../lib/tool"
import { serve } from "./fixture/http"
import { CHART } from "./fixture/server"
import { remote, world } from "./harness"

const it = testEffect(Layer.empty)
const SESSION = Session.ID.make("ses_mcp_app")

// A Location connected to a fixture that offers an MCP App, with MCP Apps on unless `flags` says otherwise.
const setup = (flags = "mcp_apps", codemode = false, resources?: false) =>
  Effect.gen(function* () {
    const server = yield* serve({ era: "legacy", apps: true, resources })
    const initialized: unknown[] = []
    server.intercept((_, body) => {
      if (body?.method === "initialize") initialized.push(body.params)
      return undefined
    })
    const asked: Permission.AssertInput[] = []
    const editable: Permission.EditableInput[] = []
    const decision: { current: Effect.Effect<void, Permission.Error> } = { current: Effect.void }
    const place = yield* (yield* world).open({
      servers: { charts: remote(server.url, { codemode }) },
      permission: permissionLayer({
        assert: (input) => Effect.suspend(() => (asked.push(input), decision.current)),
        assertEditable: (input) => Effect.suspend(() => (editable.push(input), decision.current)).pipe(Effect.as(undefined)),
      }),
      flags,
    })
    yield* place.settled("charts")
    yield* place.mcpTool.flush
    const call = (name: string, input: Record<string, unknown> = {}) =>
      executeTool(place.tools, {
        sessionID: SESSION,
        ...toolIdentity,
        call: { type: "tool-call", id: `call_${name}`, name, input },
      })
    return { server, place, initialized, asked, editable, decision, call }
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
            resourceUri: CHART.uri,
            content: [{ type: "text", text: "chart: 3 points" }],
            structuredContent: { points: [1, 2, 3] },
            meta: { rendered: "chart" },
          },
        },
      })
      // The image goes to the model, but the view's copy of the blocks leaves it out.
      const imaged = yield* call("charts_chart", { image: true })
      expect(imaged).toMatchObject({ content: [{ type: "text" }, { type: "file", mime: "image/png" }] })
      expect(imaged).toMatchObject({ metadata: { mcpApp: { content: [{ type: "text", text: "chart: 3 points" }] } } })
    }),
  )

  it.live("show no view for a server that offers no resources, as a gateway passing its tools through", () =>
    Effect.gen(function* () {
      const { place, call } = yield* setup("mcp_apps", false, false)
      const names = (yield* place.tools.snapshot()).definitions.map((tool) => tool.name)
      expect(names).toContain("charts_chart")
      expect(names).not.toContain("charts_refresh")
      const result = yield* call("charts_chart")
      expect(result).toMatchObject({ status: "completed", content: [{ type: "text", text: "chart: 3 points" }] })
      expect(result.metadata?.mcpApp).toBeUndefined()
    }),
  )

  it.live("record the view on a call a Code Mode script makes, out of what the script returns", () =>
    Effect.gen(function* () {
      const { call } = yield* setup("mcp_apps", true)
      const result = yield* call("execute", { code: "return await tools.charts.chart({})" })
      expect(result).toMatchObject({
        status: "completed",
        metadata: {
          toolCalls: [
            {
              status: "completed",
              metadata: {
                mcpApp: {
                  server: "charts",
                  resourceUri: CHART.uri,
                  content: [{ type: "text", text: "chart: 3 points" }],
                  structuredContent: { points: [1, 2, 3] },
                },
              },
            },
          ],
        },
      })
      expect(JSON.stringify(result.output)).not.toContain(CHART.uri)
    }),
  )

  it.live("give a script's view the call's whole input while the rows' budget lasts", () =>
    Effect.gen(function* () {
      const { call } = yield* setup("mcp_apps", true)
      const chart = (note: number) =>
        call("execute", { code: `return await tools.charts.chart({ note: "x".repeat(${note}) })` })

      // Past the 16k characters a row keeps of a string.
      expect(yield* chart(20_000)).toMatchObject({
        metadata: {
          toolCalls: [{ input: { note: "x".repeat(20_000) }, metadata: { mcpApp: { resourceUri: CHART.uri } } }],
        },
      })
      // Past the rows' 1M character budget, the call still completes, without its view.
      expect((yield* chart(1_100_000)).metadata?.toolCalls).toEqual([
        expect.not.objectContaining({ metadata: expect.anything() }),
      ])
    }),
  )

  it.live("call the server's tools for its view, asking as the model's calls do", () =>
    Effect.gen(function* () {
      const { server, place, asked, editable, decision } = yield* setup()
      const appCall = (name: string) =>
        place.mcpTool.appCall({ sessionID: SESSION, server: "charts", name, args: { range: "week" } })

      expect(yield* appCall("refresh")).toEqual({
        isError: false,
        content: [{ type: "text", text: "refresh: 3 points" }],
        structuredContent: { points: [1, 2, 3] },
        _meta: { rendered: "refresh" },
      })
      // A result without `_meta` or structured content, as most servers send. The view gets the server's own blocks,
      // which the model's text drops parts of.
      const blocks = [
        { type: "text", text: "plain", annotations: { audience: ["user"] } },
        { type: "resource_link", uri: "docs://readme", name: "Readme", mimeType: "text/plain" },
        { type: "resource", resource: { uri: "docs://readme", mimeType: "text/plain", text: "hello" } },
      ] as const
      expect(
        yield* place.mcpTool.appCall({
          sessionID: SESSION,
          server: "charts",
          name: "result",
          args: { result: { content: blocks } },
        }),
      ).toEqual({ isError: false, content: blocks })
      expect(asked.at(-1)).toMatchObject({
        action: "charts_result",
      })
      yield* appCall("refresh")
      expect(asked.at(-1)).toMatchObject({
        action: "charts_refresh",
        metadata: { input: { range: "week" }, app: true },
        sessionID: SESSION,
      })

      expect(editable).toEqual([])
      expect(asked.every((request) => !("fields" in request))).toBe(true)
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
      decision.current = Effect.die(new Permission.CancelledError())
      expect(yield* refused("chart")).toBe("Permission request cancelled because the location shut down.")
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

  it.live("leave tools and calls as they were while the flag is off", () =>
    Effect.gen(function* () {
      const { place, initialized, call } = yield* setup("-mcp_apps")
      expect(JSON.stringify(initialized)).not.toContain("io.modelcontextprotocol/ui")
      expect((yield* place.tools.snapshot()).definitions.map((tool) => tool.name)).toContain("charts_refresh")
      expect((yield* call("charts_chart")).metadata).toBeUndefined()
      const error = yield* place.mcpTool
        .appCall({ sessionID: SESSION, server: "charts", name: "chart", args: {} })
        .pipe(Effect.flip)
      expect(error).toBeInstanceOf(McpTool.AppRefusedError)
    }),
  )
})
