import { describe, expect, test } from "bun:test"
import FastCheck from "fast-check"
import { McpEvent } from "@opencode/schema/mcp-event"
import { Mcp } from "@opencode/core/mcp/index"
import { absurd, Effect, Fiber } from "effect"
import { TestClock } from "effect/testing"
import { serve, type Fixture } from "./fixture/http"
import type { Era } from "./fixture/server"
import { DIRECTORIES, remote, settledOf, world, type Place } from "./harness"

// A model of what two Locations should report for one server, checked against the real service after every step of
// generated operation sequences. Steps run on real sockets; the test clock runs every timer (startup windows, event
// stream backoff) while a step settles. Sequences the property once failed on stay below as fixed traces.

type At = 0 | 1
type Op =
  | { readonly _tag: "Connect" | "Disconnect" | "Call" | "Close" | "Open" | "Unsubscribe"; readonly at: At }
  // Subscribe resumes an ended subscription or starts from now; SubscribeNow always starts from now.
  | { readonly _tag: "Subscribe" | "SubscribeNow"; readonly at: At }
  | { readonly _tag: "Refuse" | "Allow" | "Down" | "Up" | "Restart" | "Emit" }

type Status = Exclude<Mcp.Status["status"], "pending">

// Where a subscription that started from now began: how many events had been emitted, and how many it had seen.
type Since = { readonly _tag: "Resumed" } | { readonly _tag: "Now"; readonly emitted: number; readonly seen: number }
type Follow =
  | { readonly _tag: "None" }
  | { readonly _tag: "Live"; readonly since: Since }
  | { readonly _tag: "Ended"; readonly since: Since }
// `retained`: whether it offers the tools it last listed, which a connection sets and an explicit disconnect clears.
type Expected =
  | { readonly _tag: "Closed" }
  | { readonly _tag: "Open"; status: Status; retained: boolean; follow: Follow }

interface Fault {
  /** The server answers 401: only a new sign-in helps. */
  refused: boolean
  /** The server answers 501, which nothing retries. */
  down: boolean
}

interface Row {
  readonly era: Era
  readonly pool: boolean
}

const rows: ReadonlyArray<Row> = [
  { era: "modern", pool: false },
  { era: "modern", pool: true },
  { era: "legacy", pool: false },
]

const at = FastCheck.constantFrom<At>(0, 1)
const located = (...tags: ReadonlyArray<Extract<Op, { at: At }>["_tag"]>) =>
  FastCheck.record({ _tag: FastCheck.constantFrom(...tags), at })
const op: FastCheck.Arbitrary<Op> = FastCheck.oneof(
  { arbitrary: located("Call", "Connect"), weight: 4 },
  { arbitrary: located("Disconnect", "Close", "Open", "Unsubscribe", "Subscribe", "SubscribeNow"), weight: 4 },
  {
    arbitrary: FastCheck.record({ _tag: FastCheck.constantFrom("Refuse", "Allow", "Down", "Up", "Restart", "Emit") }),
    weight: 3,
  },
)

describe("MCP lifecycle model", () => {
  for (const row of rows)
    test(
      `${row.era} ${row.pool ? "pooled" : "direct"}`,
      () =>
        FastCheck.assert(
          FastCheck.asyncProperty(FastCheck.array(op, { maxLength: 16 }), (ops) =>
            Effect.runPromise(scenario(row, ops)),
          ),
          { numRuns: Number(process.env.MCP_MODEL_RUNS ?? 12), seed: 66923 },
        ),
      60_000,
    )
})

