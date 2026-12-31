import { describe, expect, test } from "bun:test"
import { Agent } from "@opencode/core/agent"
import { Bus } from "@opencode/core/bus"
import { Credential } from "@opencode/schema/credential"
import { Event } from "@opencode/schema/event"
import { IntegrationID } from "@opencode/schema/integration-id"
import { Deferred, Effect, Exit, Fiber, Option, Schema, Scope, Stream } from "effect"
import { TestClock } from "effect/testing"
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

  it.effect("evicts only subscribers whose queued UTF-8 bytes exceed maxBytes", () =>
    Effect.gen(function* () {
      const source = makeSource()
      const feed = yield* EventFeed.make(source.observe, {
        maxBytes: 12,
        encode: (event) => event.id, // "evt_one" = 7 bytes; two queued = 14 > 12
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
      yield* source.publish(event("six"))

      yield* Fiber.join(fastFiber)
      const result = yield* slow.pipe(Stream.runCollect, Effect.exit)
      expect(received).toEqual(["evt_one", "evt_two", "evt_six"])
      expect(Exit.isFailure(result)).toBeTrue()
      if (Exit.isSuccess(result)) return
      expect(Option.getOrUndefined(Exit.findErrorOption(result))).toBeInstanceOf(EventFeed.SubscriberOverflowError)
    }),
  )

  it.effect("allows a single oversized frame on an empty queue and evicts if another arrives before drain", () =>
    Effect.gen(function* () {
      const source = makeSource()
      const feed = yield* EventFeed.make(source.observe, {
        maxBytes: 4,
        encode: (payload) => payload.id,
      })
      const slow = (yield* feed.subscribe()).events
      const fast = (yield* feed.subscribe()).events
      const firstDrained = yield* Deferred.make<void>()
      const received = new Array<string>()
      const fastFiber = yield* fast.pipe(
        Stream.take(2),
        Stream.runForEach((frame) =>
          Effect.sync(() => received.push(frame)).pipe(
            Effect.andThen(frame === "evt_oversized" ? Deferred.succeed(firstDrained, undefined) : Effect.void),
          ),
        ),
        Effect.forkScoped,
      )

      yield* source.publish(event("oversized"))
      yield* Deferred.await(firstDrained)
      yield* source.publish(event("oversized_two"))

      yield* Fiber.join(fastFiber)
      expect(received).toEqual(["evt_oversized", "evt_oversized_two"])

      const slowResult = yield* slow.pipe(Stream.runCollect, Effect.exit)
      expect(Exit.isFailure(slowResult)).toBeTrue()
      if (Exit.isSuccess(slowResult)) return
      expect(Option.getOrUndefined(Exit.findErrorOption(slowResult))).toBeInstanceOf(EventFeed.SubscriberOverflowError)
    }),
  )

  it.effect("delivers a 5 x 1 MB synchronous burst to an active reader while evicting a stalled reader", () =>
    Effect.gen(function* () {
      const oneMb = "x".repeat(1024 * 1024)
      const source = makeSource()
      const feed = yield* EventFeed.make(source.observe, {
        encode: (payload) => `${payload.id}:${oneMb}`,
      })
      const stalled = (yield* feed.subscribe()).events
      const active = (yield* feed.subscribe()).events
      const activeFiber = yield* active.pipe(
        Stream.take(5),
        Stream.runCollect,
        Effect.forkScoped({ startImmediately: true }),
      )

      const ids = ["one", "two", "three", "four", "five"]
      yield* Effect.forEach(ids, (id) => source.publish(event(id)), { discard: true })

      const received = Array.from(yield* Fiber.join(activeFiber))
      expect(received.map((frame) => frame.slice(0, frame.indexOf(":")))).toEqual(ids.map((id) => `evt_${id}`))

      const stalledResult = yield* stalled.pipe(Stream.runCollect, Effect.exit)
      expect(Exit.isFailure(stalledResult)).toBeTrue()
      if (Exit.isSuccess(stalledResult)) return
      const error = Option.getOrUndefined(Exit.findErrorOption(stalledResult))
      expect(error).toBeInstanceOf(EventFeed.SubscriberOverflowError)
      if (!(error instanceof EventFeed.SubscriberOverflowError)) return
      expect(error.maxBytes).toBe(EventFeed.SubscriberMaxBytes)
      expect(error.message).toContain(`${EventFeed.SubscriberMaxBytes} bytes`)
    }),
  )

  it.effect("shares a single pre-encoded Uint8Array frame across subscribeBytes consumers", () =>
    Effect.gen(function* () {
      let encodes = 0
      const source = makeSource()
      const feed = yield* EventFeed.make(source.observe, {
        encode: (payload) => {
          encodes += 1
          return EventFeed.frame(payload)
        },
      })
      const first = (yield* feed.subscribeBytes()).events
      const second = (yield* feed.subscribeBytes()).events
      const left = yield* first.pipe(Stream.take(1), Stream.runCollect, Effect.forkScoped)
      const right = yield* second.pipe(Stream.take(1), Stream.runCollect, Effect.forkScoped)

      const payload = event("shared")
      yield* source.publish(payload)

      const leftFrames = Array.from(yield* Fiber.join(left))
      const rightFrames = Array.from(yield* Fiber.join(right))
      expect(encodes).toBe(1)
      expect(leftFrames[0]).toBe(rightFrames[0])
      expect(new TextDecoder().decode(leftFrames[0])).toBe(EventFeed.frame(payload))
    }),
  )

  it.effect("deduplicates repeated event types and skips encoding when no subscriber matches", () =>
    Effect.gen(function* () {
      let encodes = 0
      const source = makeSource()
      const feed = yield* EventFeed.make(source.observe, {
        encode: (payload) => {
          encodes += 1
          return payload.id
        },
      })
      const filtered = (yield* feed.subscribe([Agent.Event.Updated.type, Agent.Event.Updated.type])).events
      const received = yield* filtered.pipe(Stream.take(1), Stream.runCollect, Effect.forkScoped)

      yield* source.publish({
        id: Event.ID.create(),
        created: Date.now(),
        type: Credential.Event.Switched.type,
        data: {
          credentialID: Credential.ID.make("cred_unused"),
          integrationID: IntegrationID.make("openai"),
        },
      })
      expect(encodes).toBe(0)

      yield* source.publish(event("once"))
      expect(Array.from(yield* Fiber.join(received))).toEqual(["evt_once"])
      expect(encodes).toBe(1)
    }),
  )

  it.effect("shares one heartbeat timer and pre-encoded buffer across opted-in streams", () =>
    Effect.gen(function* () {
      const source = makeSource()
      const feed = yield* EventFeed.make(source.observe, { heartbeatInterval: "15 seconds" })
      const plain = (yield* feed.subscribeBytes()).events
      const scopeA = yield* Scope.make()
      const scopeB = yield* Scope.make()
      const subA = (yield* feed.subscribeBytes(undefined, { heartbeat: true }).pipe(Scope.provide(scopeA))).events
      const subB = (yield* feed.subscribeBytes(undefined, { heartbeat: true }).pipe(Scope.provide(scopeB))).events

      const takeA = yield* subA.pipe(Stream.take(1), Stream.runCollect, Effect.forkScoped)
      const takeB = yield* subB.pipe(Stream.take(1), Stream.runCollect, Effect.forkScoped)
      const takePlain = yield* plain.pipe(Stream.take(1), Stream.runCollect, Effect.forkScoped)

      yield* TestClock.adjust("15 seconds")
      const framesA = Array.from(yield* Fiber.join(takeA))
      const framesB = Array.from(yield* Fiber.join(takeB))
      expect(framesA[0]).toBe(framesB[0])
      expect(new TextDecoder().decode(framesA[0])).toBe(": heartbeat\n\n")

      yield* Scope.close(scopeA, Exit.void)
      yield* Scope.close(scopeB, Exit.void)

      // Plain subscriber never received a heartbeat; next frame is the published event.
      yield* source.publish(event("after-heartbeat"))
      const plainFrames = Array.from(yield* Fiber.join(takePlain))
      expect(new TextDecoder().decode(plainFrames[0])).toContain("evt_after-heartbeat")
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
