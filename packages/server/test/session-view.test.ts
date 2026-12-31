import { Database } from "bun:sqlite"
import path from "node:path"
import { expect } from "bun:test"
import { LiveText } from "@opencode/core/session/runner/live-text"
import { OpenCode, type SessionMessageInfo } from "@opencode/client"
import { Session } from "@opencode/schema/session"
import { Effect } from "effect"
import { tmpdirScoped } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { ServerFetch } from "../src/fetch"

const serve = Effect.fnUntraced(function* (experimental: Record<string, boolean> = { session_view: true }) {
  const root = (yield* tmpdirScoped("opencode-session-view-")).path
  const database = path.join(root, "opencode.db")
  const handler = yield* ServerFetch.make({
    app: { version: "test" },
    database: { path: database },
    config: { directory: root, project: false, content: JSON.stringify({ experimental }) },
    models: { fetch: false },
    fs: { filewatcher: false },
  })
  const client = OpenCode.make({
    baseUrl: "http://opencode.local",
    fetch: Object.assign((input: string | URL | Request, init?: RequestInit) => handler(new Request(input, init)), {
      preconnect: fetch.preconnect,
    }),
  })
  const get = (url: string, headers?: Record<string, string>) =>
    handler(new Request(`http://opencode.local/api/experimental/session/${url}`, { headers }))
  const create = async (messages: SessionMessageInfo[], id = Session.ID.create()) => {
    const template = await client.session.create({ title: "View", location: { directory: root } })
    await client.experimental.session.import({ info: { ...template, id }, location: { directory: root }, messages })
    return id
  }
  return { root, database, get, client, create }
})

const dot = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg=="
const user = (index: number, text = `message ${index}`): SessionMessageInfo => ({
  id: `msg_${String(index).padStart(4, "0")}`,
  type: "user",
  text,
  time: { created: index },
})

it.live("pages through a session newest first, with an ETag that changes with it", () =>
  Effect.gen(function* () {
    const { create, get, database } = yield* serve()
    yield* Effect.promise(async () => {
      const id = await create(Array.from({ length: 300 }, (_, index) => user(index, "x".repeat(200))))
      const first = await get(`${id}/view/message?maxBytes=10000`)
      expect(Object.fromEntries(first.headers)).toMatchObject({
        "content-type": "application/json",
        "cache-control": "private, no-store",
        "x-content-type-options": "nosniff",
      })
      const text = await first.text()
      const page = JSON.parse(text)
      expect(Buffer.byteLength(JSON.stringify(page.messages))).toBeLessThanOrEqual(10_002)
      expect(page.messages.at(-1).id).toBe("msg_0299")

      const etag = first.headers.get("etag")!
      const same = await get(`${id}/view/message?maxBytes=10000`, { "if-none-match": etag })
      expect([same.status, await same.text()]).toEqual([304, ""])

      const ids: string[] = []
      let before: number | undefined
      do {
        const url = `${id}/view/message?maxBytes=10000${before === undefined ? "" : `&before=${before}`}`
        const next = await (await get(url)).json()
        ids.unshift(...next.messages.map((message: { id: string }) => message.id))
        before = next.before
      } while (before !== undefined)
      expect(ids).toEqual(Array.from({ length: 300 }, (_, index) => user(index).id))

      const db = new Database(database)
      db.run("UPDATE session_message SET data = json_set(data, '$.text', 'new') WHERE id = 'msg_0299'")
      const changed = await get(`${id}/view/message?maxBytes=10000`, { "if-none-match": etag })
      expect([changed.status, (await changed.json()).messages.at(-1).text]).toEqual([200, "new"])
      // Gone comes before unchanged.
      db.run("PRAGMA foreign_keys = ON")
      db.run("DELETE FROM session_v2 WHERE id = ?", [id])
      db.close()
      const current = changed.headers.get("etag")!
      expect((await get(`${id}/view/message?maxBytes=10000`, { "if-none-match": current })).status).toBe(404)
    })
  }),
)

