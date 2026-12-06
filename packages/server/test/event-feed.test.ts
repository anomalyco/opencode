import { describe, expect, test } from "bun:test"
import { Agent } from "@opencode/core/agent"
import { Bus } from "@opencode/core/bus"
import { Credential } from "@opencode/schema/credential"
import { Event } from "@opencode/schema/event"
import { IntegrationID } from "@opencode/schema/integration-id"
import { Money } from "@opencode/schema/money"
import { SessionEvent } from "@opencode/schema/session-event"
import { SessionID } from "@opencode/schema/session-id"
import { SessionMessage } from "@opencode/schema/session-message"
import { ToolProgress } from "@opencode/schema/tool-progress"
import { Deferred, Effect, Exit, Fiber, Option, Schema, Stream } from "effect"
import { it } from "../../core/test/lib/effect"
import { EventFeed } from "../src/event-feed"

const Internal = Bus.ephemeral({ type: "test.internal", schema: { value: Schema.String } })

const event = (id: string): Event.Payload<typeof Agent.Event.Updated> => ({
  id: Event.ID.make(`evt_${id}`),
  created: Date.now(),
  type: Agent.Event.Updated.type,
  data: {},
})

const internal = (value: string): Event.Payload<typeof Internal> => ({
  id: Event.ID.create(),
  created: Date.now(),
  type: Internal.type,
  data: { value },
})

function makeSource() {
  let subscriber: Bus.Subscriber | undefined
  return {
    observe: (next: Bus.Subscriber) =>
      Effect.sync(() => {
        subscriber = next
        return Effect.sync(() => {
          if (subscriber === next) subscriber = undefined
        })
      }),
    publish: (event: Event.Payload) => Effect.suspend(() => (subscriber ? subscriber(event) : Effect.void)),
  }
}

