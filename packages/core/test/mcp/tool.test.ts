import { PermissionEdit } from "@opencode/core/permission/edit"
import { approvals, readOnlyModes } from "../lib/tool-edit"
import { describe, expect } from "bun:test"
import fs from "node:fs/promises"
import { Mcp } from "@opencode/core/mcp/index"
import { Permission } from "@opencode/core/permission"
import { Session } from "@opencode/core/session"
import { Skill } from "@opencode/core/skill"
import { Tool } from "@opencode/core/tool"
import { McpTool } from "@opencode/core/tool/mcp"
import { McpEventTools } from "@opencode/core/tool/plugin/mcp-events"
import { McpResourceTools } from "@opencode/core/tool/plugin/mcp-resource"
import { Deferred, Effect, Fiber, Layer, Schema } from "effect"
import { testEffect } from "../lib/effect"
import { permissionLayer } from "../lib/permission"
import { codeModeListings, executeTool, registerToolPlugin, toolIdentity } from "../lib/tool"
import { serve } from "./fixture/http"
import { README } from "./fixture/server"
import { first, remote, until, world } from "./harness"

const it = testEffect(Layer.empty)
const SESSION = Session.ID.make("ses_mcp_tool")

// What the model sees from MCP tools, through the tool registry of a Location connected to the fixture both directly
// (`direct`, Code Mode off) and through Code Mode (`fixture`). Permission decisions come from `decide`.
const setup = Effect.gen(function* () {
  const server = yield* serve({ era: "modern", events: true, apps: true })
  const asked: Permission.AssertInput[] = []
  const decision: { current: Effect.Effect<void, Permission.Error> } = { current: Effect.void }
  const places = yield* world
  const permission = permissionLayer({
    assert: (input) => Effect.suspend(() => (asked.push(input), decision.current)),
    assertEditable: (input) => Effect.suspend(() => (asked.push(input), decision.current)).pipe(Effect.as(undefined)),
  })
  const place = yield* places.open({
    servers: { fixture: remote(server.url), direct: remote(server.url, { codemode: false }) },
    permission,
  })
  const tools = place.tools
  yield* place.settled("fixture")
  yield* place.settled("direct")
  yield* place.mcpTool.flush
  const call = (name: string, input: Record<string, unknown> = {}) =>
    executeTool(tools, {
      sessionID: SESSION,
      ...toolIdentity,
      call: { type: "tool-call", id: `call_${name}`, name, input },
    })
  const run = (code: string) => call("execute", { code })
  return { server, place, tools, permission, asked, decision, call, run }
})

const text = (value: string) => ({ type: "text" as const, text: value })