const traces: ReadonlyArray<readonly [string, Row, ReadonlyArray<Op>]> = [
  [
    "a refused call ends a shared connection in needs_auth for every Location",
    { era: "modern", pool: true },
    [{ _tag: "Refuse" }, { _tag: "Call", at: 0 }],
  ],
  [
    "a subscription waits out a connection that needs a sign-in",
    { era: "modern", pool: false },
    [{ _tag: "Refuse" }, { _tag: "Call", at: 0 }, { _tag: "Subscribe", at: 0 }],
  ],
  [
    "a subscription keeps following through a reconnect of a shared connection",
    { era: "modern", pool: true },
    [
      { _tag: "Subscribe", at: 0 },
      { _tag: "Connect", at: 0 },
      { _tag: "Connect", at: 1 },
    ],
  ],
  [
    "subscribing again from now skips what was emitted while it was ended",
    { era: "modern", pool: false },
    [
      { _tag: "Subscribe", at: 0 },
      { _tag: "Disconnect", at: 0 },
      { _tag: "Emit" },
      { _tag: "Connect", at: 0 },
      { _tag: "SubscribeNow", at: 0 },
    ],
  ],
  [
    "a call after the server forgot the session reconnects and retries",
    { era: "legacy", pool: false },
    [{ _tag: "Restart" }, { _tag: "Call", at: 0 }, { _tag: "Refuse" }, { _tag: "Restart" }, { _tag: "Call", at: 1 }],
  ],
  [
    "a Location joins a shared connection another one holds, and the last to leave closes it",
    { era: "modern", pool: true },
    [
      { _tag: "Down" },
      { _tag: "Connect", at: 1 },
      { _tag: "Close", at: 0 },
      { _tag: "Connect", at: 1 },
      { _tag: "Open", at: 0 },
    ],
  ],
]

describe("MCP lifecycle traces", () => {
  for (const [name, row, ops] of traces) test(name, () => Effect.runPromise(scenario(row, ops)))
})

