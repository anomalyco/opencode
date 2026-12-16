import { describe, expect } from "bun:test"
import { DateTime, Duration, Effect, Option, Queue, Schema, Stream } from "effect"
import { TestClock } from "effect/testing"
import type { Plugin } from "@opencode/plugin/effect"
import type { CommandDefinition } from "@opencode/plugin/effect/command"
import { Event } from "@opencode/schema/event"
import { Goal } from "@opencode/schema/goal"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Location } from "@opencode/core/location"
import { GoalPlugin } from "@opencode/core/plugin/goal"
import { Session } from "@opencode/core/session"
import { SessionContext } from "@opencode/core/session/context"
import type { SessionEvent } from "@opencode/core/session/event"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { tempLocationLayer } from "../fixture/location"
import { offlineModels } from "../fixture/models"
import { testEffect } from "../lib/effect"
import { host } from "./host"

const it = testEffect(
  AppNodeBuilder.build(LayerNode.group([Session.node, Database.node, SessionContext.node, GoalPlugin.locksNode]), [
    Location.node.replace(tempLocationLayer),
    offlineModels,
  ]),
)
const sessionID = Session.ID.make("ses_goal_watchdog")
// A subagent working for the goal Session, and the subagent's own subagent.
const child = Session.ID.make("ses_goal_watchdog_child")
const grandchild = Session.ID.make("ses_goal_watchdog_grandchild")
const unrelated = Session.ID.make("ses_goal_watchdog_unrelated")
const parents: Record<string, Session.ID | undefined> = { [child]: sessionID, [grandchild]: child }

type Execution = SessionEvent.Execution.Started | SessionEvent.Execution.Succeeded
type Watched = Execution | SessionEvent.Step.Started

const execution = (type: Execution["type"]): Execution => ({
  id: Event.ID.create(),
  created: 0,
  durable: { aggregateID: sessionID, seq: Event.Seq.make(0), version: Event.Version.make(1) },
  type,
  data: { sessionID },
})

// SAFETY: the plugin reads only the type and Session ID of a step event.
const step = (stepSessionID: Session.ID) =>
  ({ type: "session.step.started", data: { sessionID: stepSessionID } }) as unknown as SessionEvent.Step.Started

