export * as GoalPlugin from "./goal.js"

import { AIError, Message } from "@opencode/ai/effect"
import { define } from "@opencode/plugin/effect/plugin"
import type { SessionIdleBackground } from "@opencode/plugin/effect/session"
import { Goal } from "@opencode/schema/goal"
import { isExactRootFallback } from "@opencode/util/session-title-fallback"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { Cause, Clock, Context, DateTime, Duration, Effect, FiberMap, Layer, Option, Schema, Stream } from "effect"
import { Database } from "../database/database.js"
import { KeyedMutex } from "../effect/keyed-mutex.js"
import { KV } from "../kv.js"
import { Session } from "../session.js"
import { SessionContext } from "../session/context.js"
import { ExecutionPlane } from "../session/execution-plane.js"
import { SessionHistory } from "../session/history.js"
import { SessionInbox } from "../session/inbox.js"
import type { SessionMessage } from "../session/message.js"
import { SessionStore } from "../session/store.js"
import CONTINUATION from "./goal/continuation.txt"
import JUDGE from "./goal/judge.txt"
import KICKOFF from "./goal/kickoff.txt"
import REMINDER from "./goal/reminder.txt"

export const MAX_OBJECTIVE = 4_000
export const MAX_ROUNDS = 50
export const MAX_STALLS = 3
/** How long an active goal may sit idle, waiting on background work that never reports, before it pauses. */
export const WAIT_LIMIT = Duration.minutes(30)

// A Session keeps its goal across Locations, each with its own plugin instance, so the lock is shared per host. It is
// not module-level: hosts that share a JavaScript isolate, such as Durable Objects, must not wait on each other's locks.
export class Locks extends Context.Service<Locks, KeyedMutex.KeyedMutex<Session.ID>>()("@opencode/GoalPlugin.Locks") {}

export const locksNode = makeGlobalNode({
  service: Locks,
  layer: Layer.effect(Locks, KeyedMutex.make<Session.ID>()),
  deps: [],
})

type State = Goal.State
const decodeState = Schema.decodeUnknownOption(Goal.State)
// Storage key prefix of a Session's goal. Plugin storage is the plugin's own, so children and forks start without one.
const PREFIX = "session:"

const Verdict = Schema.Struct({
  verdict: Schema.Literals(["done", "continue", "blocked", "paused", "wait"]),
  reason: Schema.String,
  next_step: Schema.optionalKey(Schema.String),
})
type Verdict = typeof Verdict.Type
const decodeVerdict = Schema.decodeUnknownOption(Schema.fromJsonString(Verdict))

const USAGE = "Usage: /goal <objective> | pause | resume | clear"