describe("EventFeed", () => {
  test("preserves the public SSE frame encoding", () => {
    const payload = event("wire")
    expect(EventFeed.frame(payload)).toBe(`data: ${JSON.stringify(payload)}\n\n`)
  })

  it.effect("encodes once and delivers the same frame to every subscriber", () =>
    Effect.gen(function* () {
      let encodes = 0
      const source = makeSource()
      const feed = yield* EventFeed.make(source.observe, {
        encode: (event) => {
          encodes += 1
          return event.type
        },
      })
      const first = (yield* feed.subscribe()).events
      const second = (yield* feed.subscribe()).events
      const left = yield* first.pipe(Stream.take(1), Stream.runCollect, Effect.forkScoped)
      const right = yield* second.pipe(Stream.take(1), Stream.runCollect, Effect.forkScoped)

      yield* source.publish(event("example"))

      expect([Array.from(yield* Fiber.join(left)), Array.from(yield* Fiber.join(right))]).toEqual([
        [Agent.Event.Updated.type],
        [Agent.Event.Updated.type],
      ])
      expect(encodes).toBe(1)
    }),
  )

  it.effect("delivers only the requested event types to filtered subscribers", () =>
    Effect.gen(function* () {
      const source = makeSource()
      const feed = yield* EventFeed.make(source.observe, { encode: (event) => event.type })
      const filtered = (yield* feed.subscribe([Credential.Event.Switched.type])).events
      const all = (yield* feed.subscribe()).events
      const left = yield* filtered.pipe(Stream.take(1), Stream.runCollect, Effect.forkScoped)
      const right = yield* all.pipe(Stream.take(2), Stream.runCollect, Effect.forkScoped)

      yield* source.publish(event("ignored"))
      yield* source.publish({
        id: Event.ID.create(),
        created: Date.now(),
        type: Credential.Event.Switched.type,
        data: {
          credentialID: Credential.ID.make("cred_test"),
          integrationID: IntegrationID.make("openai"),
        },
      })

      expect(Array.from(yield* Fiber.join(left))).toEqual([Credential.Event.Switched.type])
      expect(Array.from(yield* Fiber.join(right))).toEqual([Agent.Event.Updated.type, Credential.Event.Switched.type])
    }),
  )

  it.effect("fails only the subscriber that exceeds its lag capacity", () =>
    Effect.gen(function* () {
      const source = makeSource()
      const feed = yield* EventFeed.make(source.observe, {
        capacity: 1,
        encode: (event) => event.id,
      })
      const slow = (yield* feed.subscribe()).events
      const fast = (yield* feed.subscribe()).events
      const first = yield* Deferred.make<void>()
      const second = yield* Deferred.make<void>()
      const received = new Array<string>()
      const fastFiber = yield* fast.pipe(
        Stream.take(3),
        Stream.runForEach((frame) =>
          Effect.sync(() => received.push(frame)).pipe(
            Effect.andThen(
              frame === "evt_one"
                ? Deferred.succeed(first, undefined)
                : frame === "evt_two"
                  ? Deferred.succeed(second, undefined)
                  : Effect.void,
            ),
          ),
        ),
        Effect.forkScoped,
      )

      yield* source.publish(event("one"))
      yield* Deferred.await(first)
      yield* source.publish(event("two"))
      yield* Deferred.await(second)
      yield* source.publish(event("three"))

      yield* Fiber.join(fastFiber)

      const result = yield* slow.pipe(Stream.runCollect, Effect.exit)
      expect(received).toEqual(["evt_one", "evt_two", "evt_three"])
      expect(Exit.isFailure(result)).toBeTrue()
      if (Exit.isSuccess(result)) return
      expect(Option.getOrUndefined(Exit.findErrorOption(result))).toBeInstanceOf(EventFeed.SubscriberOverflowError)
    }),
  )

  it.effect("delivers global credential events to public subscribers", () =>
    Effect.gen(function* () {
      const source = makeSource()
      const feed = yield* EventFeed.make(source.observe, { encode: (event) => event.type })
      const stream = (yield* feed.subscribe()).events
      const received = yield* stream.pipe(Stream.take(1), Stream.runCollect, Effect.forkScoped)

      yield* source.publish({
        id: Event.ID.create(),
        created: Date.now(),
        type: Credential.Event.Switched.type,
        data: {
          credentialID: Credential.ID.make("cred_test"),
          integrationID: IntegrationID.make("openai"),
        },
      })

      expect(Array.from(yield* Fiber.join(received))).toEqual([Credential.Event.Switched.type])
    }),
  )

  it.effect("filters internal events before they consume subscriber capacity", () =>
    Effect.gen(function* () {
      const source = makeSource()
      const feed = yield* EventFeed.make(source.observe, { capacity: 1, encode: (event) => event.type })
      const stream = (yield* feed.subscribe()).events

      yield* source.publish(internal("one"))
      yield* source.publish(internal("two"))
      yield* source.publish(event("public"))

      expect(Array.from(yield* stream.pipe(Stream.take(1), Stream.runCollect))).toEqual([Agent.Event.Updated.type])
    }),
  )

  it.effect("disconnects current subscribers after an encoding failure and continues for later subscribers", () =>
    Effect.gen(function* () {
      const source = makeSource()
      const feed = yield* EventFeed.make(source.observe, {
        encode: (event) => {
          if (event.id === Event.ID.make("evt_bad")) throw new Error("invalid event")
          return event.id
        },
      })
      const current = (yield* feed.subscribe()).events
      const failed = yield* current.pipe(Stream.runCollect, Effect.exit, Effect.forkScoped)

      yield* source.publish(event("bad"))
      const exit = yield* Fiber.join(failed)

      const next = (yield* feed.subscribe()).events
      const received = yield* next.pipe(Stream.take(1), Stream.runCollect, Effect.forkScoped)
      yield* source.publish(event("good"))

      expect(Exit.isFailure(exit)).toBeTrue()
      if (Exit.isSuccess(exit)) return
      expect(Option.getOrUndefined(Exit.findErrorOption(exit))).toBeInstanceOf(EventFeed.EncodingError)
      expect(Array.from(yield* Fiber.join(received))).toEqual(["evt_good"])
    }),
  )
})

