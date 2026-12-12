import { describe, expect } from "bun:test"
import fs from "node:fs/promises"
import path from "node:path"
import { InMemoryTransport } from "@modelcontextprotocol/client"
import { Mcp } from "@opencode/core/mcp/index"
import { McpEvent } from "@opencode/schema/mcp-event"
import { Form } from "@opencode/core/form"
import { Session } from "@opencode/core/session"
import { Skill } from "@opencode/core/skill"
import { absurd, Effect, Fiber, Layer } from "effect"
import { tmpdirScoped } from "../fixture/tmpdir"
import { testEffect } from "../lib/effect"
import { serve } from "./fixture/http"
import { ELICITATION_URL, INSTRUCTIONS, LOGO, README, make, type Era } from "./fixture/server"
import { DIRECTORIES, first, remote, stdio, until, world, type Place } from "./harness"

const it = testEffect(Layer.empty)

// Every way to reach a configured server, with what it must offer. A path that loses a feature fails here, and one
// that gains it has to say so in this table.
type Path = {
  readonly transport: "Http" | "Stdio"
  readonly era: Era
  /** Unset leaves the config's default. */
  readonly pool: boolean | undefined
  /** One connection serves both Locations. */
  readonly shared: boolean
  readonly events: boolean
}
const paths: ReadonlyArray<Path> = [
  { transport: "Http", era: "modern", pool: false, shared: false, events: true },
  { transport: "Http", era: "modern", pool: true, shared: true, events: true },
  // Remote servers share by default.
  { transport: "Http", era: "modern", pool: undefined, shared: true, events: true },
  { transport: "Http", era: "legacy", pool: false, shared: false, events: false },
  // A legacy server is never shared: each Location falls back to its own connection.
  { transport: "Http", era: "legacy", pool: true, shared: false, events: false },
  { transport: "Http", era: "legacy", pool: undefined, shared: false, events: false },
  { transport: "Stdio", era: "modern", pool: false, shared: false, events: false },
  { transport: "Stdio", era: "modern", pool: true, shared: true, events: false },
  // Local servers share only when they opt in.
  { transport: "Stdio", era: "modern", pool: undefined, shared: false, events: false },
  { transport: "Stdio", era: "legacy", pool: false, shared: false, events: false },
]

const SESSION = Session.ID.make("ses_contract")