/** Runs the goal plugin against stubbed domains: plugin storage in memory, and RPC that records what it publishes. */
const run = Effect.fnUntraced(function* (
  seed?: Goal.State,
  extra?: Record<string, Schema.Json>,
  shared?: Map<string, Schema.Json>,
  /** The 1-based `set` call that fails, so a test can make one beat fail and the next succeed. */
  failSetAt?: number,
) {
  let sets = 0
  const stored =
    shared ??
    new Map<string, Schema.Json>([
      ...(seed ? ([[`session:${sessionID}`, seed]] as const) : []),
      ...Object.entries(extra ?? {}),
    ])
  const changed: unknown[] = []
  const handlers: { get?: (input: { sessionID: string }) => Effect.Effect<Goal.State | null> } = {}
  const events = yield* Queue.unbounded<Watched>()
  const commands: CommandDefinition[] = []
  const info = (id: Session.ID) =>
    // SAFETY: the plugin reads only the id, parent, title and creation time of a Session.
    ({
      id,
      parentID: parents[id],
      title: "Release",
      time: { created: DateTime.makeUnsafe(0) },
    }) as unknown as Session.Info
  const session: Partial<Plugin.Context["session"]> = {
    // SAFETY: these tests drive the plugin through events and commands, not its session hooks.
    hook: (() => Effect.void) as never,
    get: (input) => Effect.sync(() => info(input.sessionID)),
    update: () => Effect.void,
    synthetic: () => Effect.void as never,
  }
  yield* GoalPlugin.Plugin.effect(
    host({
      session,
      storage: {
        get: (key) => Effect.sync(() => stored.get(key)),
        set: (key, value) =>
          Effect.sync(() => {
            sets++
            if (sets === failSetAt) throw new Error("storage hiccup")
            stored.set(key, value)
          }),
        remove: (key) => Effect.sync(() => void stored.delete(key)),
        scan: (options) =>
          Effect.sync(() => ({
            entries: [...stored]
              .filter(([key]) => key.startsWith(options.prefix))
              .map(([key, value]) => ({ key, value })),
          })),
      },
      rpc: Object.assign(
        () => {
          throw new Error("unused rpc.client")
        },
        {
          // SAFETY: the goal plugin registers one RPC, whose `get` handler and `changed` events these tests observe.
          register: ((_definition: unknown, registered: typeof handlers) =>
            Effect.sync(() => {
              handlers.get = registered.get
              return {
                dispose: Effect.void,
                events: { emit: (_name: string, data: unknown) => Effect.sync(() => void changed.push(data)) },
              }
            })) as never,
        },
      ),
      // SAFETY: the plugin only filters the stream by event type.
      event: { subscribe: () => Stream.fromQueue(events) as never },
      command: {
        list: () => Effect.die("unused command.list"),
        transform: (callback) =>
          Effect.sync(() => callback({ add: (definition) => void commands.push(definition) })) as never,
        reload: () => Effect.die("unused command.reload"),
      },
    }),
  )
  // Let the forked event watcher and startup sweep start.
  yield* Effect.yieldNow
  return {
    goal: () =>
      Option.getOrUndefined(Schema.decodeUnknownOption(Goal.State)(stored.get(`session:${sessionID}`))),
    stored,
    changed,
    get: () => handlers.get?.({ sessionID }) ?? Effect.die("the goal RPC was not registered"),
    command: (text: string) =>
      Effect.forEach(commands, (definition) =>
        definition.execute({ sessionID, prompt: { text }, delivery: "steer" }).pipe(Effect.orDie),
      ),
    emit: (type: Execution["type"]) =>
      Queue.offer(events, execution(type)).pipe(Effect.andThen(Effect.yieldNow), Effect.andThen(Effect.yieldNow)),
    step: (stepSessionID: Session.ID) =>
      Queue.offer(events, step(stepSessionID)).pipe(Effect.andThen(Effect.yieldNow), Effect.andThen(Effect.yieldNow)),
  }
})