it.live("sends the newest message whatever its size, and leaves out one it can't read", () =>
  Effect.gen(function* () {
    const { create, get, database } = yield* serve()
    yield* Effect.promise(async () => {
      const id = await create([user(1), user(2, "x".repeat(20_000)), user(3, "x".repeat(5000))])
      const db = new Database(database)
      // Clamped to the smallest page.
      const page = async (query = "") => (await get(`${id}/view/message?maxBytes=0${query}`)).json()
      expect(await page()).toMatchObject({ messages: [{ id: "msg_0003" }], before: 3 })
      expect(await page("&before=3")).toMatchObject({ messages: [{ id: "msg_0002" }], before: 2 })
      // Half a surrogate pair would make a strict parser refuse the page.
      db.run(
        `UPDATE session_message SET data = json_set(data, '$.text', json('"a\\ud83d \\\\ud83d"')) WHERE id = 'msg_0001'`,
      )
      expect(await (await get(`${id}/view/message?before=2`)).text()).toContain(String.raw`"a\ufffd \\ud83d"`)
      db.run(`UPDATE session_message SET data = '{"text":1}' WHERE id = 'msg_0002'`)
      db.close()
      const rest = await (await get(`${id}/view/message`)).json()
      expect(rest.messages.map((message: { id: string }) => message.id)).toEqual(["msg_0001", "msg_0003"])
      expect(rest.before).toBeUndefined()
      const large = await create([user(4, "x".repeat(900_000)), user(5, "x".repeat(200_000)), user(6)])
      const clamped = await (await get(`${large}/view/message?maxBytes=99999999`)).text()
      expect(Buffer.byteLength(clamped)).toBeLessThan(1024 * 1024)
      expect(JSON.parse(clamped).messages).toMatchObject([{ textCut: true }, { id: "msg_0005" }, { id: "msg_0006" }])
    })
  }),
)

