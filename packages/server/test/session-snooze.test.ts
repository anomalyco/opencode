import { expect } from "bun:test"
import { OpenCode } from "@opencode/client"
import { Flag } from "@opencode/core/flag"
import { Session } from "@opencode/core/session"
import { Clock, Context, Effect } from "effect"
import { TestClock } from "effect/testing"
import { tmpdirScoped } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { ServerFetch } from "../src/fetch"
import { createRoutes } from "../src/routes"

const setup = Effect.fnUntraced(function* (channel: "dev" | "latest" = "dev") {
  const directory = (yield* tmpdirScoped("opencode-session-snooze-")).path
  const context = yield* ServerFetch.build(
    createRoutes({
      app: { version: "test", channel },
      database: { path: ":memory:" },
      config: { directory, project: false, claude: false },
      fs: { filewatcher: false },
      models: { fetch: false },
    }),
  ).pipe(Effect.provideService(Flag.Overrides, undefined))
  // Web requests start new fibers. Give them the test's clock for the exact expiry boundary.
  const clock = yield* Clock.Clock
  const handler = yield* ServerFetch.serve(Context.add(context, Clock.Clock, clock))
  const baseUrl = "http://opencode.local"
  const client = OpenCode.make({
    baseUrl,
    fetch: Object.assign((input: string | URL | Request, init?: RequestInit) => handler(new Request(input, init)), {
      preconnect: fetch.preconnect,
    }),
  })
  const sessionID = Session.ID.create()
  yield* Effect.promise(() => client.session.create({ id: sessionID, title: "Original", location: { directory } }))
  const get = () => client.session.get({ sessionID })
  const snooze = (snoozedUntil: number | null) => client.session.update({ sessionID, snoozedUntil })
  const patch = (snoozedUntil: number | null) =>
    handler(
      new Request(`${baseUrl}/api/session/${sessionID}`, {
        method: "PATCH",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ title: "Changed", archived: true, snoozedUntil }),
      }),
    )
  const until = (yield* Clock.currentTimeMillis) + 60_000
  return { client, sessionID, get, snooze, patch, until, sessions: Context.get(context, Session.Service) }
})

it.live("publishes only changes to the snooze deadline and clears it with null", () =>
  Effect.gen(function* () {
    const { client, sessionID, get, snooze, until } = yield* setup()
    yield* Effect.promise(async () => {
      const events = client.event.subscribe({ types: ["session.snoozed", "session.unsnoozed"] })[Symbol.asyncIterator]()
      const next = async () => (await events.next()).value
      try {
        expect(await next()).toMatchObject({ type: "server.connected" })
        await snooze(until)
        expect(await next()).toMatchObject({ type: "session.snoozed", data: { sessionID, until } })
        expect((await get()).time.snoozedUntil).toBe(until)
        await snooze(until)
        await snooze(until + 1)
        expect(await next()).toMatchObject({ type: "session.snoozed", data: { sessionID, until: until + 1 } })
        expect((await get()).time.snoozedUntil).toBe(until + 1)
        await snooze(null)
        expect(await next()).toMatchObject({ type: "session.unsnoozed", data: { sessionID } })
        expect((await get()).time.snoozedUntil).toBeUndefined()
        await snooze(null)
        await snooze(until)
        expect(await next()).toMatchObject({ type: "session.snoozed", data: { sessionID, until } })
      } finally {
        await events.return?.()
      }
    })
  }),
)

it.effect("rejects invalid timestamps before applying other changes", () =>
  Effect.gen(function* () {
    yield* TestClock.setTime(10_000)
    const { patch, get } = yield* setup()
    yield* Effect.promise(async () => {
      for (const value of [-1, 0, 9999, 10_000, 10_001.5, Number.MAX_SAFE_INTEGER]) {
        const response = await patch(value)
        expect(response.status).toBe(400)
        expect(await response.json()).toMatchObject({ _tag: "InvalidRequestError", field: "snoozedUntil" })
      }
      const info = await get()
      expect(info.title).toBe("Original")
      expect(info.time.archived).toBeUndefined()
      expect(info.time.snoozedUntil).toBeUndefined()
    })
  }),
)

it.live("rejects snooze and unsnooze before other updates when disabled in releases", () =>
  Effect.gen(function* () {
    const { patch, until, get } = yield* setup("latest")
    yield* Effect.promise(async () => {
      for (const value of [until, null]) {
        const response = await patch(value)
        expect(response.status).toBe(503)
        expect(await response.json()).toMatchObject({ _tag: "ServiceUnavailableError", service: "session_snooze" })
      }
      const info = await get()
      expect(info.title).toBe("Original")
      expect(info.time.archived).toBeUndefined()
    })
  }),
)

it.effect("filters independently of archive state and expires at the exact deadline without a write", () =>
  Effect.gen(function* () {
    yield* TestClock.setTime(10_000)
    const { client, sessionID, get, snooze } = yield* setup()
    const ids = (snoozed?: boolean, archived?: boolean) =>
      Effect.promise(async () => (await client.session.list({ snoozed, archived })).data.map((item) => item.id))
    expect(yield* ids(false)).toEqual([sessionID])
    yield* Effect.promise(() => snooze(10_001))
    expect(yield* ids()).toEqual([sessionID])
    expect(yield* ids(true)).toEqual([sessionID])
    expect(yield* ids(false)).toEqual([])
    expect(yield* ids(undefined, false)).toEqual([sessionID])
    yield* Effect.promise(() => client.session.update({ sessionID, archived: true }))
    expect(yield* ids(true, true)).toEqual([sessionID])
    yield* TestClock.adjust(1)
    expect(yield* ids(true)).toEqual([])
    expect(yield* ids(false)).toEqual([sessionID])
    yield* TestClock.adjust(1)
    expect(yield* ids(false, true)).toEqual([sessionID])
    expect((yield* Effect.promise(get)).time.snoozedUntil).toBe(10_001)
  }),
)

it.live("keeps background prompts snoozed and clears snooze on HTTP prompt or shell input", () =>
  Effect.gen(function* () {
    const { sessions, sessionID, client, snooze, until, get } = yield* setup()
    yield* Effect.promise(() => snooze(until))
    yield* sessions.prompt({ sessionID, text: "background", resume: false })
    yield* Effect.promise(async () => {
      await client.session.synthetic({ sessionID, text: "notice", resume: false })
      expect((await get()).time.snoozedUntil).toBe(until)
      await client.session.prompt({ sessionID, text: "hello", resume: false })
      expect((await get()).time.snoozedUntil).toBeUndefined()
      await snooze(until)
      await client.session.shell({ sessionID, command: "true" })
      expect((await get()).time.snoozedUntil).toBeUndefined()
    })
  }),
)

it.live("preserves the deadline across export and import", () =>
  Effect.gen(function* () {
    const { client, sessionID, snooze, until } = yield* setup()
    yield* Effect.promise(async () => {
      await snooze(until)
      const data = await client.experimental.session.export({ sessionID })
      expect(data.info.time.snoozedUntil).toBe(until)
      const id = Session.ID.create()
      await client.experimental.session.import({ info: { ...data.info, id }, messages: data.messages })
      expect((await client.session.get({ sessionID: id })).time.snoozedUntil).toBe(until)
    })
  }),
)