describe("goal plugin waiting", () => {
  it.effect("advances the goal revision on pause and resume within one clock tick", () =>
    Effect.gen(function* () {
      const plugin = yield* run()
      yield* plugin.command("Ship the release")
      const original = yield* plugin.get()
      yield* plugin.command("pause")
      const paused = yield* plugin.get()
      yield* plugin.command("resume")
      const resumed = yield* plugin.get()
      expect(paused!.updatedAt).toBeGreaterThan(original!.updatedAt)
      expect(resumed!.updatedAt).toBeGreaterThan(paused!.updatedAt)
      expect(resumed).toEqual(plugin.goal() ?? null)
    }),
  )

  it.effect("pauses a goal an earlier server process left active when the plugin starts", () =>
    Effect.gen(function* () {
      const plugin = yield* run({
        id: "goal-earlier",
        objective: "Ship the release",
        status: "active",
        rounds: 1,
        maxRounds: 50,
        boot: "an-earlier-process",
        updatedAt: 0,
      })

      expect(plugin.goal()).toMatchObject({
        status: "paused",
        reason: "The server restarted while the goal was active",
      })
    }),
  )

  it.effect("leaves a goal running while the process that armed it still heartbeats", () =>
    Effect.gen(function* () {
      // A second server on the same database starts while this goal's owner is alive: the owner's fresh
      // heartbeat says the goal is still being driven, so the sweep must leave it alone.
      const plugin = yield* run(
        {
          id: "goal-live-owner",
          objective: "Ship the release",
          status: "active",
          rounds: 1,
          maxRounds: 50,
          boot: "a-live-process",
          updatedAt: 0,
        },
        { "process:a-live-process": { at: 0 } },
      )
      expect(plugin.goal()).toMatchObject({ status: "active" })
    }),
  )

  it.effect("pauses a goal whose owning process stopped heartbeating, and drops the stale heartbeat", () =>
    Effect.gen(function* () {
      const plugin = yield* run(
        {
          id: "goal-dead-owner",
          objective: "Ship the release",
          status: "active",
          rounds: 1,
          maxRounds: 50,
          boot: "a-dead-process",
          updatedAt: 0,
        },
        { "process:a-dead-process": { at: -Duration.toMillis(GoalPlugin.HEARTBEAT_TTL) - 1 } },
      )
      expect(plugin.goal()).toMatchObject({
        status: "paused",
        reason: "The server restarted while the goal was active",
      })
      expect(plugin.stored.has("process:a-dead-process")).toBe(false)
    }),
  )

  it.effect("pauses a goal once its owner's heartbeat goes stale, not only at startup", () =>
    Effect.gen(function* () {
      // A server restart inside the TTL reads the predecessor's fresh heartbeat as alive, so the startup sweep
      // leaves the goal alone; once that record goes stale, the next beat's sweep must pause it.
      const plugin = yield* run(
        {
          id: "goal-stale-owner",
          objective: "Ship the release",
          status: "active",
          rounds: 1,
          maxRounds: 50,
          boot: "a-stopping-process",
          updatedAt: 0,
        },
        { "process:a-stopping-process": { at: 0 } },
      )
      expect(plugin.goal()).toMatchObject({ status: "active" })

      yield* TestClock.adjust(Duration.subtract(GoalPlugin.HEARTBEAT_TTL, GoalPlugin.HEARTBEAT_INTERVAL))
      expect(plugin.goal()).toMatchObject({ status: "active" })
      yield* TestClock.adjust(GoalPlugin.HEARTBEAT_INTERVAL)
      expect(plugin.goal()).toMatchObject({
        status: "paused",
        reason: "The server restarted while the goal was active",
      })
      expect(plugin.stored.has("process:a-stopping-process")).toBe(false)
    }),
  )

  it.effect("reads as dead right away after a clean shutdown", () =>
    Effect.gen(function* () {
      // A clean shutdown removes this process's heartbeat, so a server that restarts inside the TTL does not
      // read its predecessor as alive and leave its goals running.
      const plugin = yield* Effect.scoped(run())
      expect([...plugin.stored.keys()].some((key) => key.startsWith("process:"))).toBe(false)
    }),
  )

  it.effect("keeps the process's heartbeat while another instance is still running", () =>
    Effect.gen(function* () {
      // The plugin runs once per Location, but the heartbeat record is process-wide: closing one Location's
      // instance must not drop it while another Location still drives goals. The two instances share one
      // storage, the way two Locations of one process share the plugin's database records.
      const shared = new Map<string, Schema.Json>()
      yield* run(undefined, undefined, shared)
      const key = [...shared.keys()].find((key) => key.startsWith("process:"))
      expect(key).toBeString()

      // Opening and closing a second instance leaves the record with its owner, whose beat keeps refreshing it.
      yield* Effect.scoped(run(undefined, undefined, shared))
      expect(shared.get(key!)).toMatchObject({ at: 0 })
      yield* TestClock.adjust(GoalPlugin.HEARTBEAT_INTERVAL)
      expect(shared.get(key!)).toMatchObject({ at: Duration.toMillis(GoalPlugin.HEARTBEAT_INTERVAL) })
    }),
  )

  it.effect("refreshes its own heartbeat while it runs", () =>
    Effect.gen(function* () {
      const plugin = yield* run()
      const key = [...plugin.stored.keys()].find((key) => key.startsWith("process:"))
      expect(key).toBeString()
      expect(plugin.stored.get(key!)).toMatchObject({ at: 0 })

      yield* TestClock.adjust(GoalPlugin.HEARTBEAT_INTERVAL)
      expect(plugin.stored.get(key!)).toMatchObject({ at: Duration.toMillis(GoalPlugin.HEARTBEAT_INTERVAL) })
    }),
  )

  it.effect("keeps beating after one failed beat", () =>
    Effect.gen(function* () {
      // A transient storage failure must not end the heartbeat loop: the process still drives its goals, and
      // another server would pause them once the record went stale.
      const plugin = yield* run(undefined, undefined, undefined, 2)
      const key = [...plugin.stored.keys()].find((key) => key.startsWith("process:"))!
      expect(plugin.stored.get(key)).toMatchObject({ at: 0 })

      // The first periodic beat fails; the next one must still land.
      yield* TestClock.adjust(Duration.times(GoalPlugin.HEARTBEAT_INTERVAL, 2))
      expect(plugin.stored.get(key)).toMatchObject({
        at: Duration.toMillis(Duration.times(GoalPlugin.HEARTBEAT_INTERVAL, 2)),
      })
    }),
  )

  it.effect("pauses a goal that sits idle past the limit, and not while the Session keeps running", () =>
    Effect.gen(function* () {
      const plugin = yield* run()
      yield* plugin.command("Ship the release")
      expect(plugin.goal()).toMatchObject({ status: "active" })

      // Waiting on background work: the execution ended with the goal still active.
      yield* plugin.emit("session.execution.succeeded")
      yield* TestClock.adjust(Duration.subtract(GoalPlugin.WAIT_LIMIT, Duration.minutes(1)))
      // The background work reports: the Session runs again, which cancels the wait.
      yield* plugin.emit("session.execution.started")
      yield* TestClock.adjust(Duration.minutes(5))
      expect(plugin.goal()).toMatchObject({ status: "active" })

      yield* plugin.emit("session.execution.succeeded")
      yield* TestClock.adjust(GoalPlugin.WAIT_LIMIT)
      expect(plugin.goal()).toMatchObject({
        status: "paused",
        reason: "Nothing ran for 30 minutes while the goal waited on background work",
      })
    }),
  )

  it.effect("keeps waiting while a descendant Session keeps running steps", () =>
    Effect.gen(function* () {
      const plugin = yield* run()
      yield* plugin.command("Ship the release")
      yield* plugin.emit("session.execution.succeeded")

      // A subagent below the goal Session works past the limit; each of its steps restarts the wait.
      yield* TestClock.adjust(Duration.subtract(GoalPlugin.WAIT_LIMIT, Duration.minutes(1)))
      yield* plugin.step(child)
      yield* TestClock.adjust(Duration.subtract(GoalPlugin.WAIT_LIMIT, Duration.minutes(1)))
      yield* plugin.step(grandchild)
      yield* TestClock.adjust(Duration.subtract(GoalPlugin.WAIT_LIMIT, Duration.minutes(1)))
      expect(plugin.goal()).toMatchObject({ status: "active" })

      // Another Session's steps say nothing about this goal's work.
      yield* plugin.step(unrelated)
      yield* TestClock.adjust(Duration.minutes(2))
      expect(plugin.goal()).toMatchObject({
        status: "paused",
        reason: "Nothing ran for 30 minutes while the goal waited on background work",
      })
    }),
  )

  it.effect("never overwrites what the user did after the loop decided", () =>
    Effect.gen(function* () {
      const plugin = yield* run()
      yield* plugin.command("Ship the release")
      yield* plugin.emit("session.execution.succeeded")
      yield* plugin.command("pause")

      // The wait was decided on the active goal; the user's pause since then wins.
      yield* TestClock.adjust(GoalPlugin.WAIT_LIMIT)
      expect(plugin.goal()).toMatchObject({ status: "paused", reason: "Paused by the user" })
    }),
  )

  it.effect("serves the goal over RPC and publishes every change", () =>
    Effect.gen(function* () {
      const plugin = yield* run()
      expect(yield* plugin.get()).toBeNull()

      yield* plugin.command("Ship the release")
      yield* plugin.command("pause")
      expect(yield* plugin.get()).toMatchObject({ objective: "Ship the release", status: "paused" })
      yield* plugin.command("clear")

      expect(yield* plugin.get()).toBeNull()
      expect(plugin.changed).toMatchObject([
        { sessionID, goal: { objective: "Ship the release", status: "active" } },
        { sessionID, goal: { status: "paused", reason: "Paused by the user" } },
        { sessionID, goal: null },
      ])
    }),
  )
})