it.live("serves what is behind each summary, for as long as the summary stands", () =>
  Effect.gen(function* () {
    const { create, get, database } = yield* serve()
    yield* Effect.promise(async () => {
      const native = { id: "provider", encrypted: "secret" }
      const time = { created: 1, completed: 2 }
      const model = { id: "model", providerID: "provider" }
      const long = "line\n".repeat(200)
      const messages = [
        {
          ...user(1, "u".repeat(300_000)),
          files: [{ mime: "text/plain", name: "a", data: "YQ==", source: { type: "inline" } }],
        },
        {
          id: "msg_0002",
          type: "assistant",
          agent: "build",
          model,
          native,
          content: [
            { type: "text", text: "said", native },
            { type: "reasoning", text: `**Why**\n${long}`, native, time },
            {
              type: "tool",
              id: "call_1",
              name: "shell",
              native,
              state: {
                status: "completed",
                input: { command: `ls\n${long}` },
                content: [{ type: "text", text: "\ud83d" }],
              },
              time,
            },
          ],
          time,
        },
        { id: "msg_0003", type: "synthetic", text: long, metadata: { all: { of: "it" } }, time },
        { id: "msg_0004", type: "skill", skill: "skill", name: "skill", text: long, time },
        { id: "msg_0005", type: "compaction", status: "completed", reason: "auto", summary: long, native, time },
        { id: "msg_0006", type: "agent-switched", agent: "plan", time },
      ] as unknown as SessionMessageInfo[]
      const id = await create(messages)
      const part = (message: string, ordinal: number | string, query = "", headers?: Record<string, string>) =>
        get(`${id}/view/message/${message}/part/${ordinal}${query}`, headers)
      const page = await (await get(`${id}/view/message?maxBytes=1000000`)).json()
      const details = new Map<string, any>()
      for (const message of page.messages)
        for (const [ordinal, summary] of (message.content ?? [message]).entries()) {
          const response = await part(
            message.id,
            ordinal,
            summary.detailRevision && `?detailRevision=${summary.detailRevision}`,
          )
          expect(response.status).toBe(message.type === "agent-switched" ? 404 : 200)
          const text = await response.text()
          if (message.type === "agent-switched") continue
          expect(Object.fromEntries(response.headers)).toMatchObject({
            "content-type": "application/json",
            "cache-control": "private, no-store",
            "x-content-type-options": "nosniff",
          })
          expect(text).not.toContain("secret")
          const { detailRevision, detail } = JSON.parse(text)
          // A text sent whole needs no detail, so its summary doesn't name one.
          if (message.id === "msg_0002" && ordinal === 0) expect(summary).not.toHaveProperty("detailRevision")
          else expect(detailRevision).toBe(summary.detailRevision)
          details.set(`${message.id}/${ordinal}`, detail)
          const etag = response.headers.get("etag")!
          const same = await part(message.id, ordinal, `?detailRevision=${detailRevision}`, { "if-none-match": etag })
          expect([same.status, await same.text()]).toEqual([304, ""])
          // Another version is no match, whatever the client holds.
          const stale = await part(message.id, ordinal, "?detailRevision=stale", { "if-none-match": etag })
          expect([stale.status, (await stale.json())._tag]).toEqual([409, "ConflictError"])
        }
      expect(page.messages[0].textCut).toBe(true)
      expect(details.get("msg_0001/0")).toMatchObject({ text: "u".repeat(300_000), files: [{ data: "YQ==" }] })
      expect(details.get("msg_0002/0")).toEqual({ type: "text", text: "said" })
      expect(details.get("msg_0002/1")).toEqual({ type: "reasoning", text: `**Why**\n${long}`, time })
      expect(details.get("msg_0002/2").state).toEqual({
        status: "completed",
        input: { command: `ls\n${long}` },
        content: [{ type: "text", text: "\ufffd" }],
      })
      expect(details.get("msg_0003/0")).toMatchObject({ text: long, metadata: { all: { of: "it" } } })
      expect(details.get("msg_0004/0")).toMatchObject({ text: long })
      expect(details.get("msg_0005/0")).toMatchObject({ summary: long })

      const { detailRevision } = page.messages[1].content[2]
      const etag = (await part("msg_0002", 2)).headers.get("etag")!
      const db = new Database(database)
      db.run("UPDATE session_message SET data = replace(data, 'call_1', 'call_2') WHERE id = 'msg_0002'")
      expect((await part("msg_0002", 2, `?detailRevision=${detailRevision}`, { "if-none-match": etag })).status).toBe(
        409,
      )
      const { detailRevision: reasoning } = page.messages[1].content[1]
      expect((await part("msg_0002", 1, `?detailRevision=${reasoning}`)).status).toBe(200)

      // Not there comes before anything else.
      const other = await create([user(7)])
      const validators = { "if-none-match": "*" }
      for (const [message, ordinal] of [
        ["msg_0002", 3],
        ["msg_0002", 99],
        ["msg_0001", 1],
        ["msg_0007", 0],
        ["msg_none", 0],
      ] as const)
        expect((await part(message, ordinal, "?detailRevision=stale", validators)).status).toBe(404)
      expect((await get(`${other}/view/message/msg_0007/part/0`)).status).toBe(200)
      const nowhere = await get(`${Session.ID.create()}/view/message/msg_0007/part/0`)
      expect([nowhere.status, (await nowhere.json())._tag]).toEqual([404, "SessionNotFoundError"])
      for (const ordinal of ["-1", "00", "0e0", "1.0", "%00", "9".repeat(16)])
        expect((await part("msg_0002", ordinal)).status).toBe(400)
      for (const data of ["{}", "null", "123", "{", '{"content":"bad"}', '{"content":[{"type":"tool"}]}']) {
        db.run("UPDATE session_message SET data = ? WHERE id IN ('msg_0001', 'msg_0002')", [data])
        expect([data, (await part("msg_0002", 0)).status]).toEqual([data, 404])
        expect([data, (await part("msg_0001", 0)).status]).toEqual([data, 404])
        expect((await get(`${id}/view/message`)).status).toBe(200)
      }
      db.run("DELETE FROM session_message WHERE id = 'msg_0002'")
      db.close()
      expect((await part("msg_0002", 2, "", { "if-none-match": etag })).status).toBe(404)
    })
  }),
)