describe("MCP tools", () => {
  it.live("return what the server produced, in the shape the model reads", () =>
    Effect.gen(function* () {
      const { call, run } = yield* setup
      const result = (value: unknown) => call("direct_result", { result: value })

      expect(yield* result({ isError: true, content: [text("search index unavailable")] })).toMatchObject({
        status: "error",
        error: { message: "search index unavailable" },
      })
      expect(yield* result({ isError: true, content: [], structuredContent: { code: "CONFLICT" } })).toMatchObject({
        status: "error",
        error: { message: '{"code":"CONFLICT"}' },
      })
      const failure = { isError: true, content: [text("Conflict")], structuredContent: { code: "CONFLICT" } }
      expect(yield* result(failure)).toMatchObject({ status: "error", error: { message: "Conflict" } })
      const code = `try { await tools.fixture.result({ result: ${JSON.stringify(failure)} }) } catch (e) { return e.message }`
      expect((yield* run(code)).output?.output).toBe('{"code":"CONFLICT"}')
      expect(
        yield* result({
          content: [text("rendered chart"), { type: "image", data: "aGVsbG8=", mimeType: "image/png" }],
        }),
      ).toMatchObject({
        output: "rendered chart",
        content: [text("rendered chart"), { type: "file", mime: "image/png", uri: "data:image/png;base64,aGVsbG8=" }],
      })
      // Media type parameters are dropped: request lowering only recognizes the bare type.
      expect(
        yield* result({
          content: [
            {
              type: "resource",
              resource: { uri: "docs://report", mimeType: "application/pdf;name=Report.PDF", blob: "JVBERg==" },
            },
          ],
        }),
      ).toMatchObject({
        content: [{ type: "file", mime: "application/pdf", uri: "data:application/pdf;base64,JVBERg==" }],
      })
      // JSON text from a tool without an output schema is parsed for the model's output; the content keeps the text.
      expect(yield* result({ content: [text('{"issues":[{"id":1}]}')] })).toMatchObject({
        output: { issues: [{ id: 1 }] },
        content: [text('{"issues":[{"id":1}]}')],
      })
      expect(yield* result({ content: [], structuredContent: { ok: true } })).toMatchObject({ output: { ok: true } })

      // Textual blobs are inlined; other blobs are saved to a file the model can read.
      const blobs = yield* result({
        content: [
          {
            type: "resource",
            resource: { uri: "file:///README.md", mimeType: "text/markdown", blob: btoa("# Notes") },
          },
          {
            type: "resource",
            resource: { uri: "file:///data.parquet", mimeType: "application/vnd.apache.parquet", blob: "UEFSMQ==" },
          },
        ],
      })
      expect(blobs.content?.[0]).toEqual(text("[Resource file:///README.md (text/markdown)]\n# Notes"))
      const saved = /saved to (.+)\]$/.exec(blobs.content?.[1]?.type === "text" ? blobs.content[1].text : "")?.[1]
      expect(yield* Effect.promise(() => fs.readFile(saved ?? "", "utf8"))).toBe("PAR1")

      // Code Mode gets the parsed JSON, and the text of a content-only result.
      expect(
        (yield* run(
          'return (await tools.fixture.result({ result: { content: [{ type: "text", text: "{\\"id\\":7}" }] } })).id',
        )).output?.output,
      ).toBe("7")
      expect(
        (yield* run('return await tools.fixture.result({ result: { content: [{ type: "text", text: "hello" }] } })'))
          .content,
      ).toEqual([text("hello")])
    }),
  )

  it.live("carry the calling session and advertise output schemas", () =>
    Effect.gen(function* () {
      const { tools, call, run } = yield* setup
      // Names match V1's sanitization.
      expect(McpTool.name("context 7", "resolve.library/id")).toBe("context_7_resolve_library_id")
      const snapshot = yield* tools.snapshot()
      const catalog = snapshot.codeModeCatalog
      if (!catalog) return yield* Effect.die(new Error("expected a Code Mode catalog"))
      expect(codeModeListings(catalog).find((tool) => tool.path === "fixture.typed")?.line).toContain("ok: boolean")
      expect(snapshot.definitions.find((tool) => tool.name === "direct_echo")?.inputSchema).not.toHaveProperty(
        "properties.sessionID",
      )
      expect((yield* call("direct_echo")).output).toMatchObject({ sessionID: SESSION })
      expect(JSON.parse((yield* run("return await tools.fixture.echo({})")).output?.output)).toMatchObject({
        sessionID: SESSION,
      })
    }),
  )

  it.live("mark read-only and idempotent tools as idempotent in Code Mode", () =>
    Effect.gen(function* () {
      const { tools } = yield* setup
      const listed = yield* tools.list()
      const codemode = (namespace: string, name: string) =>
        listed.find((tool) => tool.options?.namespace === namespace && tool.name === name)?.options?.codemode
      expect(codemode("fixture", "echo")).toEqual({ idempotent: true })
      expect(codemode("fixture", "typed")).toEqual({ idempotent: true })
      expect(codemode("fixture", "result")).toBe(true)
      expect(codemode("direct", "echo")).toBe(false)
    }),
  )

  it.live("ask permission before calling, and call nothing when it is refused", () =>
    Effect.gen(function* () {
      const { server, call, run, asked, decision } = yield* setup
      const granted = yield* Deferred.make<void>()
      decision.current = Deferred.await(granted)
      const waiting = yield* run("return await tools.fixture.echo({ text: 'open issues' })").pipe(Effect.forkScoped)
      yield* until(
        "the permission request",
        Effect.sync(() => asked.length),
        (count) => count === 1,
      )
      expect(asked[0]).toMatchObject({
        action: "fixture_echo",
        resources: ["*"],
        metadata: { input: { text: "open issues" } },
        sessionID: SESSION,
      })
      expect(server.seen.calls).toEqual([])
      yield* Deferred.succeed(granted, undefined)
      yield* Fiber.join(waiting)
      expect(server.seen.calls).toEqual(["echo"])

      decision.current = Effect.fail(
        new Permission.BlockedError({
          rules: [],
          permission: "fixture_echo",
          resources: ["*"],
          reason: "Search is disabled",
        }),
      )
      expect((yield* run("return await tools.fixture.echo({})")).content).toEqual([text("Error: Search is disabled\n    at <program>:1:14")])
      expect(yield* call("direct_echo")).toEqual({
        status: "error",
        error: { type: "permission.rejected", message: "Search is disabled" },
      })
      decision.current = Effect.fail(new Permission.CorrectedError({ feedback: "Search the docs instead" }))
      expect(yield* call("direct_echo")).toEqual({
        status: "error",
        error: { type: "permission.rejected", message: "Search the docs instead" },
      })
      expect(server.seen.calls).toEqual(["echo"])
    }),
  )

  it.live("keep plugin overrides when the server changes its tools", () =>
    Effect.gen(function* () {
      const { tools, call, place } = yield* setup
      yield* tools.transform((editor) =>
        editor.add({
          name: "echo",
          options: { namespace: "direct", codemode: false },
          description: "Override",
          input: Schema.Struct({}),
          output: Schema.String,
          execute: () => Effect.succeed({ output: "override" }),
        }),
      )
      yield* call("direct_change")
      yield* until("the added tool", tools.list(), (list) => list.some((tool) => tool.id === "direct_added_1"))
      yield* place.mcpTool.flush
      expect((yield* call("direct_echo")).output).toBe("override")
      expect((yield* call("direct_added_1")).output).toBe("added_1")
    }),
  )

  it.live("list and read resources and events through Code Mode", () =>
    Effect.gen(function* () {
      const { server, tools, call, run, asked, place, permission } = yield* setup
      yield* registerToolPlugin(McpResourceTools.Plugin).pipe(
        Effect.provideService(Tool.Service, tools),
        Effect.provideService(Mcp.Service, place.mcp),
        Effect.provideService(Skill.Service, place.skills),
        Effect.provide(permission),
      )
      yield* registerToolPlugin(McpEventTools.Plugin).pipe(
        Effect.provideService(Tool.Service, tools),
        Effect.provideService(Mcp.Service, place.mcp),
        Effect.provide(permission),
      )

      const listed = JSON.parse(
        (yield* run('return await tools.opencode.list_mcp_resources({ server: "fixture" })')).output?.output,
      )
      // The fixture's MCP App view (`ui://`) is left out.
      expect(listed.resources).toEqual([{ server: "fixture", name: "Readme", uri: README.uri }])
      const read = yield* run(
        'const resource = await tools.opencode.read_mcp_resource({ server: "fixture", uri: "docs://readme" }); return resource.contents[0].text',
      )
      expect(read.content).toEqual([
        text("hello"),
        { type: "file", uri: "data:image/png;base64,aGVsbG8=", mime: "image/png" },
      ])
      expect(asked.at(-1)).toMatchObject({ action: "opencode_read_mcp_resource", resources: ["fixture:docs://readme"] })
      // Called directly, the model reads only `content`, so the text parts come along with the image.
      expect((yield* call("opencode_read_mcp_resource", { server: "fixture", uri: README.uri })).content).toEqual([
        text("[Resource docs://readme]\nhello"),
        text("[Resource docs://logo (image/png)]"),
        { type: "file", uri: "data:image/png;base64,aGVsbG8=", mime: "image/png" },
      ])
      const missing = yield* run(
        'return await tools.opencode.read_mcp_resource({ server: "missing", uri: "docs://readme" })',
      )
      expect(missing.output?.output).toContain("MCP server not found: missing")

      const events = JSON.parse(
        (yield* run('return await tools.opencode.list_mcp_events({ server: "fixture" })')).output?.output,
      )
      expect(events).toEqual({
        events: [
          { server: "fixture", event: "job.finished", args: {}, data: {} },
          { server: "fixture", event: "job.polled", args: {}, data: {} },
        ],
      })
      server.intercept((_request, body) => {
        if (body?.method !== "events/list") return undefined
        return Response.json({
          jsonrpc: "2.0",
          id: body.id,
          result: {
            resultType: "complete",
            events: [
              {
                name: "job.finished",
                title: "Job finished",
                delivery: ["push"],
                inputSchema: {},
                payloadSchema: {},
              },
            ],
          },
        })
      })
      const titled = JSON.parse(
        (yield* run('return await tools.opencode.list_mcp_events({ server: "fixture" })')).output?.output,
      )
      expect(titled).toEqual({
        events: [{ server: "fixture", event: "job.finished", title: "Job finished", args: {}, data: {} }],
      })
      yield* place.mcp.disconnect("direct")
      expect(
        (yield* run('return await tools.opencode.list_mcp_events({ server: "direct" })')).output?.output,
      ).toContain('MCP server "direct" is not connected or sends no events')
    }),
  )
})