it.live("each stream gets its own ID, and a failing extension never fails it", () =>
  Effect.gen(function* () {
    const source = makeSource()
    const opened: Array<{ stream: string; send: Parameters<EventFeed.Extension["open"]>[1] }> = []
    const feed = yield* EventFeed.make(source.observe, {
      extensions: [
        { open: () => Effect.die(new Error("broken")) },
        { open: (stream, send) => Effect.sync(() => void opened.push({ stream, send })) },
      ],
    })
    const first = yield* feed.subscribe()
    const second = yield* feed.subscribe()
    expect(opened.map((item) => item.stream)).toEqual([first.id, second.id])
    expect(first.id).not.toBe(second.id)
    // A cyclic payload cannot be encoded; it is dropped instead of failing the stream.
    const cyclic: Record<string, unknown> = {}
    cyclic.self = cyclic
    const send = opened[0]?.send
    if (send) yield* send({ ...event("bad"), data: cyclic })
    yield* source.publish(event("ok"))
    const [frame] = yield* first.events.pipe(
      Stream.take(1),
      Stream.runCollect,
      Effect.map((frames) => Array.from(frames)),
    )
    expect(frame && JSON.parse(frame.slice("data: ".length)).id).toBe("evt_ok")
  }),
)

const progressEvent = (
  id: string,
  callID: string,
  metadata: Record<string, Schema.Json>,
): Event.Payload<typeof SessionEvent.Tool.Progress> => ({
  id: Event.ID.make(`evt_${id}`),
  created: Date.now(),
  type: SessionEvent.Tool.Progress.type,
  data: {
    sessionID: SessionID.make("ses_feed_test"),
    assistantMessageID: SessionMessage.ID.make("msg_feed_test"),
    id: callID,
    metadata,
  },
})

const toolSuccessEvent = (
  id: string,
  callID: string,
  content: Event.Data<typeof SessionEvent.Tool.Success>["content"],
  metadata?: Record<string, Schema.Json>,
): Event.Payload<typeof SessionEvent.Tool.Success> => ({
  id: Event.ID.make(`evt_${id}`),
  created: Date.now(),
  type: SessionEvent.Tool.Success.type,
  durable: {
    aggregateID: "ses_feed_test",
    seq: Event.Seq.make(1),
    version: Event.Version.make(2),
  },
  data: {
    sessionID: SessionID.make("ses_feed_test"),
    assistantMessageID: SessionMessage.ID.make("msg_feed_test"),
    id: callID,
    content,
    ...(metadata ? { metadata } : {}),
    executed: false,
  },
})

const parseFrame = (frame: string) => JSON.parse(frame.slice("data: ".length))