it.live("refuses unknown sessions and malformed numbers", () =>
  Effect.gen(function* () {
    const { create, get } = yield* serve()
    yield* Effect.promise(async () => {
      const id = await create([user(1)])
      expect((await get(`${Session.ID.create()}/view/message`)).status).toBe(404)
      for (const query of [
        "before=-1",
        "before=01",
        "before=1e3",
        "maxBytes=1.5",
        "maxBytes=",
        "before=9".padEnd(40, "9"),
      ])
        expect([query, (await get(`${id}/view/message?${query}`)).status]).toEqual([query, 400])
    })
  }),
)

it.live("answers 503 while the flag is off", () =>
  Effect.gen(function* () {
    const { get } = yield* serve({ session_view: false })
    yield* Effect.promise(async () => {
      for (const route of ["view/message", "view/message/msg_1/part/0"]) {
        const response = await get(`${Session.ID.create()}/${route}`)
        expect([response.status, response.headers.get("retry-after"), await response.json()]).toEqual([
          503,
          null,
          {
            _tag: "ServiceUnavailableError",
            message: "Session views are off. Turn on the session_view flag.",
            service: "session_view",
          },
        ])
      }
    })
  }),
)

it.live("shows a session's own media only, whatever happens to other sessions", () =>
  Effect.gen(function* () {
    const { create, get, client, database } = yield* serve({ session_view: true, media_blob: true })
    yield* Effect.promise(async () => {
      const data = Buffer.concat([Buffer.from(dot, "base64"), Buffer.from("own")]).toString("base64")
      const image = (index: number, file: object) =>
        ({
          ...user(index),
          files: [{ mime: "image/png", name: "a.png", source: { type: "inline" }, ...file }],
        }) as SessionMessageInfo
      const file = async (id: string) => (await (await get(`${id}/view/message`)).json()).messages[0].files[0]
      const source = await create([image(1, { data })])
      const { ref } = await file(source)
      expect(ref).toMatch(/^media:[0-9a-f]{64}$/)

      const fork = await client.session.fork({ sessionID: source })
      expect((await file(fork.id)).ref).toBe(ref)
      // Naming bytes another session holds doesn't get them.
      const call = (index: number, uri: string) =>
        ({
          id: user(index).id,
          type: "assistant",
          agent: "build",
          model: { id: "model", providerID: "provider" },
          content: [
            {
              type: "tool",
              id: "call_1",
              name: "read",
              state: { status: "completed", input: {}, content: [{ type: "file", uri, mime: "image/png" }] },
              time: { created: 1 },
            },
          ],
          time: { created: 1, completed: 2 },
        }) as SessionMessageInfo
      const media = async (id: string) =>
        (await (await get(`${id}/view/message`)).json()).messages[0].content[0].media[0]
      const foreign = await create([call(2, ref)])
      expect(await media(foreign)).toEqual({ index: 0, mime: "image/png", unavailable: true })
      const behind = async (id: string, message: string) => (await get(`${id}/view/message/${message}/part/0`)).text()
      expect(await behind(foreign, "msg_0002")).not.toContain(ref)
      const attached = await create([user(4)])
      const stored = new Database(database)
      // Nor does a row that claims to know their size.
      for (const size of [{}, { bytes: 5, width: 1, height: 1 }, { bytes: -1 }]) {
        stored.run("UPDATE session_message SET data = json_set(data, '$.files', json(?)) WHERE id = 'msg_0004'", [
          JSON.stringify([{ uri: ref, mime: "image/png", name: "a.png", source: { type: "inline" }, ...size }]),
        ])
        expect(await file(attached)).toMatchObject({ mime: "image/png", unavailable: true })
        const { detail } = JSON.parse(await behind(attached, "msg_0004"))
        expect(detail.files[0]).toMatchObject({ mime: "text/plain", name: "a.png" })
        expect(JSON.stringify([await file(attached), detail])).not.toContain(ref)
      }
      // Nor does an assistant row carrying an extraneous `files` ref skip scrubbing its tool output.
      stored.run("UPDATE session_message SET data = json_set(data, '$.files', json(?)) WHERE id = 'msg_0002'", [
        JSON.stringify([{ uri: ref, mime: "image/png", name: "a.png", source: { type: "inline" } }]),
      ])
      expect(await media(foreign)).toEqual({ index: 0, mime: "image/png", unavailable: true })
      expect(await behind(foreign, "msg_0002")).not.toContain(ref)
      stored.close()
      const own = await create([call(3, `data:image/png;base64,${data}`)])
      expect(await media(own)).toEqual({ index: 0, mime: "image/png", ref, bytes: Buffer.from(data, "base64").length })
      expect(await behind(own, "msg_0003")).toContain(ref)

      await client.session.remove({ sessionID: source })
      expect(await media(foreign)).toEqual({ index: 0, mime: "image/png", unavailable: true })
      expect(await media(own)).toEqual({ index: 0, mime: "image/png", ref, bytes: Buffer.from(data, "base64").length })
      expect((await file(fork.id)).ref).toBe(ref)
    })
  }),
)

