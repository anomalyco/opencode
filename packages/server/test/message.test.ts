import { expect } from "bun:test"
import { OpenCode, type SessionMessageInfo } from "@opencode/client"
import { Session } from "@opencode/schema/session"
import { Effect } from "effect"
import { it } from "../../core/test/lib/effect"
import { ServerFetch } from "../src/fetch"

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

const setup = (input: SessionMessageInfo[] = messages) =>
  Effect.gen(function* () {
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
      return api.experimental.session.import({ info: { ...template, id: Session.ID.create() }, messages: input })
    })
    return { api, handler, sessionID: session.id }
  })

it.live("filters message types before paginating in either direction through the generated client", () =>
  Effect.gen(function* () {
    const fixture = yield* setup()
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
    const fixture = yield* setup()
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

it.live("display reads strip native replay data, bound tools and leave full reads lossless", () =>
  Effect.gen(function* () {
    const assistant: SessionMessageInfo = {
      id: "msg_display",
      type: "assistant",
      agent: "build",
      model: { providerID: "test", id: "test" },
      native: { signature: "opaque".repeat(10_000) },
      content: [
        { type: "text", text: "Visible answer", native: { signature: "opaque" } },
        { type: "reasoning", text: "Readable reasoning", native: { signature: "opaque" } },
        {
          type: "tool",
          id: "call_test",
          name: "read",
          native: { signature: "opaque" },
          time: { created: 1 },
          state: {
            status: "completed",
            input: { path: "file.txt", text: "😀".repeat(20_000) },
            content: [
              { type: "text", text: "😀".repeat(20_000) },
              { type: "file", uri: "data:text/plain;base64,eA==", mime: "text/plain" },
            ],
            metadata: { sessionID: "ses_child", files: ["x".repeat(100_000)] },
          },
        },
      ],
      time: { created: 1, completed: 2 },
    }
    const synthetic: SessionMessageInfo = {
      id: "msg_notice",
      type: "synthetic",
      text: "Readable synthetic fallback",
      description: "Notice",
      time: { created: 3 },
    }
    const fixture = yield* setup([assistant, synthetic])
    yield* Effect.promise(async () => {
      const full = await fixture.api.message.list({ sessionID: fixture.sessionID })
      const display = await fixture.api.message.list({ sessionID: fixture.sessionID, view: "display" })
      expect(display.cursor).toEqual(full.cursor)
      expect(display.data[0]).toEqual(synthetic)
      const projected = display.data[1]
      if (projected?.type !== "assistant") throw new Error("Expected assistant")
      expect(projected.native).toBeUndefined()
      expect(projected.metadata?.displayTruncated).toBe(true)
      expect(projected.content[0]).toEqual({ type: "text", text: "Visible answer" })
      expect(projected.content[1]).toEqual({ type: "reasoning", text: "Readable reasoning" })
      const tool = projected.content[2]
      if (tool?.type !== "tool" || tool.state.status !== "completed") throw new Error("Expected completed tool")
      expect(tool.native).toBeUndefined()
      expect(tool.state.metadata?.sessionID).toBe("ses_child")
      expect(Buffer.byteLength(JSON.stringify(tool.state.metadata))).toBeLessThan(33_000)
      expect(Buffer.byteLength(String(tool.state.input.text))).toBeLessThanOrEqual(20_000)
      expect(tool.state.content).toHaveLength(1)
      expect(tool.state.content[0]?.type).toBe("text")
      expect(JSON.stringify(tool)).not.toContain("�")
      expect(Buffer.byteLength(JSON.stringify(display))).toBeLessThan(Buffer.byteLength(JSON.stringify(full)) / 2)
      expect(
        await fixture.api.session.message.get({
          sessionID: fixture.sessionID,
          messageID: assistant.id,
          view: "display",
        }),
      ).toEqual(projected)
      expect(
        await fixture.api.session.message.get({ sessionID: fixture.sessionID, messageID: assistant.id, view: "full" }),
      ).toEqual(assistant)
      expect(await fixture.api.message.list({ sessionID: fixture.sessionID })).toEqual(full)
      const response = await fixture.handler(
        new Request(`http://opencode.local/api/session/${fixture.sessionID}/message?view=unknown`),
      )
      expect(response.status).toBe(400)
      const media = await fixture.handler(
        new Request(`http://opencode.local/api/session/${fixture.sessionID}/message/${assistant.id}?view=display`, {
          headers: { "X-OpenCode-Capabilities": "experimental-media-uri" },
        }),
      )
      expect(media.status).toBe(200)
      expect((await media.json()).data).toEqual(projected)
    })
  }),
)

it.live("latest context usage reads headers, respects compaction and keeps the context route intact", () =>
  Effect.gen(function* () {
    const tokens = { input: 12, output: 3, reasoning: 1, cache: { read: 2, write: 0 } }
    const assistant: SessionMessageInfo = {
      id: "msg_usage",
      type: "assistant",
      agent: "build",
      model: { providerID: "test", id: "test" },
      tokens,
      time: { created: 1, completed: 2 },
      content: [{ type: "text", text: "Answer" }],
    }
    const fixture = yield* setup([
      assistant,
      {
        ...assistant,
        id: "msg_unfinished",
        tokens: { ...tokens, input: 99 },
        time: { created: 3 },
      },
    ])
    yield* Effect.promise(async () => {
      expect(await fixture.api.experimental.session.latestUsage({ sessionID: fixture.sessionID })).toEqual({
        messageID: assistant.id,
        model: assistant.model,
        tokens,
      })
      expect(await fixture.api.session.context({ sessionID: fixture.sessionID })).toContainEqual(assistant)
      const empty = await fixture.api.session.create({ title: "Empty context" })
      expect(await fixture.api.experimental.session.latestUsage({ sessionID: empty.id })).toBeNull()
      const compacted = await fixture.api.experimental.session.import({
        info: { ...empty, id: Session.ID.create() },
        messages: [
          { ...assistant, id: "msg_before_compaction" },
          {
            id: "msg_compact",
            type: "compaction",
            status: "completed",
            reason: "manual",
            summary: "Summary",
            time: { created: 4 },
          },
        ],
      })
      expect(await fixture.api.experimental.session.latestUsage({ sessionID: compacted.id })).toBeNull()
      const missing = await fixture.handler(
        new Request("http://opencode.local/api/experimental/session/ses_missing/context/latest"),
      )
      expect(missing.status).toBe(404)
    })
  }),
)
