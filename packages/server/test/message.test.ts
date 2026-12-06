import { expect } from "bun:test"
import { OpenCode, type SessionMessageInfo } from "@opencode/client"
import { Database } from "@opencode/core/database/database"
import { Instance } from "@opencode/core/instance/service"
import { Session } from "@opencode/core/session"
import { SessionMessage } from "@opencode/core/session/message"
import { LiveText } from "@opencode/core/session/runner/live-text"
import { LiveToolMetadata } from "@opencode/core/session/runner/live-tool-metadata"
import { Context, Effect } from "effect"
import { it } from "../../core/test/lib/effect"
import { ServerFetch } from "../src/fetch"
import { serializeMessageRows } from "../src/handlers/message"
import { serveRoutes } from "./fixture/routes"

const messages: SessionMessageInfo[] = [
  { id: "msg_z", type: "user", text: "First request", time: { created: 300 } },
  {
    id: "msg_assistant",
    type: "assistant",
    agent: "build",
    model: { providerID: "test", id: "test" },
    content: [{ type: "text", text: "First answer" }],
    finish: "stop",
    time: { created: 400, completed: 500 },
  },
  { id: "msg_b", type: "user", text: "Second request", time: { created: 100 } },
  { id: "msg_synthetic", type: "synthetic", text: "Background completion", time: { created: 200 } },
  {
    id: "msg_compaction",
    type: "compaction",
    status: "completed",
    reason: "manual",
    summary: "Conversation summary",
    time: { created: 700 },
  },
  { id: "msg_x", type: "user", text: "Third request", time: { created: 600 } },
  { id: "msg_system", type: "system", text: "Updated instructions", time: { created: 800 } },
  { id: "msg_a", type: "user", text: "Fourth request", time: { created: 500 } },
  { id: "msg_idle", type: "idle", outcome: "succeeded", time: { created: 900 } },
]

const setup = Effect.gen(function* () {
  const handler = yield* ServerFetch.make({
    app: { version: "test" },
    database: { path: ":memory:" },
    config: { project: false },
    models: { fetch: false },
    fs: { filewatcher: false },
  })
  const api = OpenCode.make({
    baseUrl: "http://opencode.local",
    fetch: Object.assign((input: string | URL | Request, init?: RequestInit) => handler(new Request(input, init)), {
      preconnect: fetch.preconnect,
    }),
  })
  const session = yield* Effect.promise(async () => {
    const template = await api.session.create({ title: "Message filtering" })
    return api.experimental.session.import({ info: { ...template, id: Session.ID.create() }, messages })
  })
  return { api, handler, sessionID: session.id }
})

it.live("filters message types before paginating in either direction through the generated client", () =>
  Effect.gen(function* () {
    const fixture = yield* setup
    yield* Effect.promise(async () => {
      const input = { sessionID: fixture.sessionID, type: "user", limit: 2 } as const
      // Omission retains the full transcript, in durable sequence rather than timestamp or ID order.
      expect(
        (await fixture.api.message.list({ sessionID: fixture.sessionID })).data.map((message) => message.id),
      ).toEqual(messages.toReversed().map((message) => message.id))
      for (const order of ["asc", "desc"] as const) {
        const ids = order === "asc" ? ["msg_z", "msg_b", "msg_x", "msg_a"] : ["msg_a", "msg_x", "msg_b", "msg_z"]
        const first = await fixture.api.message.list({ ...input, order })
        expect(first.data.map((message) => message.id)).toEqual(ids.slice(0, 2))
        if (!first.cursor.next) throw new Error("Expected a next cursor")
        const second = await fixture.api.message.list({ ...input, cursor: first.cursor.next })
        expect(second.data.map((message) => message.id)).toEqual(ids.slice(2))
        if (!second.cursor.previous || !second.cursor.next) throw new Error("Expected previous and next cursors")
        const previous = await fixture.api.message.list({ ...input, cursor: second.cursor.previous })
        expect(previous.data).toEqual(first.data)
        const end = await fixture.api.message.list({ ...input, cursor: second.cursor.next })
        expect(end).toEqual({ data: [], cursor: { previous: null, next: null } })
      }
      expect((await fixture.api.message.list({ sessionID: fixture.sessionID, type: "compaction" })).data).toEqual([
        messages[4],
      ])
      expect(
        (await fixture.api.message.list({ sessionID: fixture.sessionID, type: "assistant", limit: 1 })).data,
      ).toEqual([messages[1]])
      expect((await fixture.api.message.list({ sessionID: fixture.sessionID, type: "idle" })).data).toEqual([
        messages[8],
      ])
      expect((await fixture.api.message.list({ sessionID: fixture.sessionID, type: "shell" })).data).toEqual([])
    })
  }),
)