function scenario(row: Row, ops: ReadonlyArray<Op>) {
  return Effect.gen(function* () {
    const server = yield* serve({ era: row.era, events: era(row.era).events })
    const fault: Fault = { refused: false, down: false }
    server.intercept(() => {
      const status = outcomes[answer(fault)].response
      return status === undefined ? undefined : new Response(null, { status })
    })
    const places = yield* world
    // Signs in with OAuth, so a 401 means needs_auth.
    const config = remote(server.url, { pool: row.pool, oauth: undefined })
    const model: Array<Expected> = [{ _tag: "Closed" }, { _tag: "Closed" }]
    const live: Array<Place | undefined> = [undefined, undefined]

    // What a start reports: a pooled Location joins a connection another one holds, without a handshake.
    const start = (index: At): Status => {
      const other = model[1 - index]
      if (row.pool && other?._tag === "Open" && other.status === "connected") return "connected"
      return outcomes[answer(fault)].start
    }
    const open = Effect.fnUntraced(function* (index: At) {
      live[index] = yield* places.open({ directory: DIRECTORIES[index], servers: { fixture: config } })
      // The first Locations open while the server serves, so every later one opens with their saved listing.
      model[index] = { _tag: "Open", status: start(index), retained: true, follow: { _tag: "None" } }
    })
    // An open Location's state and service; operations on a closed one do nothing.
    const opened = (index: At) => {
      const state = model[index]
      const place = live[index]
      return state?._tag === "Open" && place ? { state, place } : undefined
    }
    const subscribe = Effect.fnUntraced(function* (index: At, cursor: null | undefined) {
      const target = opened(index)
      if (!target || !era(row.era).events) return
      const since: Since =
        cursor === null
          ? { _tag: "Now", emitted: server.emitted(), seen: target.place.events.length }
          : { _tag: "Resumed" }
      yield* target.place.mcp.subscribe("fixture", { name: "job.finished", cursor })
      if (target.state.follow._tag !== "Live")
        target.state.follow = target.state.status === "disabled" ? { _tag: "Ended", since } : { _tag: "Live", since }
    })

    const apply = Effect.fnUntraced(function* (op: Op) {
      switch (op._tag) {
        case "Refuse":
          return void (fault.refused = true)
        case "Allow":
          return void (fault.refused = false)
        case "Down":
          return void (fault.down = true)
        case "Up":
          return void (fault.down = false)
        case "Emit":
          return void server.emit()
        // A legacy server forgets every session; the next request on one reconnects and retries.
        case "Restart":
          return era(row.era).sessions ? yield* server.restart() : undefined
        case "Open":
          return model[op.at]?._tag === "Open" ? undefined : yield* open(op.at)
        case "Subscribe":
          return yield* subscribe(op.at, undefined)
        case "SubscribeNow":
          return yield* subscribe(op.at, null)
        case "Close": {
          const target = opened(op.at)
          if (!target) return
          live[op.at] = undefined
          model[op.at] = { _tag: "Closed" }
          return yield* target.place.close
        }
        case "Connect": {
          const target = opened(op.at)
          if (!target) return
          yield* target.place.mcp.connect("fixture")
          // It lets go of its own claim first, so it joins only a connection another Location still holds.
          target.state.status = "disabled"
          reach(target.state, start(op.at))
          return
        }
        case "Disconnect": {
          const target = opened(op.at)
          if (!target) return
          yield* target.place.mcp.disconnect("fixture")
          target.state.status = "disabled"
          target.state.retained = false
          if (target.state.follow._tag === "Live")
            target.state.follow = { _tag: "Ended", since: target.state.follow.since }
          return
        }
        case "Call": {
          const target = opened(op.at)
          if (!target) return
          // A failed server that kept its tools reconnects on the next call once its backoff ends.
          if (target.state.status === "failed" && target.state.retained) {
            yield* TestClock.adjust("10 seconds")
            reach(target.state, start(op.at))
          }
          const result = yield* target.place.mcp.callTool({ server: "fixture", name: "echo" }).pipe(Effect.result)
          const outcome = target.state.status === "connected" ? answer(fault) : "down"
          expect(result._tag).toBe(outcome === "served" ? "Success" : "Failure")
          // A refused credential ends the connection, for every Location that shares it.
          if (outcome === "refused")
            for (const item of row.pool ? model : [target.state])
              if (item._tag === "Open" && item.status === "connected") item.status = "needs_auth"
          return
        }
        case "Unsubscribe": {
          const target = opened(op.at)
          if (!target) return
          const subscription = (yield* target.place.mcp.subscriptions())[0]
          if (subscription) yield* target.place.mcp.unsubscribe(subscription.id)
          target.state.follow = { _tag: "None" }
          return
        }
        default:
          return absurd<void>(op)
      }
    })

    yield* open(0)
    yield* open(1)
    yield* check(server, live, model, fault)
    for (const step of ops) {
      yield* apply(step)
      yield* check(server, live, model, fault)
    }
    for (const place of live) if (place) yield* place.close
    // Closing every Location leaves no event stream open.
    yield* settle(server, "event streams to close", Effect.sync(server.streams), (streams) => streams.length === 0)
  }).pipe(Effect.scoped, Effect.provide(TestClock.layer()))
}

const reach = (state: Extract<Expected, { _tag: "Open" }>, status: Status) => {
  state.status = status
  if (status === "connected") state.retained = true
}

/** How the server answers right now. */
const answer = (fault: Fault) => (fault.down ? "down" : fault.refused ? "refused" : "served")

// What the server answers each request with, and what a Location starting then reports.
const outcomes = {
  down: { response: 501, start: "failed" },
  refused: { response: 401, start: "needs_auth" },
  served: { response: undefined, start: "connected" },
} as const satisfies Record<ReturnType<typeof answer>, { response: number | undefined; start: Status }>

// What each protocol era offers: MCP Events are defined for 2026-07-28 only, and only legacy connections hold a
// session the server can forget.
const era = (value: Era) => {
  switch (value) {
    case "modern":
      return { events: true, sessions: false }
    case "legacy":
      return { events: false, sessions: true }
    default:
      return absurd<{ events: boolean; sessions: boolean }>(value)
  }
}