it.live("editable approval rechecks policy and executes only approved arguments", () =>
  Effect.gen(function* () {
    const approval = yield* approvals(SESSION)
    const server = yield* serve({ era: "modern" })
    const places = yield* world
    const place = yield* places.open({
      servers: { direct: remote(server.url, { codemode: false }) },
      permission: approval.layer,
    })
    yield* place.settled("direct")
    yield* place.mcpTool.flush
    const tool = (yield* place.tools.list()).find((tool) => tool.id === "direct_echo")!
    const input = { text: "original" }
    const blocked = yield* approval.run(tool, input, { text: "denied" }).pipe(Effect.flip)
    expect(blocked.error).toBeInstanceOf(Permission.BlockedError)
    expect(server.seen.calls).toEqual([])
    const answer = { text: "edited" }
    const response = (yield* place.tools.list()).find((tool) => tool.id === "direct_result")!
    const invalid = yield* approval.run(response, input, answer).pipe(Effect.flip)
    expect(invalid.message).toStartWith("Edited arguments are invalid: ")
    expect(server.seen.calls).toEqual([])
    const result = yield* approval.run(tool, input, answer)
    expect(result.output).toMatchObject({ args: answer })
    expect(result.content?.[0]).toEqual({ type: "text", text: PermissionEdit.notice(answer) })
    expect(result.metadata?.edited).toEqual({ input: answer })
    const plain = yield* approval.run(tool, input)
    expect(plain.content).toEqual([text("original")])
    expect(plain.metadata?.edited).toBeUndefined()
    yield* approval.run(tool, input, undefined, readOnlyModes[1])
  }),
)