it.live("rejects unknown message type filters at the HTTP boundary", () =>
  Effect.gen(function* () {
    const fixture = yield* setup
    yield* Effect.promise(async () => {
      for (const type of ["unknown", "tool", "User", ""]) {
        const response = await fixture.handler(
          new Request(`http://opencode.local/api/session/${fixture.sessionID}/message?type=${type}`),
        )
        expect(response.status).toBe(400)
        expect(await response.json()).toMatchObject({ _tag: "InvalidRequestError" })
      }
    })
  }),
)

const setupWithContext = Effect.gen(function* () {
  const server = yield* serveRoutes({
    app: { version: "test" },
    database: { path: ":memory:" },
    config: { project: false },
    models: { fetch: false },
    fs: { filewatcher: false },
  })
  const client = Context.get(server.context, Database.Service).db.$client
  const instances = Context.get(server.context, Instance.Service)
  const session = Context.get(server.context, Session.Service)
  const created = yield* Effect.promise(async () => {
    const response = await server.fetch("http://opencode.local/api/session", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ title: "Serializer hardening" }),
    })
    return (await response.json()) as { data: { id: Session.ID } }
  })
  return { server, client, instances, session, sessionID: created.data.id }
})

const insertRawMessage = (
  client: Database.Interface["db"]["$client"],
  row: { sessionID: Session.ID; id: SessionMessage.ID; type: string; seq: number; data: string },
) =>
  client
    .unsafe(
      "INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data) VALUES (?, ?, ?, ?, 1000, 1000, ?)",
      [row.id, row.sessionID, row.type, row.seq, row.data],
    )
    .withoutTransform.pipe(Effect.orDie)

const insertRawPart = (
  client: Database.Interface["db"]["$client"],
  row: { sessionID: Session.ID; messageID: SessionMessage.ID; ordinal: number; type: string; data: string },
) =>
  client
    .unsafe(
      "INSERT INTO session_part (message_id, session_id, ordinal, type, time_created, time_updated, data) VALUES (?, ?, ?, ?, 1000, 1000, ?)",
      [row.messageID, row.sessionID, row.ordinal, row.type, row.data],
    )
    .withoutTransform.pipe(Effect.orDie)

