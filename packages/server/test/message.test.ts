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

it.live("only negotiated history pages defer details; expansion and exports stay complete", () =>
  Effect.gen(function* () {
    const f = yield* setup
    yield* Effect.promise(async () => {
      const template = await f.api.session.create({ title: "History read" })
      const assistant = messages[1]!
      if (assistant.type !== "assistant") throw new Error("missing assistant fixture")
      const detail = "detail".repeat(5000)
      const tool = (id: string, exit: number) => ({
        type: "tool" as const,
        name: "shell",
        id,
        time: { created: 410, completed: 480 },
        state: {
          status: "completed" as const,
          input: { command: "echo hello" },
          metadata: { exit },
          content: [{ type: "text" as const, text: id.repeat(4096) }],
        },
      })
      const session = await f.api.experimental.session.import({
        info: { ...template, id: Session.ID.create() },
        messages: [
          {
            ...assistant,
            id: "msg_history_detail",
            metadata: { experimental: { keep: true } },
            content: [
              ...assistant.content,
              { type: "reasoning", text: detail },
              tool("success", 0),
              tool("failure", 1),
            ],
          },
        ],
      })
      const url = `http://opencode.local/api/session/${session.id}/message`
      const headers = { "x-opencode-capabilities": "experimental-media-uri, experimental-lazy-history" }
      const lazy = await f.handler(new Request(url, { headers }))
      expect(lazy.status).toBe(200)
      const page = await lazy.json()
      expect(page.data[0].metadata).toMatchObject({ experimental: { keep: true, opencodeDeferred: true } })
      expect(JSON.stringify(page)).toContain("First answer")
      expect(JSON.stringify(page)).toContain("echo hello")
      expect(JSON.stringify(page)).toContain("failure".repeat(4096))
      expect(JSON.stringify(page)).not.toContain(detail)
      expect(JSON.stringify(page)).not.toContain("success".repeat(4096))
      const speculative = await f.handler(
        new Request(url, { headers: { "x-opencode-capabilities": "experimental-lazy-history" } }),
      )
      expect(await speculative.json()).toEqual(page)
      for (const value of ["", "experimental-media-uri"]) {
        const full = await f.handler(new Request(url, { headers: { "x-opencode-capabilities": value } }))
        expect(await full.text()).toContain(detail)
      }
      const expanded = await f.handler(new Request(url + "/msg_history_detail", { headers }))
      const exported = await f.api.experimental.session.export({ sessionID: session.id })
      expect((await expanded.json()).data).toEqual(exported.messages[0])
      expect(JSON.stringify(exported)).toContain(detail)
      expect(JSON.stringify(exported)).toContain("success".repeat(4096))

      const bullets = ["- check tools", "**Important** inline", "__name__ = 1", "#123", "= value", "--help"].join("\n")
      const headings = ["# Heading", " **Heading** ", "__Heading__", "Heading\r\n---", "Heading\n===", "<h2>Title</h2>"]
      const hint = "Expand to load details"
      const literal = tool("literal", 0)
      literal.state.content[0]!.text = hint
      const cases = await f.api.experimental.session.import({
        info: { ...template, id: Session.ID.create() },
        messages: [
          {
            ...assistant,
            id: "msg_lists",
            content: [bullets, ...headings].map((prefix) => ({ type: "reasoning", text: prefix + "\n" + detail })),
          },
          {
            ...assistant,
            id: "msg_literal_shell",
            content: [literal, { type: "reasoning", text: detail }],
          },
          {
            ...assistant,
            id: "msg_literal_thought",
            content: [{ type: "reasoning", text: hint }, tool("success", 0)],
          },
        ],
      })
      const result = await f.handler(new Request(`http://opencode.local/api/session/${cases.id}/message`, { headers }))
      const data = (await result.json()).data
      expect(data).toEqual(
        expect.arrayContaining([
          expect.objectContaining({
            id: "msg_lists",
            content: [hint, ...headings.map((h) => h + "\n" + detail)].map((text) => ({ type: "reasoning", text })),
          }),
          expect.objectContaining({ id: "msg_literal_shell", content: [literal, { type: "reasoning", text: detail }] }),
          expect.objectContaining({
            id: "msg_literal_thought",
            content: [{ type: "reasoning", text: hint }, tool("success", 0)],
          }),
        ]),
      )
    })
  }),
)