it.live("shows text still being written, and names its detail once it is cut", () =>
  Effect.gen(function* () {
    const { create, get, database } = yield* serve()
    yield* Effect.promise(async () => {
      const id = await create([
        user(1),
        {
          id: "msg_0002",
          type: "assistant",
          agent: "build",
          model: { id: "model", providerID: "provider" },
          content: [
            { type: "text", text: "said" },
            { type: "text", text: "placeholder" },
          ],
          time: { created: 1, completed: 2 },
        },
      ])
      const db = new Database(database)
      // As the runner stores a message it is still writing.
      db.run(
        `UPDATE session_message SET data = json_remove(replace(data, 'placeholder', ''), '$.time.completed') WHERE id = 'msg_0002'`,
      )
      db.run(`UPDATE session_part SET data = replace(data, 'placeholder', '') WHERE message_id = 'msg_0002'`)
      const content = async () =>
        (await (await get(`${id}/view/message?maxBytes=1000000`)).json()).messages.at(-1).content
      try {
        expect(await content()).toEqual([
          { type: "text", text: "said" },
          { type: "text", text: "", streaming: true },
        ])
        LiveText.set("msg_0002", "so far")
        expect((await content())[1]).toEqual({ type: "text", text: "so far", streaming: true })

        LiveText.set("msg_0002", "x".repeat(300_000))
        const [, cut] = await content()
        expect(cut).toMatchObject({ textCut: true, streaming: true })
        expect(cut.detailRevision).toHaveLength(22)
        const whole = await get(`${id}/view/message/msg_0002/part/1?detailRevision=${cut.detailRevision}`)
        expect((await whole.json()).detail.text).toHaveLength(300_000)
        // Once it ends, the revision is another.
        db.run(`UPDATE session_message SET data = replace(data, '"text":""', '"text":"end"') WHERE id = 'msg_0002'`)
        db.run(
          `UPDATE session_part SET data = replace(data, '"text":""', '"text":"end"') WHERE message_id = 'msg_0002'`,
        )
        expect((await content())[1]).toEqual({ type: "text", text: "end" })
        const stale = await get(`${id}/view/message/msg_0002/part/1?detailRevision=${cut.detailRevision}`)
        expect(stale.status).toBe(409)
      } finally {
        LiveText.clear("msg_0002")
        db.close()
      }
    })
  }),
)
