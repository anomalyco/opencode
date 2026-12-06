import { describe, expect } from "bun:test"
import { DateTime, Deferred, Duration, Effect, Fiber, Option, Queue, Schema, Stream } from "effect"
import { TestClock } from "effect/testing"
import { AIError, InvalidRequestError } from "@opencode/ai/effect"
import type { Plugin } from "@opencode/plugin/effect"
import type { CommandDefinition } from "@opencode/plugin/effect/command"
import { Event } from "@opencode/schema/event"
import { Goal } from "@opencode/schema/goal"
import { GoalPlugin } from "@opencode/core/plugin/goal"
import { Session } from "@opencode/core/session"
import type { SessionEvent } from "@opencode/core/session/event"
import { it } from "../lib/effect"
import { host } from "./host"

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

const done = () => Effect.succeed({ text: '{"verdict":"done","reason":"Done."}' })

/**
 * Runs the goal plugin against stubbed domains: plugin storage in memory, and RPC that records what it publishes.
 * `review` answers the goal reviewer; by default it finds the goal met. `admit`, when given, holds every synthetic
 * message until it completes.
 * `yieldOnRead` makes every storage read yield after it reads, as an asynchronous
 * store does, so concurrent commands interleave.
 */
const run = Effect.fnUntraced(function* (
  seed?: Goal.State,
  review: () => Effect.Effect<{ text: string }, AIError> = done,
  options: { readonly admit?: Deferred.Deferred<void, Error>; readonly yieldOnRead?: boolean } = {},
) {
  const admit = options.admit
  const events = yield* Queue.unbounded<Watched>()
  const publish = (event: Watched) =>
    Queue.offer(events, event).pipe(Effect.andThen(Effect.yieldNow), Effect.andThen(Effect.yieldNow))
  const synthetics: string[] = []
  const deliveries: Array<string | undefined> = []
  const descriptions: string[] = []
  let compacts = 0
  const stored = new Map<string, Schema.Json>(seed ? [[`session:${sessionID}`, seed]] : [])
  const wrote: Schema.Json[] = []
  const changed: unknown[] = []
  const handlers: { get?: (input: { sessionID: string }) => Effect.Effect<Goal.State | null> } = {}
  const idleHooks: Array<(event: { sessionID: Session.ID; background: ReadonlyArray<never> }) => Effect.Effect<void>> =
    []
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
    // SAFETY: these tests drive the plugin through events and commands, not through real model work.
    hook: ((name: string, handler: unknown) => {
      if (name === "experimental.idle")
        idleHooks.push(
          handler as (event: { sessionID: Session.ID; background: ReadonlyArray<never> }) => Effect.Effect<void>,
        )
      return Effect.void
    }) as never,
    get: (input) => Effect.sync(() => info(input.sessionID)),
    update: () => Effect.void,
    // SAFETY: the plugin ignores what an admitted synthetic message returns.
    synthetic: ((input: { text: string; description?: string; delivery?: string }) =>
      (admit ? Deferred.await(admit) : Effect.void).pipe(
        Effect.andThen(
          Effect.sync(() => {
            synthetics.push(input.text)
            deliveries.push(input.delivery)
            if (input.description !== undefined) descriptions.push(input.description)
          }),
        ),
      )) as never,
    // SAFETY: the plugin reads only the text of the reviewer's answer.
    generate: (() => review()) as never,
    // SAFETY: with no goal message in view, `usedTools` counts the round as progress.
    context: () => Effect.succeed([]) as never,
    // SAFETY: the plugin ignores what an admitted compaction returns.
    compact: (() =>
      Effect.sync(() => {
        compacts++
      })) as never,
  }
  yield* GoalPlugin.Plugin.effect(
    host({
      session,
      storage: {
        get: (key) =>
          Effect.sync(() => stored.get(key)).pipe(
            Effect.tap(() => (options.yieldOnRead ? Effect.yieldNow : Effect.void)),
          ),
        set: (key, value) =>
          Effect.sync(() => {
            stored.set(key, value)
            wrote.push(value)
          }),
        remove: (key) => Effect.sync(() => void stored.delete(key)),
        scan: (options) =>
          Effect.sync(() => ({
            entries: [...stored].flatMap(([key, value]) => (key.startsWith(options.prefix) ? [{ key, value }] : [])),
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
    goal: () => Option.getOrUndefined(Schema.decodeUnknownOption(Goal.State)(stored.get(`session:${sessionID}`))),
    changed,
    wrote,
    synthetics,
    deliveries,
    descriptions,
    compacts: () => compacts,
    get: () => handlers.get?.({ sessionID }) ?? Effect.die("the goal RPC was not registered"),
    put: (goal: Goal.State) => Effect.sync(() => void stored.set(`session:${sessionID}`, goal)),
    command: (text: string, delivery: "steer" | "queue" = "steer") =>
      Effect.forEach(commands, (definition) =>
        definition.execute({ sessionID, prompt: { text }, delivery }).pipe(Effect.orDie),
      ),
    // The message of a command that must fail; `files` stands in for any attachment.
    attempt: (text: string, files?: ReadonlyArray<{ uri: string }>) =>
      Effect.forEach(commands, (definition) =>
        definition.execute({ sessionID, prompt: { text, files }, delivery: "steer" }),
      ).pipe(
        Effect.flip,
        Effect.map((error) => (error instanceof Error ? error.message : String(error))),
      ),
    idle: () => idleHooks[0]?.({ sessionID, background: [] }) ?? Effect.die("the idle hook was not registered"),
    emit: (type: Execution["type"]) => publish(execution(type)),
    step: (stepSessionID: Session.ID) => publish(step(stepSessionID)),
  }
})

describe("goal plugin waiting", () => {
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

  it.effect("pauses a waiting goal after a queued objective is added", () =>
    Effect.gen(function* () {
      const plugin = yield* run()
      yield* plugin.command("Ship the release")
      yield* plugin.emit("session.execution.succeeded")
      yield* TestClock.adjust(Duration.minutes(10))
      yield* plugin.command("Then write the changelog")
      expect(plugin.goal()).toMatchObject({ status: "active", queue: ["Then write the changelog"] })

      // The queue append moved `updatedAt`; the timer must pause the state as it is now, not the stale snapshot.
      yield* TestClock.adjust(GoalPlugin.WAIT_LIMIT)
      expect(plugin.goal()).toMatchObject({
        status: "paused",
        queue: ["Then write the changelog"],
        reason: "Nothing ran for 30 minutes while the goal waited on background work",
      })
    }),
  )

  it.effect("keeps every objective two commands queue at the same time", () =>
    Effect.gen(function* () {
      const plugin = yield* run(undefined, undefined, { yieldOnRead: true })
      yield* plugin.command("Ship the release")
      yield* Effect.all([plugin.command("Write the changelog"), plugin.command("Tag the release")], {
        concurrency: "unbounded",
      })
      expect(plugin.goal()?.queue).toHaveLength(2)
      expect(plugin.goal()?.queue).toEqual(expect.arrayContaining(["Write the changelog", "Tag the release"]))
    }),
  )

  it.effect("drops a wait-limit pause decided before the goal was paused and resumed", () =>
    Effect.gen(function* () {
      const plugin = yield* run()
      yield* plugin.command("Ship the release")
      yield* plugin.emit("session.execution.succeeded")
      yield* TestClock.adjust(Duration.minutes(10))
      yield* plugin.command("pause")
      yield* plugin.command("resume")
      // The limit counted from before the pause ends now; it belonged to the goal the resume replaced.
      yield* TestClock.adjust(Duration.subtract(GoalPlugin.WAIT_LIMIT, Duration.minutes(10)))
      expect(plugin.goal()).toMatchObject({ objective: "Ship the release", status: "active" })
    }),
  )

  it.effect("sends the resume continuation the way the command was sent", () =>
    Effect.gen(function* () {
      const plugin = yield* run()
      yield* plugin.command("Ship the release", "queue")
      yield* plugin.command("pause")
      yield* plugin.command("resume", "queue")
      expect(plugin.deliveries).toEqual(["queue", "queue"])
    }),
  )

  it.effect("promotes a queued goal with one write, without a completed intermediate state", () =>
    Effect.gen(function* () {
      const plugin = yield* run()
      yield* plugin.command("First goal")
      yield* plugin.command("Second goal")
      yield* plugin.idle()

      expect(plugin.goal()).toMatchObject({ objective: "Second goal", status: "active", rounds: 0 })
      const statuses = plugin.wrote.flatMap((value) => {
        const goal = Option.getOrUndefined(Schema.decodeUnknownOption(Goal.State)(value))
        return goal === undefined ? [] : [goal.status]
      })
      // The first goal is replaced directly, so no "complete" state is published between the two active goals.
      expect(statuses).toEqual(["active", "active", "active"])
    }),
  )

  it.effect("pauses at the round limit and keeps the queued objectives", () =>
    Effect.gen(function* () {
      const plugin = yield* run()
      yield* plugin.command("First goal")
      const current = plugin.goal()
      if (!current) throw new Error("the goal was not set")
      yield* plugin.put({ ...current, rounds: current.maxRounds })
      yield* plugin.command("Second goal")

      yield* plugin.idle()
      expect(plugin.goal()).toMatchObject({
        objective: "First goal",
        status: "paused",
        reason: `Reached the limit of ${GoalPlugin.MAX_ROUNDS} rounds`,
        queue: ["Second goal"],
      })
    }),
  )

  it.effect("rejects attachments on pause, resume and clear without changing the goal", () =>
    Effect.gen(function* () {
      const plugin = yield* run()
      yield* plugin.command("Ship the release")
      const before = plugin.goal()

      for (const control of ["pause", "resume", "clear"]) {
        expect(yield* plugin.attempt(control, [{ uri: "file:///tmp/notes.md" }])).toBe(
          "Attachments are only allowed with a new goal objective.",
        )
      }
      expect(plugin.goal()).toEqual(before)
    }),
  )

  it.effect("describes the goal and its queue when /goal has no text", () =>
    Effect.gen(function* () {
      const plugin = yield* run()
      expect(yield* plugin.attempt("")).toBe("Usage: /goal <objective> | pause | resume | clear")

      yield* plugin.command("Ship the release")
      yield* plugin.command("Write the changelog")
      yield* plugin.command("Tag the version")
      const described = yield* plugin.attempt("")
      expect(described).toContain("Goal active: Ship the release")
      expect(described).toContain("2 more goals queued")
    }),
  )

  it.effect("rejects an objective over the length limit, whether it starts or queues", () =>
    Effect.gen(function* () {
      const plugin = yield* run()
      const long = "x".repeat(GoalPlugin.MAX_OBJECTIVE + 1)
      expect(yield* plugin.attempt(long)).toContain(`limited to ${GoalPlugin.MAX_OBJECTIVE} characters`)
      expect(plugin.goal()).toBeUndefined()

      yield* plugin.command("Ship the release")
      expect(yield* plugin.attempt(long)).toContain(`limited to ${GoalPlugin.MAX_OBJECTIVE} characters`)
      expect(plugin.goal()?.queue).toBeUndefined()
    }),
  )

  it.effect("queues behind a paused goal and starts the queue in order", () =>
    Effect.gen(function* () {
      const plugin = yield* run()
      yield* plugin.command("First goal")
      yield* plugin.command("pause")
      yield* plugin.command('"Second goal"')
      yield* plugin.command("Third goal")
      expect(plugin.goal()).toMatchObject({ status: "paused", queue: ["Second goal", "Third goal"] })

      // A paused goal is not judged; resuming it keeps the queue.
      yield* plugin.idle()
      expect(plugin.goal()).toMatchObject({ objective: "First goal", status: "paused" })
      yield* plugin.command("resume")
      expect(plugin.goal()).toMatchObject({ objective: "First goal", status: "active", rounds: 1 })

      yield* plugin.idle()
      expect(plugin.goal()).toMatchObject({ objective: "Second goal", status: "active", queue: ["Third goal"] })
      yield* plugin.idle()
      expect(plugin.goal()).toMatchObject({ objective: "Third goal", status: "active" })
      expect(plugin.goal()?.queue).toBeUndefined()
      yield* plugin.idle()
      expect(plugin.goal()).toMatchObject({ objective: "Third goal", status: "complete", reason: "Done." })

      // A complete goal is replaced, not queued behind.
      yield* plugin.command("Fourth goal")
      expect(plugin.goal()).toMatchObject({ objective: "Fourth goal", status: "active" })
      expect(plugin.goal()?.queue).toBeUndefined()
    }),
  )

  it.effect("sets a quoted subcommand word as the objective", () =>
    Effect.gen(function* () {
      const plugin = yield* run()
      yield* plugin.command('"pause"')
      expect(plugin.goal()).toMatchObject({ objective: "pause", status: "active" })
      yield* plugin.command("pause")
      expect(plugin.goal()).toMatchObject({ objective: "pause", status: "paused", reason: "Paused by the user" })
    }),
  )

  it.effect("drops a verdict decided before the user paused and resumed the goal", () =>
    Effect.gen(function* () {
      for (const verdict of ['{"verdict":"continue","reason":"Stale."}', '{"verdict":"blocked","reason":"Stale."}']) {
        const judging = yield* Deferred.make<void>()
        const release = yield* Deferred.make<void>()
        const plugin = yield* run(undefined, () =>
          Deferred.succeed(judging, undefined).pipe(
            Effect.andThen(Deferred.await(release)),
            Effect.as({ text: verdict }),
          ),
        )
        yield* plugin.command("Ship it")
        const reviewing = yield* plugin.idle().pipe(Effect.forkChild({ startImmediately: true }))
        yield* Deferred.await(judging)
        yield* plugin.command("pause")
        yield* plugin.command("resume")
        yield* Deferred.succeed(release, undefined)
        yield* Fiber.await(reviewing)

        // Only the kickoff and the resume continuation: the stale verdict neither continues nor pauses the goal.
        expect(plugin.goal()).toMatchObject({ status: "active", rounds: 1 })
        expect(plugin.goal()?.reason).toBeUndefined()
        expect(plugin.synthetics).toHaveLength(2)
      }
    }),
  )

  it.effect("compacts once per round again after the goal is paused and resumed", () =>
    Effect.gen(function* () {
      const plugin = yield* run(undefined, () =>
        Effect.fail(
          new AIError({ reason: new InvalidRequestError({ message: "Too long", classification: "context-overflow" }) }),
        ),
      )
      yield* plugin.command("Ship it")
      const current = plugin.goal()
      if (!current) throw new Error("the goal was not set")
      // Round 1, the round a resume starts at.
      yield* plugin.put({ ...current, rounds: 1 })
      yield* plugin.idle()
      expect(plugin.compacts()).toBe(1)

      // The user pauses while the compaction runs, so the hook that follows finds the goal paused.
      yield* plugin.command("pause")
      yield* plugin.idle()
      yield* plugin.command("resume")
      yield* plugin.idle()
      expect(plugin.compacts()).toBe(2)
      expect(plugin.goal()).toMatchObject({ status: "active" })

      // A second overflow in the same round still pauses.
      yield* plugin.idle()
      expect(plugin.goal()).toMatchObject({
        status: "paused",
        reason: "The goal reviewer's request is too large for the model",
      })
    }),
  )

  it.effect("unquotes only an objective that is one quoted string", () =>
    Effect.gen(function* () {
      const cases: ReadonlyArray<readonly [string, string]> = [
        ['"Ship the release"', "Ship the release"],
        ["“Tag the version”", "Tag the version"],
        ["'don't stop'", "don't stop"],
        ["‘don’t stop’", "don’t stop"],
        [`"Fix the parser's bug"`, "Fix the parser's bug"],
        ["“Fix the “parser””", "Fix the “parser”"],
        ["'the 90's'", "the 90's"],
        ["‘the 90’s’", "the 90’s"],
        ["'🎉's party'", "🎉's party"],
        ["'café's menu'", "café's menu"],
        // An apostrophe that only borders a word is ambiguous, so the text is kept as typed.
        ["'the players' scores'", "'the players' scores'"],
        // Several quoted parts, not one quoted string.
        ['"Fix" the "parser"', '"Fix" the "parser"'],
        ["‘a’ or ‘b’", "‘a’ or ‘b’"],
        ['"unbalanced', '"unbalanced'],
      ]
      for (const [input, objective] of cases) {
        const plugin = yield* run()
        yield* plugin.command(input)
        expect(plugin.goal()?.objective).toBe(objective)
      }
    }),
  )

  it.effect("puts the paused goal back when its resume continuation is not admitted", () =>
    Effect.gen(function* () {
      const plugin = yield* run()
      yield* plugin.command("Ship the release")
      yield* plugin.command("pause")
      const paused = plugin.goal()

      const admit = yield* Deferred.make<void, Error>()
      const resume = yield* run(paused, undefined, { admit })
      const command = yield* resume.command("resume").pipe(Effect.forkChild({ startImmediately: true }))
      expect(resume.goal()).toMatchObject({ status: "active" })
      // Admission fails, as when the Session was deleted meanwhile.
      yield* Deferred.fail(admit, new Error("The continuation was not admitted"))
      yield* Fiber.await(command)
      expect(resume.goal()).toEqual(paused)
    }),
  )

  it.effect("never cuts an emoji in half in the kickoff notice", () =>
    Effect.gen(function* () {
      const plugin = yield* run()
      yield* plugin.command("a".repeat(118) + "🎉 then ship the release")
      expect(plugin.descriptions.at(-1)).toBe(`Goal: ${"a".repeat(118)}🎉…`)
      yield* plugin.command("clear")
      yield* plugin.command("a".repeat(118) + "🇺🇸 then ship the release")
      expect(plugin.descriptions.at(-1)).toBe(`Goal: ${"a".repeat(118)}🇺🇸…`)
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