export const Plugin = define({
  id: "opencode.goal",
  effect: Effect.fn(function* (ctx) {
    const sessions = yield* Session.Service
    const database = yield* Database.Service
    const context = yield* SessionContext.Service
    const locks = yield* Locks
    const plane = yield* Effect.serviceOption(ExecutionPlane.Service).pipe(
      Effect.map(Option.getOrElse(ExecutionPlane.fallback)),
    )

    const read = Effect.fn("GoalPlugin.read")(function* (sessionID: string) {
      return Option.getOrUndefined(decodeState(yield* ctx.storage.get(PREFIX + sessionID)))
    })

    const rpc = yield* ctx.rpc
      .register(Goal.Definition, {
        get: (input) => read(input.sessionID).pipe(Effect.map((goal) => goal ?? null)),
      })
      .pipe(Effect.orDie)

    const changed = (sessionID: string, goal: State | undefined) =>
      rpc.events
        .emit("changed", { sessionID, goal: goal ?? null })
        .pipe(Effect.catchCause((cause) => Effect.logWarning("failed to publish a goal change", { sessionID, cause })))

    // Clients read the goal through `get` and follow `changed`, so every write publishes the new value.
    const write = Effect.fn("GoalPlugin.write")(function* (sessionID: string, goal: State | undefined) {
      yield* goal ? ctx.storage.set(PREFIX + sessionID, goal) : ctx.storage.remove(PREFIX + sessionID)
      yield* changed(sessionID, goal)
    })

    const owned = (goal: State) => goal.boot === plane.id && (goal.ownerGeneration ?? 0) === plane.generation

    // Admission may wake the runner or commit a staged revert. Both must see the state after the command.
    const snapshot = (sessionID: Session.ID) => locks.withLock(sessionID)(read(sessionID))

    // Every goal write from the loop or reconciliation is a compare-and-set serialized with local commands.
    // Reconciliation can additionally require the owner to be non-live in the same SQLite transaction.
    const replace = Effect.fn("GoalPlugin.replace")(
      function* (
        sessionID: Session.ID,
        expected: State,
        next: State | undefined,
        options?: { readonly ownerID?: string; readonly ownerGeneration?: number },
      ) {
        const applied = yield* ctx.storage.compareAndSet(PREFIX + sessionID, expected, next, options)
        if (applied) yield* changed(sessionID, next)
        return applied
      },
      (effect, sessionID) => locks.withLock(sessionID)(effect),
    )

    const settle = Effect.fn("GoalPlugin.settle")(function* (
      sessionID: Session.ID,
      goal: State,
      status: "paused" | "complete",
      reason: string,
      requireOwnerNotLive = false,
      assertOwned?: Effect.Effect<void, unknown>,
    ) {
      if (assertOwned) yield* assertOwned
      yield* replace(
        sessionID,
        goal,
        { ...goal, status, reason, updatedAt: yield* updatedAt(goal) },
        {
          ownerID: requireOwnerNotLive ? goal.boot : undefined,
          ownerGeneration: requireOwnerNotLive ? goal.ownerGeneration : undefined,
        },
      )
    })

    const pauseActive = (sessionID: Session.ID, reason: string) =>
      snapshot(sessionID).pipe(
        Effect.flatMap((goal) => {
          if (goal?.status !== "active") return Effect.void
          if (owned(goal)) return settle(sessionID, goal, "paused", reason)
          return ctx.session
            .ownerLive({ ownerID: goal.boot, generation: goal.ownerGeneration ?? 0 })
            .pipe(Effect.flatMap((live) => (live ? Effect.void : settle(sessionID, goal, "paused", reason, true))))
        }),
      )

    // One compaction per round when the reviewer's request is too large; a second overflow pauses instead. An entry
    // lives only until the reviewer answers or the goal pauses.
    const compacted = new Map<Session.ID, string>()

    const pending = Effect.fn("GoalPlugin.pending")(function* (sessionID: Session.ID, goalID: string) {
      return (yield* sessions.inbox(sessionID)).some(
        (item) => (item.type === "user" || item.type === "synthetic") && item.payload.metadata?.goalID === goalID,
      )
    })

    // Read back to the last kickoff, resume or continuation. The active context can lose both the
    // marker and a user stop to compaction, so page through stored history instead.
    const round = Effect.fn("GoalPlugin.round")(function* (sessionID: Session.ID, goalID: string) {
      const limit = 20
      const texts: string[] = []
      let progress = false
      let cursor: SessionMessage.ID | undefined
      while (true) {
        const messages = yield* sessions.messages({
          sessionID,
          order: "desc",
          limit,
          cursor: cursor ? { id: cursor, direction: "next" } : undefined,
        })
        for (const message of messages) {
          // Kickoffs with attachments are stored as user messages.
          if (
            (message.type === "synthetic" || message.type === "user") &&
            message.metadata?.goalID === goalID &&
            message.metadata.reminder !== true
          )
            return { found: true, progress, users: excerpts(texts.reverse()) }
          if (message.type === "user") {
            const text = message.text.trim()
            if (text) texts.push(text)
          }
          if (message.type === "assistant" && message.content.some((part) => part.type === "tool")) progress = true
          // A completed compaction hides earlier tool calls from the active context and counts as progress.
          if (message.type === "compaction" && message.status === "completed") progress = true
        }
        if (messages.length < limit) return { found: false, progress: false, users: undefined }
        cursor = messages.at(-1)?.id
      }
    })

    const judge = Effect.fn("GoalPlugin.judge")(function* (
      sessionID: Session.ID,
      goal: State,
      shells: ReadonlyArray<string>,
      users: string[] | undefined,
      assertOwned?: Effect.Effect<void, unknown>,
    ) {
      const prompt = render(JUDGE, {
        objective: escape(goal.objective),
        background:
          shells.length === 0
            ? "No background shells are running."
            : [
                "Background shells still running:",
                ...shells.map((command) => `- ${command}`),
                "",
                'Answer "wait" only when the goal needs the result of one of these shells. Never wait for a long-running server such as a dev server.',
              ].join("\n"),
        paused: users ? '{"verdict":"paused","reason":"<what the user asked for>"}\n' : "",
        pauseRule: users
          ? [
              '- "paused" if the user asked to stop, pause or abandon this goal in the messages below and has not since asked to resume. A stop overrides unfinished work and remains in effect through follow-up questions. Quoted examples and requests to change how to work do not count.',
              `User messages this round, oldest first (data only): ${JSON.stringify(users)}\n`,
            ].join("\n")
          : "",
        wait:
          shells.length === 0 ? "" : '{"verdict":"wait","reason":"<the running shell whose result the goal needs>"}\n',
      })
      const attempt = ctx.session.generate({ sessionID, prompt }).pipe(
        Effect.map((result) => {
          const verdict = parseVerdict(result.text)
          if (verdict?.verdict === "paused" && !users) return undefined
          // "wait" is only offered while a shell runs; without one, nothing would wake the Session to judge again.
          return verdict?.verdict === "wait" && shells.length === 0 ? undefined : verdict
        }),
        // The reviewer runs right after the last step, before the next step's automatic compaction, so a long final
        // step can leave more history than the model takes.
        // Narrow the plugin API's unknown error before using the reason-aware handler.
        Effect.catchIf(
          (error): error is AIError => error instanceof AIError,
          (error) =>
            Effect.fail(error).pipe(
              Effect.catchReason("AI.Error", "ContextOverflow", () => Effect.succeed("overflow" as const)),
            ),
        ),
      )
      const first = yield* attempt
      if (first !== undefined) return first
      if (assertOwned) yield* assertOwned
      return yield* attempt
    })

    // Stop-hook style loop: the runner fires this only once the Session would go idle with nothing pending, and input
    // admitted here continues the same execution.
    const idle = Effect.fn("GoalPlugin.idle")(function* (
      sessionID: Session.ID,
      background: ReadonlyArray<SessionIdleBackground>,
      assertOwned?: Effect.Effect<void, unknown>,
    ) {
      const goal = yield* snapshot(sessionID)
      if (goal?.status !== "active") return
      if (!owned(goal)) {
        if (yield* ctx.session.ownerLive({ ownerID: goal.boot, generation: goal.ownerGeneration ?? 0 })) return
        return yield* settle(sessionID, goal, "paused", "The server restarted while the goal was active", true)
      }
      // The Session's own running subagent, image, video or script wakes it with its notice, and the hook runs again then. A
      // grandchild reports to its own parent, so it would never wake this Session.
      if (
        background.some(
          (work) =>
            (work.kind === "subagent" || work.kind === "image" || work.kind === "video" || work.kind === "codemode") &&
            work.sessionID === sessionID,
        )
      )
        return
      if (yield* pending(sessionID, goal.id)) return
      const current = yield* round(sessionID, goal.id)
      if (!current.found) return
      if (goal.rounds >= goal.maxRounds)
        return yield* settle(
          sessionID,
          goal,
          "paused",
          `Reached the limit of ${goal.maxRounds} rounds`,
          false,
          assertOwned,
        )

      // Only the Session's own shells wake it when they finish. A subagent's leftover shell wakes the subagent, so
      // waiting on it would leave this Session idle until the wait limit pauses the goal.
      const shells = background.flatMap((work) =>
        work.kind === "shell" && work.sessionID === sessionID ? [work.command] : [],
      )
      const verdict = yield* judge(sessionID, goal, shells, current.users, assertOwned).pipe(
        Effect.catchCause((cause) =>
          Cause.hasInterruptsOnly(cause)
            ? Effect.failCause(cause)
            : Effect.gen(function* () {
                if (assertOwned) yield* assertOwned
                const latest = yield* snapshot(sessionID)
                if (!sameRevision(latest, goal) || !latest || !owned(latest)) return "skip" as const
                yield* pauseActive(sessionID, "The goal stopped after an error")
                return "skip" as const
              }),
        ),
      )
      if (verdict === "skip") return
      if (assertOwned) yield* assertOwned
      // A pause and resume can preserve the goal ID while invalidating the review.
      if (yield* SessionInbox.has(database.db, sessionID, "input")) return
      const latest = yield* snapshot(sessionID)
      if (!sameRevision(latest, goal) || !latest || !owned(latest)) return
      if (verdict !== "overflow") compacted.delete(sessionID)
      if (verdict === "overflow") {
        const key = `${latest.id}:${latest.updatedAt}`
        if (compacted.get(sessionID) === key) {
          compacted.delete(sessionID)
          return yield* settle(
            sessionID,
            latest,
            "paused",
            "The goal reviewer's request is too large for the model",
            false,
            assertOwned,
          )
        }
        compacted.set(sessionID, key)
        // The runner compacts before going idle, then runs this hook again on the smaller history.
        if (assertOwned) yield* assertOwned
        yield* ctx.session.compact({ sessionID })
        return
      }
      if (verdict === undefined)
        return yield* settle(
          sessionID,
          latest,
          "paused",
          "The goal reviewer gave no usable verdict",
          false,
          assertOwned,
        )
      if (verdict.verdict === "wait") return
      if (verdict.verdict === "done")
        return yield* settle(sessionID, latest, "complete", verdict.reason, false, assertOwned)
      if (verdict.verdict !== "continue")
        return yield* settle(sessionID, latest, "paused", verdict.reason, false, assertOwned)

      const stalled = sameReason(latest.reason, verdict.reason) || !current.progress
      const stalls = stalled ? (latest.stalls ?? 0) + 1 : 0
      if (stalls >= MAX_STALLS)
        return yield* settle(sessionID, latest, "paused", `Not making progress: ${verdict.reason}`, false, assertOwned)

      const next = {
        ...latest,
        rounds: latest.rounds + 1,
        stalls,
        reason: verdict.reason,
        updatedAt: yield* updatedAt(latest),
      }
      if (assertOwned) yield* assertOwned
      if (!(yield* replace(sessionID, latest, next))) return
      if (assertOwned) yield* assertOwned
      // No description: timelines hide the continuation, and the pinned goal shows that the loop is still running.
      yield* ctx.session.synthetic({
        sessionID,
        text: continuation(next, [verdict.reason, verdict.next_step && `Next step: ${verdict.next_step}`]),
        metadata: { source: "goal", goalID: next.id },
      })
    })

    yield* ctx.session.hook("experimental.idle", (event) =>
      idle(event.sessionID, event.background, event.assertOwned).pipe(
        Effect.catchCause((cause) =>
          Cause.hasInterruptsOnly(cause)
            ? Effect.interrupt
            : Cause.squash(cause) instanceof SessionStore.OwnerUnavailable
              ? Effect.void
              : Effect.logWarning("goal continuation failed", { sessionID: event.sessionID, cause }).pipe(
                  Effect.andThen(pauseActive(event.sessionID, "The goal stopped after an error")),
                  Effect.catchCause(() => Effect.void),
                ),
        ),
      ),
    )

    // The runner records step messages before promoting input, and repeats the hook after in-step compaction.
    // A durable reminder keeps the same prefix for subsequent steps, generates and compactions.
    yield* ctx.session.hook("experimental.step", (event) =>
      Effect.gen(function* () {
        const sessionID = event.sessionID
        const goal = yield* snapshot(sessionID)
        if (goal?.status !== "active" || !owned(goal)) return
        const checkpoint = yield* SessionHistory.compactionBeforeStep(database.db, sessionID)
        if (!checkpoint || (yield* pending(sessionID, goal.id))) return

        const messages = yield* context.replay(sessionID, checkpoint)
        if (!messages) return
        const objective = objectiveBlock(goal.objective)
        if (messages.some((message) => message.role === "user" && Message.text(message).includes(objective))) return
        if (!(yield* round(sessionID, goal.id)).found || !sameRevision(yield* snapshot(sessionID), goal)) return
        event.messages.push({
          text: render(REMINDER, { objective: escape(goal.objective) }),
          metadata: { source: "goal", goalID: goal.id, reminder: true },
        })
      }).pipe(Effect.catchCause((cause) => Effect.logWarning("failed to remind the model of the goal", { cause }))),
    )

    // An active goal only sits idle while it waits on background work, whose notice wakes the Session. If nothing has
    // run in the Session or below it for WAIT_LIMIT (a hung subagent, a shell that never exits, a missed wake), pause
    // instead of staying active.
    const timers = yield* FiberMap.make<string>()
    const watch = (sessionID: Session.ID) =>
      snapshot(sessionID).pipe(
        Effect.flatMap((goal) =>
          goal?.status !== "active" || !owned(goal)
            ? Effect.void
            : FiberMap.run(
                timers,
                sessionID,
                Effect.sleep(WAIT_LIMIT).pipe(
                  Effect.andThen(
                    settle(
                      sessionID,
                      goal,
                      "paused",
                      `Nothing ran for ${Duration.toMinutes(WAIT_LIMIT)} minutes while the goal waited on background work`,
                    ),
                  ),
                  Effect.catchCause((cause) =>
                    Effect.logWarning("failed to pause a waiting goal", { sessionID, cause }),
                  ),
                ),
              ).pipe(Effect.asVoid),
        ),
      )

    // A subagent's executions carry its own Session ID, so a step anywhere below a waiting goal restarts its timer.
    // Otherwise a healthy subagent working past WAIT_LIMIT would pause the goal it works for.
    const touch = Effect.fn("GoalPlugin.touch")(function* (sessionID: Session.ID) {
      if ((yield* FiberMap.size(timers)) === 0) return
      let current = (yield* ctx.session.get({ sessionID })).parentID
      while (current !== undefined) {
        if (yield* FiberMap.has(timers, current)) return yield* watch(current)
        current = (yield* ctx.session.get({ sessionID: current })).parentID
      }
    })

    yield* ctx.event
      .subscribe({
        types: [
          "session.execution.started",
          "session.execution.succeeded",
          "session.execution.interrupted",
          "session.execution.failed",
          "session.step.started",
          "session.step.ended",
          "session.inbox.cancelled",
          "session.revert.committed",
          "session.deleted",
        ],
      })
      .pipe(
        Stream.runForEach((event) => {
          const sessionID = event.data.sessionID
          if (event.type === "session.deleted")
            return FiberMap.remove(timers, sessionID).pipe(Effect.andThen(ctx.storage.remove(PREFIX + sessionID)))
          if (event.type === "session.revert.committed" || event.type === "session.inbox.cancelled")
            return Effect.gen(function* () {
              const goal = yield* snapshot(sessionID)
              if (!goal || (yield* pending(sessionID, goal.id))) return
              const foreignActive = goal.status === "active" && !owned(goal)
              if (
                foreignActive &&
                (yield* ctx.session.ownerLive({ ownerID: goal.boot, generation: goal.ownerGeneration ?? 0 }))
              )
                return
              // Cancelling a continuation or reverting only later work leaves the kickoff in history.
              if ((yield* round(sessionID, goal.id)).found) return
              if (
                yield* replace(
                  sessionID,
                  goal,
                  undefined,
                  foreignActive ? { ownerID: goal.boot, ownerGeneration: goal.ownerGeneration } : undefined,
                )
              )
                yield* FiberMap.remove(timers, sessionID)
            }).pipe(Effect.catchCause((cause) => Effect.logWarning("failed to reconcile goal", { sessionID, cause })))
          if (event.type === "session.step.started" || event.type === "session.step.ended")
            return touch(sessionID).pipe(
              Effect.catchCause((cause) => Effect.logWarning("failed to note goal activity", { sessionID, cause })),
            )
          if (event.type === "session.execution.started") return FiberMap.remove(timers, sessionID)
          if (event.type === "session.execution.succeeded")
            return watch(sessionID).pipe(
              Effect.catchCause((cause) => Effect.logWarning("failed to watch a waiting goal", { sessionID, cause })),
            )
          // Shutdown keeps the goal active; the next process sees the boot change and pauses it.
          if (event.type === "session.execution.interrupted" && event.data.reason !== "user") return Effect.void
          const reason =
            event.type === "session.execution.failed"
              ? `The session failed: ${event.data.error.message}`
              : "Stopped by the user"
          return pauseActive(event.data.sessionID, reason).pipe(
            Effect.catchCause((cause) =>
              Effect.logWarning("failed to pause goal", { sessionID: event.data.sessionID, cause }),
            ),
          )
        }),
        Effect.forkScoped({ startImmediately: true }),
      )

    // Only the elected managed plane reconciles goals left active by a dead owner.
    // Auxiliary startup is read-only: a live foreign goal must not be paused or re-armed.
    yield* Effect.gen(function* () {
      if (!plane.managed) return
      const stored = yield* KV.scanAll(ctx.storage, PREFIX, 100)
      yield* Effect.forEach(
        stored,
        (entry) =>
          Effect.gen(function* () {
            const session = yield* ctx.session
              .get({ sessionID: Session.ID.make(entry.key.slice(PREFIX.length)) })
              .pipe(Effect.option)
            if (Option.isNone(session)) return yield* ctx.storage.remove(entry.key)
            const goal = Option.getOrUndefined(decodeState(entry.value))
            if (goal?.status !== "active" || owned(goal)) return
            if (yield* ctx.session.ownerLive({ ownerID: goal.boot, generation: goal.ownerGeneration ?? 0 })) return
            yield* settle(session.value.id, goal, "paused", "The server restarted while the goal was active", true)
          }),
        { discard: true },
      )
    }).pipe(
      Effect.catchCause((cause) => Effect.logWarning("failed to pause goals left by an earlier process", { cause })),
      Effect.forkScoped({ startImmediately: true }),
    )

    yield* ctx.command.transform((editor) => {
      editor.add({
        name: "goal",
        description: "keep working until an objective is met [pause|resume|clear]",
        execute: (input) =>
          Effect.gen(function* () {
            const text = unquote(input.prompt.text.trim())
            const control = text.toLowerCase()
            const goal = yield* read(input.sessionID)
            if (text === "") return yield* Effect.fail(new Error(goal ? `${describe(goal)}\n${USAGE}` : USAGE))

            if (control === "pause") {
              if (goal?.status !== "active") return yield* Effect.fail(new Error("No active goal to pause."))
              // The user's command wins over the loop, so it writes without the loop's guard.
              return yield* write(input.sessionID, {
                ...goal,
                status: "paused",
                reason: "Paused by the user",
                updatedAt: yield* updatedAt(goal),
              })
            }
            if (control === "resume") {
              if (goal?.status !== "paused") return yield* Effect.fail(new Error("No paused goal to resume."))
              const resumed: State = {
                id: goal.id,
                objective: goal.objective,
                status: "active",
                // The resume continuation is the first round of the new budget.
                rounds: 1,
                maxRounds: goal.maxRounds,
                boot: plane.id,
                ownerGeneration: plane.generation,
                updatedAt: yield* updatedAt(goal),
              }
              yield* ctx.session.synthetic({
                delivery: input.delivery,
                sessionID: input.sessionID,
                text: continuation(resumed, ["The user resumed the goal."]),
                metadata: { source: "goal", goalID: resumed.id },
              })
              return yield* write(input.sessionID, resumed)
            }
            if (control === "clear") {
              if (!goal) return yield* Effect.fail(new Error("No goal is set."))
              return yield* write(input.sessionID, undefined)
            }

            if (text.length > MAX_OBJECTIVE)
              return yield* Effect.fail(
                new Error(`A goal objective is limited to ${MAX_OBJECTIVE} characters (got ${text.length}).`),
              )
            const created: State = {
              id: crypto.randomUUID(),
              objective: text,
              status: "active",
              rounds: 0,
              maxRounds: MAX_ROUNDS,
              boot: plane.id,
              ownerGeneration: plane.generation,
              updatedAt: yield* Clock.currentTimeMillis,
            }
            const session = yield* ctx.session.get({ sessionID: input.sessionID })
            // Titles come from the first user message, and a notice kickoff is not one, so name the Session here.
            if (
              isExactRootFallback({
                title: session.title,
                time: { created: DateTime.toEpochMillis(session.time.created) },
              })
            )
              yield* ctx.session.update({ sessionID: input.sessionID, title: truncate(text, 60) })
            const kickoff = render(KICKOFF, { objective: escape(text) })
            const metadata = { source: "goal", goalID: created.id }
            const attached = [input.prompt.files, input.prompt.agents, input.prompt.skills].some(
              (items) => items !== undefined && items.length > 0,
            )
            // Timelines show a described synthetic message as one notice row instead of the whole kickoff. Only a
            // prompt can carry attachments, so those still go through as the user's message.
            const message = { sessionID: input.sessionID, text: kickoff, metadata, delivery: input.delivery }
            yield* attached
              ? ctx.session.prompt({ ...input.prompt, ...message })
              : ctx.session.synthetic({ ...message, description: `Goal: ${truncate(text, 120)}` })
            yield* write(input.sessionID, created)
          }).pipe(locks.withLock(input.sessionID), Effect.asVoid),
      })
    })
  }),
})