describe("MCP capability contract", () => {
  for (const row of paths)
    it.live(`${row.transport} ${row.era} ${row.pool === undefined ? "default" : row.pool ? "pooled" : "direct"}`, () =>
      Effect.gen(function* () {
        const server = yield* fixture(row)
        const places = yield* world
        // Two Locations in different directories configure the same server.
        const a = yield* places.open({ directory: DIRECTORIES[0], servers: { fixture: server.config } })
        expect(yield* a.settled("fixture")).toEqual({ status: "connected" })
        const b = yield* places.open({ directory: DIRECTORIES[1], servers: { fixture: server.config } })
        expect(yield* b.settled("fixture")).toEqual({ status: "connected" })
        expect((yield* a.mcp.servers())[0]?.title).toBe("Fixture")
        expect(yield* server.connections).toBe(row.shared ? 1 : 2)

        yield* tools(a, b)

        // Prompts are listed after the connection reports connected, so they can still read empty here.
        expect(
          (yield* until("the prompts", a.mcp.prompts(), (list) => list.length > 0)).map((prompt) => prompt.name),
        ).toEqual(["greet"])
        expect((yield* b.mcp.prompt({ server: "fixture", name: "greet", args: { name: "bob" } }))?.messages).toEqual([
          { role: "user", content: { type: "text", text: "hi bob" } },
        ])
        for (const place of [a, b]) yield* until("the prompt command", place.commands.get("fixture:greet"), Boolean)

        const catalog = yield* a.mcp.resourceCatalog()
        expect(catalog.resources.map((resource) => [resource.server, resource.uri])).toEqual([["fixture", README.uri]])
        expect(catalog.templates.map((template) => template.uriTemplate)).toContain("docs://{path}")
        expect(yield* b.mcp.readResource({ server: "fixture", uri: README.uri })).toEqual({
          server: "fixture",
          uri: README.uri,
          contents: [
            { type: "text", ...README },
            { type: "blob", ...LOGO },
          ],
        })

        // Skills are listed for every Location, loaded with their digests checked, alongside server instructions.
        const deploy = Skill.ID.make("fixture:deploy")
        for (const place of [a, b])
          yield* until("the skill", place.skills.list(), (list) => list.some((skill) => skill.id === deploy))
        expect(yield* b.skills.content(deploy)).toBe("# Deploy\n\nRun scripts/run.sh.\n")
        expect(yield* a.mcp.instructions()).toEqual([
          { server: Mcp.ServerName.make("fixture"), instructions: INSTRUCTIONS },
        ])

        yield* elicitations(a, b)

        // A Location's own connection answers with its directory; a shared one belongs to no directory.
        const roots = yield* a.mcp.callTool({ server: "fixture", name: "roots" }).pipe(Effect.result)
        if (row.shared) expect(roots._tag === "Failure" && roots.failure.message).toContain("roots/list")
        else
          expect(roots._tag === "Success" && roots.success.structured).toEqual({
            kind: "roots",
            roots: [{ uri: Bun.pathToFileURL(a.directory).href }],
          })

        // A list change the server announces reaches every Location it reaches. Separate processes keep separate lists.
        yield* a.mcp.callTool({ server: "fixture", name: "change" })
        for (const place of server.reaches(a, b))
          yield* until("the added tool", place.mcp.tools(), (list) => list.some((tool) => tool.name === "added_1"))

        expect((yield* a.mcp.events("fixture")) !== undefined).toBe(row.events)
        if (row.events && server.events) {
          const subscription = yield* a.mcp.subscribe("fixture", { name: "job.finished" })
          yield* server.events.opened
          const eventId = server.events.emit()
          expect(
            (yield* first(
              "the event",
              Effect.sync(() => a.published(McpEvent.ExperimentalEvent)),
            )).data,
          ).toMatchObject({
            id: subscription.id,
            eventId,
            data: { eventId },
          })
        }
      }),
    )

  // A client-hosted server reaches only the tool surface.
  it.live("attached", () =>
    Effect.gen(function* () {
      const places = yield* world
      const a = yield* places.open({ directory: DIRECTORIES[0] })
      const b = yield* places.open({ directory: DIRECTORIES[1] })
      for (const place of [a, b]) {
        const [client, transport] = InMemoryTransport.createLinkedPair()
        const server = make({}, { added: [] }, () => void server.sendToolListChanged())
        yield* Effect.acquireRelease(
          Effect.promise(() => server.connect(transport)),
          () => Effect.promise(() => server.close()),
        )
        yield* place.mcp.attach("fixture", client)
      }
      expect(yield* a.mcp.servers()).toEqual([])
      yield* tools(a, b)
      yield* elicitations(a, b)
      expect((yield* a.mcp.callTool({ server: "fixture", name: "roots" })).structured).toEqual({
        kind: "roots",
        roots: [{ uri: Bun.pathToFileURL(a.directory).href }],
      })
      yield* a.mcp.callTool({ server: "fixture", name: "change" })
      yield* until("the added tool", a.mcp.tools(), (list) => list.some((tool) => tool.name === "added_1"))
    }),
  )
})

/** Serves the fixture for one path, with the config to reach it and a count of the connections it accepted. */
const fixture = (row: Path) =>
  Effect.gen(function* () {
    const spec = { era: row.era, skills: true, events: row.events }
    switch (row.transport) {
      case "Http": {
        const server = yield* serve(spec)
        return {
          config: remote(server.url, { pool: row.pool }),
          // Each connection lists tools once; the pool's attempt at a legacy server closes before listing.
          connections: Effect.sync(() => server.seen.lists),
          events: server,
          // One server process answers every connection.
          reaches: (a: Place, b: Place) => [a, b],
        }
      }
      case "Stdio": {
        const pids = path.join((yield* tmpdirScoped()).path, "pids")
        return {
          // A fixed cwd lets Locations in different directories share a local server.
          config: stdio(spec, { pids, pool: row.pool, cwd: DIRECTORIES[0] }),
          connections: Effect.promise(() => fs.readFile(pids, "utf8")).pipe(
            Effect.map((text) => text.trim().split("\n").length),
          ),
          events: undefined,
          // Each process keeps its own tool list.
          reaches: (a: Place, b: Place) => (row.shared ? [a, b] : [a]),
        }
      }
      default:
        return absurd<never>(row.transport)
    }
  })