it.live("keeps column id and type authoritative with no duplicate JSON keys", () =>
  Effect.gen(function* () {
    const fixture = yield* setupWithContext
    const plainID = SessionMessage.ID.make("msg_col_plain")
    const partsID = SessionMessage.ID.make("msg_col_parts")
    const pendingID = SessionMessage.ID.make("msg_col_pending")

    const rows = [
      {
        id: plainID,
        type: "user",
        data: JSON.stringify({ id: "msg_spoof", type: "system", text: "hello", time: { created: 100 } }),
      },
      {
        id: partsID,
        type: "assistant",
        data: JSON.stringify({
          id: "msg_spoof",
          type: "user",
          agent: "build",
          model: { providerID: "test", id: "test" },
          content: [],
          finish: "stop",
          time: { created: 200 },
        }),
      },
      {
        id: pendingID,
        type: "location-switched",
        data: JSON.stringify({
          id: "msg_spoof",
          type: "user",
          location: { directory: "/tmp/a", workspaceID: "ws_secret" },
          time: { created: 300 },
        }),
      },
    ]

    for (const [index, row] of rows.entries()) {
      yield* insertRawMessage(fixture.client, { ...row, sessionID: fixture.sessionID, seq: index + 1 })
    }
    yield* insertRawPart(fixture.client, {
      sessionID: fixture.sessionID,
      messageID: partsID,
      ordinal: 0,
      type: "text",
      data: JSON.stringify({ type: "text", text: "part text" }),
    })

    const serialized = yield* serializeMessageRows(
      fixture.client,
      fixture.instances,
      fixture.session,
      fixture.sessionID,
      rows,
      false,
    )
    expect(serialized).toBeDefined()
    for (const [index, json] of serialized!.entries()) {
      const parsed = JSON.parse(json) as { id: string; type: string; location?: Record<string, unknown> }
      expect(parsed.id).toBe(rows[index]!.id)
      expect(parsed.type).toBe(rows[index]!.type)
      expect(json.match(/"id":/g)?.length).toBe(index === 1 ? 2 : 1)
      expect(json.match(/"type":/g)?.length).toBe(index === 1 ? 2 : 1)
      expect(json).not.toContain("msg_spoof")
      if (index === 2) expect(parsed.location).toEqual({ directory: "/tmp/a" })
    }
  }),
)

it.live("falls back to standard decode when live overlay encounters malformed content", () =>
  Effect.gen(function* () {
    const fixture = yield* setupWithContext
    const nonArrayID = SessionMessage.ID.make("msg_overlay_non_array")
    const nullPartID = SessionMessage.ID.make("msg_overlay_null_part")
    const badToolStateID = SessionMessage.ID.make("msg_overlay_bad_tool")

    yield* Effect.acquireUseRelease(
      Effect.sync(() => {
        LiveText.set(nonArrayID, "streamed")
        LiveText.set(nullPartID, "streamed")
        LiveToolMetadata.set(badToolStateID, "call_1", { progress: 1 })
      }),
      () =>
        Effect.gen(function* () {
          const cases = [
            { id: nonArrayID, data: JSON.stringify({ content: "not-an-array", time: { created: 100 } }) },
            { id: nullPartID, data: JSON.stringify({ content: [null], time: { created: 200 } }) },
            {
              id: badToolStateID,
              data: JSON.stringify({
                content: [{ type: "tool", id: "call_1", name: "read", state: null }],
                time: { created: 300 },
              }),
            },
          ]
          for (const item of cases) {
            const result = yield* serializeMessageRows(
              fixture.client,
              fixture.instances,
              fixture.session,
              fixture.sessionID,
              [{ id: item.id, type: "assistant", data: item.data }],
              false,
            )
            expect(result).toBeUndefined()
          }
        }),
      () =>
        Effect.sync(() => {
          LiveText.clear(nonArrayID)
          LiveText.clear(nullPartID)
          LiveToolMetadata.clear(badToolStateID)
        }),
    )
  }),
)