// After each step, once settled: every Location reports what the model says, offers what it reports, has no waiter
// stuck on a finished startup, and follows events exactly while it should.
const check = (server: Fixture, live: ReadonlyArray<Place | undefined>, model: ReadonlyArray<Expected>, fault: Fault) =>
  Effect.forEach(
    model,
    Effect.fnUntraced(function* (expected, index) {
      const place = live[index]
      if (expected._tag === "Closed" || !place) return
      yield* settle(server, `location ${index} to be ${expected.status}`, place.status("fixture"), (status) =>
        status === undefined ? false : settledOf(status)?.status === expected.status,
      )
      expect((yield* place.mcp.tools()).length > 0).toBe(expected.retained)
      if (expected.status !== "connected") expect(yield* place.mcp.prompts()).toEqual([])
      // Nothing is starting, so nobody waits for a startup.
      const waiting = yield* place.mcp.awaitStartup().pipe(Effect.forkChild({ startImmediately: true }))
      yield* Effect.promise(() => new Promise<void>((resolve) => setImmediate(resolve)))
      expect(waiting.pollUnsafe()).toBeDefined()
      yield* Fiber.interrupt(waiting)
      yield* follows(server, place, index, expected, fault)

      // No event reaches a Location twice, and one started from now delivers nothing emitted before it.
      const delivered = place
        .published(McpEvent.ExperimentalEvent)
        .map((event) => ({ id: Number(event.data.eventId.slice(1)), position: event.position }))
      expect(delivered.map((event) => event.id)).toEqual(Array.from(new Set(delivered.map((event) => event.id))))
      const since = sinceOf(expected.follow)
      if (since._tag === "Now")
        for (const event of delivered.filter((event) => event.position >= since.seen))
          expect(event.id).toBeGreaterThan(since.emitted)
    }),
    { discard: true },
  )

const sinceOf = (follow: Follow): Since => {
  switch (follow._tag) {
    case "None":
      return { _tag: "Resumed" }
    case "Live":
    case "Ended":
      return follow.since
    default:
      return absurd<Since>(follow)
  }
}

// A live subscription delivers the next event while its server serves it and waits to reopen while it can't; an
// ended one stays ended.
const follows = (
  server: Fixture,
  place: Place,
  index: number,
  expected: Extract<Expected, { _tag: "Open" }>,
  fault: Fault,
) =>
  Effect.gen(function* () {
    const subscription = (yield* place.mcp.subscriptions())[0]
    const status = (want: Mcp.Subscription["status"]["status"]) =>
      settle(
        server,
        `location ${index}'s subscription to be ${want}`,
        place.mcp.subscriptions(),
        (all) => all[0]?.status.status === want,
      )
    switch (expected.follow._tag) {
      case "None":
        return expect(subscription).toBeUndefined()
      case "Ended":
        return yield* status("ended")
      case "Live": {
        if (expected.status !== "connected" || answer(fault) !== "served")
          return expect(subscription?.status.status).not.toBe("ended")
        yield* status("active")
        const eventId = server.emit()
        yield* settle(
          server,
          `location ${index} to receive ${eventId}`,
          Effect.sync(() => place.published(McpEvent.ExperimentalEvent)),
          (events) => events.some((event) => event.data.eventId === eventId),
        )
        return
      }
      default:
        return absurd<void>(expected.follow)
    }
  })

// Alternates a real millisecond, for sockets, with 200 virtual ones, for timers (event stream backoff), until
// `predicate` holds. The clock stays put while the server is answering a request, so no timeout on the test clock
// (a startup deadline, a session termination) runs out before a slow reply arrives.
const settle = <A, E, R>(
  server: Fixture,
  label: string,
  effect: Effect.Effect<A, E, R>,
  predicate: (value: A) => boolean,
) =>
  Effect.gen(function* () {
    const deadline = Date.now() + 5_000
    while (true) {
      const value = yield* effect
      if (predicate(value)) return value
      if (Date.now() > deadline)
        return yield* Effect.die(new Error(`Timed out waiting for ${label}: ${JSON.stringify(value)}`))
      yield* Effect.promise(() => new Promise<void>((resolve) => setImmediate(resolve)))
      if (!server.busy()) yield* TestClock.adjust("200 millis")
    }
  })