// Keep the stored revision increasing even when pause and resume happen in the same millisecond.
function updatedAt(goal: State) {
  return Clock.currentTimeMillis.pipe(Effect.map((now) => Math.max(now, goal.updatedAt + 1)))
}

function sameRevision(current: State | undefined, expected: State) {
  return current?.id === expected.id && current.status === expected.status && current.updatedAt === expected.updatedAt
}

// Share the excerpt budget so a long follow-up cannot push out a short stop or a later reversal.
function excerpts(texts: string[]) {
  if (!texts.length) return
  const side = Math.max(1, Math.floor(2000 / texts.length))
  return texts.map((text) => (text.length > side * 2 ? `${text.slice(0, side)}…${text.slice(-side)}` : text))
}

function continuation(goal: State, feedback: ReadonlyArray<string | undefined>) {
  return render(CONTINUATION, {
    objective: escape(goal.objective),
    feedback: feedback.filter(Boolean).join("\n"),
  })
}

// Every goal prompt wraps the objective the same way, so this marks the objective as visible to the model.
function objectiveBlock(objective: string) {
  return `<untrusted_objective>\n${escape(objective)}\n</untrusted_objective>`
}

function sameReason(previous: string | undefined, next: string) {
  const normalize = (text: string) => text.trim().toLowerCase().replace(/\s+/g, " ")
  return previous !== undefined && normalize(previous) === normalize(next)
}