it.live("upgrades pre-v2.1 text and reasoning state objects starting with status", () =>
  Effect.gen(function* () {
    const fixture = yield* setupWithContext
    const inlineID = SessionMessage.ID.make("msg_legacy_inline")
    const splitID = SessionMessage.ID.make("msg_legacy_split")

    const inlineData = JSON.stringify({
      agent: "build",
      model: { providerID: "test", id: "test" },
      content: [
        { type: "reasoning", text: "think", state: { status: "completed", signature: "sig_1" } },
        { type: "text", text: "answer", state: { status: "completed", id: "item_1" } },
        {
          type: "tool",
          id: "call_1",
          name: "read",
          state: { status: "completed", input: {}, content: [{ type: "text", text: "ok" }] },
        },
      ],
      finish: "stop",
      time: { created: 100 },
    })
    const splitData = JSON.stringify({
      agent: "build",
      model: { providerID: "test", id: "test" },
      content: [],
      finish: "stop",
      time: { created: 200 },
    })

    yield* insertRawMessage(fixture.client, {
      sessionID: fixture.sessionID,
      id: inlineID,
      type: "assistant",
      seq: 1,
      data: inlineData,
    })
    yield* insertRawMessage(fixture.client, {
      sessionID: fixture.sessionID,
      id: splitID,
      type: "assistant",
      seq: 2,
      data: splitData,
    })
    yield* insertRawPart(fixture.client, {
      sessionID: fixture.sessionID,
      messageID: splitID,
      ordinal: 0,
      type: "text",
      data: JSON.stringify({ type: "text", text: "split", state: { status: "done" } }),
    })

    const serialized = yield* serializeMessageRows(
      fixture.client,
      fixture.instances,
      fixture.session,
      fixture.sessionID,
      [
        { id: inlineID, type: "assistant", data: inlineData },
        { id: splitID, type: "assistant", data: splitData },
      ],
      false,
    )
    expect(serialized).toBeDefined()
    const inline = JSON.parse(serialized![0]!) as { content: Array<Record<string, unknown>> }
    expect(inline.content[0]).toEqual({
      type: "reasoning",
      text: "think",
      native: { status: "completed", signature: "sig_1" },
    })
    expect(inline.content[1]).toEqual({
      type: "text",
      text: "answer",
      native: { status: "completed", id: "item_1" },
    })
    expect(inline.content[2]?.state).toEqual({
      status: "completed",
      input: {},
      content: [{ type: "text", text: "ok" }],
    })
    const split = JSON.parse(serialized![1]!) as { content: Array<Record<string, unknown>> }
    expect(split.content[0]).toEqual({ type: "text", text: "split", native: { status: "done" } })
  }),
)

it.live("rejects syntactically invalid row and part JSON instead of splicing into HTTP 200", () =>
  Effect.gen(function* () {
    const fixture = yield* setupWithContext
    const badRowID = SessionMessage.ID.make("msg_bad_json")
    const badPartID = SessionMessage.ID.make("msg_bad_part_json")

    yield* insertRawMessage(fixture.client, {
      sessionID: fixture.sessionID,
      id: badRowID,
      type: "user",
      seq: 1,
      data: '{"text":"oops","time":{"created":1}, broken}',
    })

    const badRowSerialized = yield* serializeMessageRows(
      fixture.client,
      fixture.instances,
      fixture.session,
      fixture.sessionID,
      [{ id: badRowID, type: "user", data: '{"text":"oops","time":{"created":1}, broken}' }],
      false,
    )
    expect(badRowSerialized).toBeUndefined()

    const badRowResponse = yield* Effect.promise(() =>
      fixture.server.fetch(`http://opencode.local/api/session/${fixture.sessionID}/message`),
    )
    expect(badRowResponse.status).not.toBe(200)

    const validEnvelope = JSON.stringify({
      agent: "build",
      model: { providerID: "test", id: "test" },
      content: [],
      finish: "stop",
      time: { created: 2 },
    })
    yield* insertRawMessage(fixture.client, {
      sessionID: fixture.sessionID,
      id: badPartID,
      type: "assistant",
      seq: 2,
      data: validEnvelope,
    })
    yield* insertRawPart(fixture.client, {
      sessionID: fixture.sessionID,
      messageID: badPartID,
      ordinal: 0,
      type: "text",
      data: "{not valid json}",
    })

    const badPartSerialized = yield* serializeMessageRows(
      fixture.client,
      fixture.instances,
      fixture.session,
      fixture.sessionID,
      [{ id: badPartID, type: "assistant", data: validEnvelope }],
      false,
    )
    expect(badPartSerialized).toBeUndefined()

    const badPartResponse = yield* Effect.promise(() =>
      fixture.server.fetch(`http://opencode.local/api/session/${fixture.sessionID}/message?type=assistant`),
    )
    expect(badPartResponse.status).not.toBe(200)
  }),
)
