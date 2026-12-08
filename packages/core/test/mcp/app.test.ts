import { describe, expect } from "bun:test"
import { Permission } from "@opencode/core/permission"
import { Project } from "@opencode/core/project"
import { ProjectTable } from "@opencode/core/project/sql"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionCwd } from "@opencode/core/session/cwd"
import { SessionTable } from "@opencode/core/session/sql"
import { McpTool } from "@opencode/core/tool/mcp"
import { Effect, Layer } from "effect"
import { testEffect } from "../lib/effect"
import { permissionLayer } from "../lib/permission"
import { executeTool, toolIdentity } from "../lib/tool"
import { serve } from "./fixture/http"
import { CHART, type Spec } from "./fixture/server"
import { remote, world, type Place } from "./harness"

const it = testEffect(Layer.empty)
const SESSION = Session.ID.make("ses_mcp_app")
// Created by a client that draws MCP App views.
const VIEWS = Session.ID.make("ses_mcp_app_views")
const EXTENSION = "io.modelcontextprotocol/ui"

// A Location connected to a fixture that offers an MCP App, with MCP Apps on unless `flags` says otherwise.
const setup = (options: { readonly flags?: string; readonly apps?: Spec["apps"] } = {}) =>
  Effect.gen(function* () {
    const server = yield* serve({ era: "legacy", apps: options.apps ?? true })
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
      flags: options.flags ?? "mcp_apps",
    })
    yield* createSessions(place)
    yield* place.settled("charts")
    yield* place.mcpTool.flush
    const call = (name: string, sessionID = SESSION) =>
      executeTool(place.tools, {
        sessionID,
        ...toolIdentity,
        call: { type: "tool-call", id: `call_${name}`, name, input: {} },
      })
    // The tool names a step of the Session offers its model.
    const offered = (sessionID: Session.ID) =>
      Effect.gen(function* () {
        const hidden = yield* place.mcpTool.session(sessionID)
        const snapshot = yield* place.tools.snapshot(undefined, { tools: { hidden } })
        return snapshot.definitions.map((tool) => tool.name).filter((name) => name.startsWith("charts_"))
      })
    return { server, place, initialized, asked, decision, call, offered }
  })

const createSessions = (place: Place) =>
  Effect.gen(function* () {
    const db = place.database.db
    yield* db
      .insert(ProjectTable)
      .values({ id: Project.ID.global, worktree: AbsolutePath.make(place.directory), sandboxes: [] })
      .onConflictDoNothing()
      .run()
      .pipe(Effect.orDie)
    yield* Effect.forEach(
      [SESSION, VIEWS],
      (id) =>
        db
          .insert(SessionTable)
          .values({
            id,
            project_id: Project.ID.global,
            directory: place.directory,
            metadata: SessionCwd.writeStored(undefined, { mcpApps: id === VIEWS }),
            slug: id,
            version: "test",
          })
          .onConflictDoNothing()
          .run()
          .pipe(Effect.orDie),
      { discard: true },
    )
  })

const declares = (params: unknown) => JSON.stringify(params).includes(EXTENSION)
// The fixture's MCP App tools, among all the tools it lists.
const appTools = (names: string[]) => names.filter((name) => /^charts_(chart|dashboard|refresh)/.test(name))

describe("MCP Apps", () => {
  it.live("hide app-only tools from the model and record the view on calls", () =>
    Effect.gen(function* () {
      const { place, call } = yield* setup()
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

  it.live("declare the extension only on a second connection, for Sessions whose client draws views", () =>
    Effect.gen(function* () {
      const { initialized, call, offered } = yield* setup({ apps: "negotiated" })
      expect(initialized.map(declares)).toEqual([false])
      expect(appTools(yield* offered(SESSION))).toEqual(["charts_chart", "charts_chart_table"])
      expect((yield* call("charts_chart")).metadata).toBeUndefined()

      expect(appTools(yield* offered(VIEWS))).toEqual(["charts_chart", "charts_dashboard"])
      expect(initialized.map(declares)).toEqual([false, true])
      expect(yield* call("charts_chart", VIEWS)).toMatchObject({
        status: "completed",
        metadata: { mcpApp: { server: "charts", tool: "chart", resourceUri: CHART.uri } },
      })
      // The view tools stay out of the other Sessions, and the second connection is opened once.
      expect(appTools(yield* offered(SESSION))).toEqual(["charts_chart", "charts_chart_table"])
      yield* offered(VIEWS)
      expect(initialized).toHaveLength(2)
    }),
  )

  it.live("close the second connection to a server that shows no views", () =>
    Effect.gen(function* () {
      const { initialized, call, offered } = yield* setup({ apps: false })
      expect(yield* offered(VIEWS)).toEqual(yield* offered(SESSION))
      expect(initialized.map(declares)).toEqual([false, true])
      expect(yield* call("charts_echo", VIEWS)).toMatchObject({ status: "completed" })
      yield* offered(VIEWS)
      expect(initialized).toHaveLength(2)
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

  it.live("leave tools and calls as they were while the flag is off", () =>
    Effect.gen(function* () {
      const { place, initialized, call } = yield* setup({ flags: "mcp_skills" })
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