describe("EventFeed bounds, coalescing, and progress patches", () => {
  test("overflowFrame encodes a compact resync payload with _tag", () => {
    const raw = EventFeed.overflowFrame(
      new EventFeed.SubscriberOverflowError({ capacity: 16, bufferedBytes: 2048, maxBufferedBytes: 1024 }),
    )
    expect(parseFrame(raw)).toEqual({
      _tag: "EventFeed.SubscriberOverflow",
      reason: "overflow",
      resync: true,
    })
  })

  it.effect("coalesces queued session.tool.progress updates per call without overflowing", () =>
    Effect.gen(function* () {
      const source = makeSource()
      const feed = yield* EventFeed.make(source.observe, { capacity: 2 })
      const slow = (yield* feed.subscribe()).events

      // Queue 5 updates for the same call before the subscriber pulls anything.
      for (let i = 1; i <= 5; i++) {
        yield* source.publish(
          progressEvent(`p_${i}`, "call_1", {
            toolCalls: Array.from({ length: i }, (_, idx) => ({ tool: "read", status: "completed", input: { path: `f${idx}.ts` } })),
          }),
        )
      }

      const [frame] = Array.from(yield* slow.pipe(Stream.take(1), Stream.runCollect))
      const parsed = parseFrame(frame!)
      expect(parsed.id).toBe("evt_p_5")
      expect(parsed.data.metadata.toolCalls).toHaveLength(5)
    }),
  )

  it.effect("evicts stale queued progress when the tool settles", () =>
    Effect.gen(function* () {
      const source = makeSource()
      const feed = yield* EventFeed.make(source.observe, { capacity: 4 })
      const slow = (yield* feed.subscribe()).events

      yield* source.publish(progressEvent("p_stale", "call_1", { toolCalls: [{ tool: "shell", status: "running" }] }))
      yield* source.publish(toolSuccessEvent("done_1", "call_1", [{ type: "text", text: "finished" }]))

      const [frame] = Array.from(yield* slow.pipe(Stream.take(1), Stream.runCollect))
      const parsed = parseFrame(frame!)
      expect(parsed.type).toBe("session.tool.success")
      expect(parsed.id).toBe("evt_done_1")
    }),
  )

  it.effect("coalesces session.usage.updated per session without clobbering other sessions", () =>
    Effect.gen(function* () {
      const source = makeSource()
      const feed = yield* EventFeed.make(source.observe, { capacity: 2 })
      const slow = (yield* feed.subscribe()).events
      const usage = (id: string, sessionID: string, input: number): Event.Payload<typeof SessionEvent.UsageUpdated> => ({
        id: Event.ID.make(`evt_${id}`),
        created: Date.now(),
        type: SessionEvent.UsageUpdated.type,
        data: {
          sessionID: SessionID.make(sessionID),
          cost: Money.USD.make(0),
          tokens: { input, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
        },
      })

      yield* source.publish(usage("u1", "ses_a", 10))
      yield* source.publish(usage("u2", "ses_b", 20))
      yield* source.publish(usage("u3", "ses_a", 30))

      const frames = Array.from(yield* slow.pipe(Stream.take(2), Stream.runCollect)).map(parseFrame)
      expect(frames.map((item) => [item.data.sessionID, item.data.tokens.input])).toEqual([
        ["ses_a", 30],
        ["ses_b", 20],
      ])
    }),
  )

  it.effect("disconnects only a slow subscriber that exceeds its byte budget", () =>
    Effect.gen(function* () {
      const source = makeSource()
      const feed = yield* EventFeed.make(source.observe, {
        capacity: 100,
        maxBufferedBytes: 1_000,
      })
      const slow = (yield* feed.subscribe()).events
      const fast = (yield* feed.subscribe()).events
      const received: string[] = []
      const firstSeen = yield* Deferred.make<void>()
      const fastFiber = yield* fast.pipe(
        Stream.take(2),
        Stream.runForEach((frame) =>
          Effect.sync(() => {
            received.push(parseFrame(frame).id)
            return received.length
          }).pipe(Effect.flatMap((count) => (count === 1 ? Deferred.succeed(firstSeen, undefined) : Effect.void))),
        ),
        Effect.forkScoped,
      )

      const makeBig = (id: string): Event.Payload<typeof SessionEvent.Text.Delta> => ({
        id: Event.ID.make(`evt_${id}`),
        created: Date.now(),
        type: SessionEvent.Text.Delta.type,
        data: {
          sessionID: SessionID.make("ses_bytes"),
          assistantMessageID: SessionMessage.ID.make("msg_bytes"),
          ordinal: 0,
          delta: "x".repeat(600),
        },
      })

      yield* source.publish(makeBig("one"))
      yield* Deferred.await(firstSeen)
      yield* source.publish(makeBig("two"))
      yield* Fiber.join(fastFiber)

      const exit = yield* slow.pipe(Stream.runCollect, Effect.exit)
      expect(received).toEqual(["evt_one", "evt_two"])
      expect(Exit.isFailure(exit)).toBeTrue()
      if (Exit.isSuccess(exit)) return
      const err = Option.getOrUndefined(Exit.findErrorOption(exit))
      expect(err).toBeInstanceOf(EventFeed.SubscriberOverflowError)
      if (err instanceof EventFeed.SubscriberOverflowError) {
        expect(err.maxBufferedBytes).toBe(1_000)
        expect((err.bufferedBytes ?? 0) > 1_000).toBeTrue()
      }
    }),
  )

  it.effect("enforces maxEventBytes by stripping large inline media and trimming oversized payloads", () =>
    Effect.gen(function* () {
      const source = makeSource()
      const feed = yield* EventFeed.make(source.observe, { maxEventBytes: 4_096 })
      const stream = (yield* feed.subscribe()).events

      const hugeBase64 = "A".repeat(20_000)
      yield* source.publish(
        toolSuccessEvent("img", "call_img", [
          { type: "text", text: "ok" },
          { type: "file", uri: `data:image/png;base64,${hugeBase64}`, mime: "image/png", name: "shot.png" },
        ]),
      )
      yield* source.publish({
        id: Event.ID.make("evt_called"),
        created: Date.now(),
        type: SessionEvent.Tool.Called.type,
        durable: {
          aggregateID: "ses_feed_test",
          seq: Event.Seq.make(2),
          version: Event.Version.make(1),
        },
        data: {
          sessionID: SessionID.make("ses_feed_test"),
          assistantMessageID: SessionMessage.ID.make("msg_feed_test"),
          id: "call_write",
          input: { path: "/tmp/big.txt", content: "Z".repeat(20_000) },
          executed: false,
        },
      })

      const frames = Array.from(yield* stream.pipe(Stream.take(2), Stream.runCollect))
      for (const frame of frames) expect(Buffer.byteLength(frame)).toBeLessThanOrEqual(4_096)

      const imgEvent = parseFrame(frames[0]!)
      expect(imgEvent.data.content[1]).toEqual({
        type: "file",
        uri: "data:image/png;base64,",
        mime: "image/png",
        name: "shot.png",
      })
      const calledEvent = parseFrame(frames[1]!)
      expect(calledEvent.data.input.path).toBe("/tmp/big.txt")
      expect(String(calledEvent.data.input.content)).toContain("more chars]")
    }),
  )

  it.effect("emits row-level toolCallsPatch for patch subscribers while keeping full snapshots for legacy subscribers", () =>
    Effect.gen(function* () {
      const source = makeSource()
      const feed = yield* EventFeed.make(source.observe)
      const legacy = (yield* feed.subscribe()).events
      const patched = (yield* feed.subscribe({ progress: "patch" })).events

      const files = [{ file: "src/a.ts", status: "modified", additions: 1, deletions: 0 }]
      const step1 = {
        background: true,
        toolCalls: [{ tool: "read", status: "running", input: { path: "src/a.ts" } }],
        files,
      }
      const step2 = {
        background: true,
        toolCalls: [
          { tool: "read", status: "completed", input: { path: "src/a.ts" } },
          { tool: "edit", status: "running", input: { path: "src/a.ts" } },
        ],
        files,
      }
      const step3: Record<string, Schema.Json> = {
        background: true,
        toolCalls: [
          { tool: "read", status: "completed", input: { path: "src/a.ts" } },
          { tool: "edit", status: "completed", input: { path: "src/a.ts" } },
          { tool: "shell", status: "running", input: { command: "bun test" } },
        ],
        files,
      }

      const leg1 = yield* legacy.pipe(Stream.take(1), Stream.runCollect, Effect.forkScoped)
      const pat1 = yield* patched.pipe(Stream.take(1), Stream.runCollect, Effect.forkScoped)
      yield* source.publish(progressEvent("s1", "call_patch", step1))
      const [legFrame1] = Array.from(yield* Fiber.join(leg1))
      const [patFrame1] = Array.from(yield* Fiber.join(pat1))

      // First progress event for a call is always a full snapshot so mid-run subscribers seed cleanly.
      expect(parseFrame(patFrame1!).data.metadata).toEqual(step1)
      expect(parseFrame(legFrame1!).data.metadata).toEqual(step1)

      // Publish step2 and step3 before pulling so coalescing merges them into one lossless patch.
      yield* source.publish(progressEvent("s2", "call_patch", step2))
      yield* source.publish(progressEvent("s3", "call_patch", step3))

      const [legFrame2] = Array.from(yield* legacy.pipe(Stream.take(1), Stream.runCollect))
      const [patFrame2] = Array.from(yield* patched.pipe(Stream.take(1), Stream.runCollect))

      expect(parseFrame(legFrame2!).data.metadata).toEqual(step3)
      const wirePatch = parseFrame(patFrame2!).data.metadata
      expect(wirePatch.toolCalls).toBeUndefined()
      expect(wirePatch.files).toBeUndefined()
      expect(wirePatch.filesUnchanged).toBe(true)
      expect(wirePatch.toolCallsPatch).toEqual({
        base: 1,
        status: { "0": "completed" },
        append: [
          { tool: "edit", status: "completed", input: { path: "src/a.ts" } },
          { tool: "shell", status: "running", input: { command: "bun test" } },
        ],
      })

      // Applying the coalesced patch reconstructs the exact latest snapshot.
      const materializer = ToolProgress.createMaterializer()
      materializer.apply(parseFrame(patFrame1!))
      const reconstructed = materializer.apply(parseFrame(patFrame2!))
      expect(reconstructed.data.metadata).toEqual(step3)
    }),
  )
})