// Lists the tools, and calls one with the session and a progress token.
const tools = (a: Place, b: Place) =>
  Effect.gen(function* () {
    expect((yield* a.mcp.tools()).map((tool) => tool.name)).toEqual([
      "agree",
      "ask",
      "change",
      "confirm",
      "echo",
      "result",
      "roots",
      "typed",
    ])
    const echoed = yield* b.mcp.callTool({ server: "fixture", name: "echo", args: { text: "hi" }, sessionID: SESSION })
    // Modern servers name themselves in every result's `_meta`, which the result keeps for MCP Apps.
    expect({ ...echoed, meta: undefined }).toEqual({
      isError: false,
      content: [{ type: "text", text: "hi" }],
      blocks: [{ type: "text", text: "hi" }],
      structured: { args: { text: "hi" }, sessionID: SESSION, progress: true },
      meta: undefined,
    })
  })

// A server's request for input becomes a form in the Location whose call caused it, and the answer goes back.
const elicitations = (a: Place, b: Place) =>
  Effect.gen(function* () {
    const confirm = yield* b.mcp.callTool({ server: "fixture", name: "confirm" }).pipe(Effect.forkScoped)
    const url = yield* first("the URL form", b.forms.list())
    expect(url.fields).toEqual([{ key: "elicitation", type: "external", url: ELICITATION_URL }])
    expect(url.metadata).toMatchObject({ kind: "mcp-elicitation", server: "fixture", message: "Authorize" })
    expect(yield* a.forms.list()).toEqual([])
    yield* b.forms.reply({ id: url.id, answer: { elicitation: true } })
    expect((yield* Fiber.join(confirm)).structured).toEqual({ action: "accept" })

    const ask = yield* a.mcp.callTool({ server: "fixture", name: "ask" }).pipe(Effect.forkScoped)
    const form = yield* first("the form", a.forms.list())
    expect(form.fields).toEqual([
      { key: "name", type: "string", title: "Name", required: true, minLength: 1 },
      {
        key: "size",
        type: "string",
        title: "size",
        options: [
          { value: "s", label: "Small" },
          { value: "m", label: "Medium" },
        ],
        custom: false,
      },
      { key: "count", type: "integer", title: "count", minimum: 1 },
      { key: "urgent", type: "boolean", title: "urgent" },
      {
        key: "tags",
        type: "multiselect",
        title: "tags",
        options: [
          { value: "a", label: "a" },
          { value: "b", label: "b" },
        ],
        custom: false,
      },
    ])
    const answer = { name: "x", size: "s", count: 2, urgent: true, tags: ["a"] }
    yield* a.forms.reply({ id: form.id, answer })
    expect((yield* Fiber.join(ask)).structured).toEqual({ action: "accept", content: answer })

    // A form with no fields asks the user to confirm the message, and their answer settles it.
    const settle = [
      [(id: Form.ID) => a.forms.reply({ id, answer: { confirm: true } }), "accept"],
      [(id: Form.ID) => a.forms.reply({ id, answer: { confirm: false } }), "decline"],
      [(id: Form.ID) => a.forms.cancel(id), "cancel"],
    ] as const
    for (const [answer, action] of settle) {
      const agree = yield* a.mcp.callTool({ server: "fixture", name: "agree" }).pipe(Effect.forkScoped)
      const confirm = yield* first("the confirmation form", a.forms.list())
      expect(confirm.fields).toEqual([{ key: "confirm", type: "boolean", title: "Confirm", required: true }])
      expect(confirm.metadata).toMatchObject({ kind: "mcp-elicitation", server: "fixture", message: "Agree" })
      yield* answer(confirm.id)
      expect((yield* Fiber.join(agree)).structured).toEqual({ action })
    }
  })
