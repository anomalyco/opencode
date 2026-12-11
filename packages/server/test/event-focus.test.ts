import { expect } from "bun:test"
import { Bus } from "@opencode/core/bus"
import { OpenCode } from "@opencode/client"
import { Agent } from "@opencode/schema/agent"
import { Session } from "@opencode/schema/session"
import { SessionEvent } from "@opencode/schema/session-event"
import { SessionMessage } from "@opencode/schema/session-message"
import { NonNegativeInt } from "@opencode/schema/schema"
import { Context, Effect, Schema } from "effect"
import { it } from "../../core/test/lib/effect"
import { ServerFetch } from "../src/fetch"

const Frame = Schema.Struct({ type: Schema.String, data: Schema.Record(Schema.String, Schema.Unknown) })
const decode = Schema.decodeUnknownSync(Schema.fromJsonString(Frame))

it.live("HTTP focus starts empty, switches without reconnecting, clears and rejects closed streams", () =>
  Effect.gen(function* () {
    const server = yield* ServerFetch.makeWithContext({
      app: { version: "test" },
      database: { path: ":memory:" },
      config: { project: false },
      models: { fetch: false },
      fs: { filewatcher: false },
    })
    const bus = Context.get(server.context, Bus.Service)
    const api = OpenCode.make({
      baseUrl: "http://opencode.local",
      fetch: Object.assign(
        (input: string | URL | Request, init?: RequestInit) => server.handler(new Request(input, init)),
        { preconnect: fetch.preconnect },
      ),
    })
    const open = (focus: string) =>
      Effect.acquireRelease(
        Effect.promise(async () => {
          const response = await server.handler(
            new Request(`http://opencode.local/api/event?types=session.text.delta&types=agent.updated${focus}`),
          )
          expect(response.status).toBe(200)
          const reader = response.body!.pipeThrough(new TextDecoderStream()).getReader()
          let buffer = ""
          const frames: string[] = []
          return {
            close: () => reader.cancel(),
            next: async () => {
              while (frames.length === 0) {
                const chunk = await reader.read()
                if (chunk.done) throw new Error("Stream closed")
                const parts = (buffer + chunk.value).split("\n\n")
                buffer = parts.pop() ?? ""
                frames.push(...parts.filter((part) => part.startsWith("data: ")))
              }
              return decode(frames.shift()!.slice(6))
            },
          }
        }),
        (stream) => Effect.promise(() => stream.close()),
      )
    const a = Session.ID.make("ses_a")
    const b = Session.ID.make("ses_b")
    const legacy = yield* open("")
    const focused = yield* open(`&focusSessionIDs=${a},${b}`)
    const empty = yield* open("&focusSessionIDs=")
    yield* Effect.promise(() => legacy.next())
    yield* Effect.promise(() => focused.next())
    const connected = yield* Effect.promise(() => empty.next())
    const stream = Schema.decodeUnknownSync(Schema.String)(connected.data.stream)
    expect(connected.type).toBe("server.connected")
    const publish = (sessionID: Session.ID) =>
      bus.publish(SessionEvent.Text.Delta, {
        sessionID,
        assistantMessageID: SessionMessage.ID.make("msg_test"),
        ordinal: NonNegativeInt.make(0),
        delta: "text",
      })
    yield* publish(a)
    yield* publish(b)
    yield* bus.publish(Agent.Event.Updated, {})
    for (const reader of [legacy, focused]) {
      expect((yield* Effect.promise(() => reader.next())).data.sessionID).toBe(a)
      expect((yield* Effect.promise(() => reader.next())).data.sessionID).toBe(b)
      expect((yield* Effect.promise(() => reader.next())).type).toBe("agent.updated")
    }
    expect((yield* Effect.promise(() => empty.next())).type).toBe("agent.updated")
    yield* Effect.promise(() => api.event.focus({ stream, sessionIDs: [b] }))
    yield* publish(a)
    yield* publish(b)
    expect((yield* Effect.promise(() => empty.next())).data.sessionID).toBe(b)
    yield* Effect.promise(() => api.event.focus({ stream, sessionIDs: [a] }))
    yield* publish(b)
    yield* publish(a)
    expect((yield* Effect.promise(() => empty.next())).data.sessionID).toBe(a)
    yield* Effect.promise(() => api.event.focus({ stream, sessionIDs: null }))
    yield* publish(b)
    expect((yield* Effect.promise(() => empty.next())).data.sessionID).toBe(b)
    yield* Effect.promise(() => api.event.focus({ stream, sessionIDs: [] }))
    yield* publish(a)
    yield* bus.publish(Agent.Event.Updated, {})
    expect((yield* Effect.promise(() => empty.next())).type).toBe("agent.updated")
    yield* Effect.promise(() => empty.close())
    yield* Effect.promise(async () => {
      for (const id of [stream, "unknown"]) {
        const response = await server.handler(
          new Request(`http://opencode.local/api/event/${id}/focus`, {
            method: "PUT",
            headers: { "content-type": "application/json" },
            body: JSON.stringify({ sessionIDs: [] }),
          }),
        )
        expect(response.status).toBe(404)
        expect(await response.json()).toMatchObject({ _tag: "EventStreamNotFoundError" })
      }
      for (const query of ["invalid", "ses_a,invalid", "ses_a,"]) {
        const response = await server.handler(new Request(`http://opencode.local/api/event?focusSessionIDs=${query}`))
        expect(response.status).toBe(400)
      }
    })
  }),
)