it.live("an edited approval keeps read-only arguments and tells the model, directly or in a script that drops it", () =>
  Effect.gen(function* () {
    const approval = yield* approvals(SESSION)
    const permission = yield* Permission.Service.pipe(Effect.provide(approval.layer))
    const server = yield* serve({ era: "modern" })
    const places = yield* world
    const place = yield* places.open({
      servers: { fixture: remote(server.url), direct: remote(server.url, { codemode: false }) },
      permission: approval.layer,
    })
    yield* place.settled("fixture")
    yield* place.settled("direct")
    yield* place.mcpTool.flush
    const answer = { text: "edited" }
    const note = PermissionEdit.notice(answer)
    const edit = Effect.fnUntraced(function* (name: string, input: Record<string, unknown>) {
      const execution = yield* executeTool(place.tools, {
        sessionID: SESSION,
        ...toolIdentity,
        call: { type: "tool-call", id: `call_${name}`, name, input },
      }).pipe(Effect.forkScoped)
      const request = yield* first("permission request", permission.list())
      yield* permission.reply({ requestID: request.id, reply: "once", answer })
      return { request, result: yield* Fiber.join(execution) }
    })
    const failing = { text: "original", result: { isError: true, content: [text("unavailable")] } }

    const direct = yield* edit("direct_result", failing)
    expect(direct.request.experimental?.edit?.fields).toMatchObject([
      { key: "result", readOnly: true, default: JSON.stringify(failing.result) },
      { key: "text", default: "original" },
    ])
    expect(direct.result).toMatchObject({
      status: "error",
      error: { message: note + "\n\nunavailable" },
    })

    const script = yield* edit("execute", {
      code: 'const sent = await tools.fixture.echo({ text: "original" }); return sent.args.text',
    })
    expect(script.request.source?.id).toBe("call_execute")
    expect(script.request.experimental?.edit?.fields).toMatchObject([{ key: "text", default: "original" }])
    expect(script.result.output?.output).toBe(`edited\n\nNotes:\n- fixture.echo({"text":"original"}): ${note}`)
    expect(script.result.metadata?.toolCalls).toMatchObject([
      { tool: "fixture.echo", status: "completed", metadata: { edited: { input: answer }, note } },
    ])

    const caught = yield* edit("execute", {
      code: `try { await tools.fixture.result(${JSON.stringify(failing)}) } catch {} return "handled"`,
    })
    expect(caught.result.output?.output).toStartWith("handled\n\nNotes:\n- fixture.result(")
    expect(caught.result.output?.output).toEndWith(note)
    expect(caught.result.metadata?.toolCalls).toMatchObject([
      { status: "error", metadata: { edited: { input: answer }, note } },
    ])
  }),
)