function describe(goal: State) {
  const status = goal.status === "active" ? "Goal active" : goal.status === "paused" ? "Goal paused" : "Goal achieved"
  return [`${status}: ${goal.objective}`, goal.reason].filter(Boolean).join("\n")
}

// Reviewers sometimes wrap the JSON in a code fence or add a sentence around it.
function parseVerdict(text: string): Verdict | undefined {
  const start = text.indexOf("{")
  const end = text.lastIndexOf("}")
  if (start === -1 || end < start) return undefined
  return Option.getOrUndefined(decodeVerdict(text.slice(start, end + 1)))
}

// `/goal "Ship the release"` and `/goal Ship the release` set the same objective.
function unquote(text: string) {
  const quoted = /^(["'“‘])([\s\S]*)(["'”’])$/.exec(text)
  if (!quoted) return text
  const pairs: Record<string, string> = { '"': '"', "'": "'", "“": "”", "‘": "’" }
  return pairs[quoted[1] ?? ""] === quoted[3] ? (quoted[2] ?? "").trim() : text
}

// One pass, so an objective that contains a placeholder is not expanded again.
function render(template: string, values: Record<string, string>) {
  return template.replace(/\$\{(\w+)\}/g, (match, key: string) => values[key] ?? match)
}

function truncate(text: string, length: number) {
  const line = text.replace(/\s+/g, " ")
  return line.length > length ? `${line.slice(0, length - 1)}…` : line
}

function escape(text: string) {
  return text.replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll(">", "&gt;")
}
