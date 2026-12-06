export * as GoalPlugin from "./goal.js"

import { AIError, Message } from "@opencode/ai/effect"
import { define } from "@opencode/plugin/effect/plugin"
import type { SessionIdleBackground } from "@opencode/plugin/effect/session"
import { Goal } from "@opencode/schema/goal"
import { Session } from "@opencode/schema/session"
import { isExactRootFallback, withTimestampedFallback } from "@opencode/util/session-title-fallback"
import { Cause, Clock, DateTime, Duration, Effect, FiberMap, Option, Schema, Stream } from "effect"
import { KeyedMutex } from "../effect/keyed-mutex.js"
import { KV } from "../kv.js"
import CONTINUATION from "./goal/continuation.txt"
import JUDGE from "./goal/judge.txt"
import KICKOFF from "./goal/kickoff.txt"
import REMINDER from "./goal/reminder.txt"

export const MAX_OBJECTIVE = 4_000
export const MAX_ROUNDS = 50
export const MAX_STALLS = 3
/** How long an active goal may sit idle, waiting on background work that never reports, before it pauses. */
export const WAIT_LIMIT = Duration.minutes(30)
// Identifies this server process. A goal armed by an earlier process comes back paused instead of resuming on its own.
// Created on first use: Workers forbid random values while a module loads.
let processBoot: string | undefined
const boot = () => (processBoot ??= crypto.randomUUID())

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
    const read = Effect.fn("GoalPlugin.read")(function* (sessionID: string) {
      return Option.getOrUndefined(decodeState(yield* ctx.storage.get(PREFIX + sessionID)))
    })

    const rpc = yield* ctx.rpc
      .register(Goal.Definition, {
        get: (input) => read(input.sessionID).pipe(Effect.map((goal) => goal ?? null)),
      })
      .pipe(Effect.orDie)

    // Clients read the goal through `get` and follow `changed`, so every write publishes the new value.
    const write = Effect.fn("GoalPlugin.write")(function* (sessionID: string, goal: State | undefined) {
      yield* goal ? ctx.storage.set(PREFIX + sessionID, goal) : ctx.storage.remove(PREFIX + sessionID)
      yield* rpc.events
        .emit("changed", { sessionID, goal: goal ?? null })
        .pipe(Effect.catchCause((cause) => Effect.logWarning("failed to publish a goal change", { sessionID, cause })))
    })

    // The loop's own writes only apply to the goal they were decided on. Every caller holds the Session's lock and
    // passes the goal it read under it, so nothing lands in between; the re-check keeps a caller that skips the lock
    // from overwriting a `/goal` command.
    const replace = Effect.fn("GoalPlugin.replace")(function* (sessionID: Session.ID, expected: State, next: State) {
      const current = yield* read(sessionID)
      if (current?.id !== expected.id || current.updatedAt !== expected.updatedAt || current.status !== expected.status)
        return false
      yield* write(sessionID, next)
      return true
    })

    const settle = Effect.fn("GoalPlugin.settle")(function* (
      sessionID: Session.ID,
      goal: State,
      status: "paused" | "complete",
      reason: string,
    ) {
      yield* replace(sessionID, goal, { ...goal, status, reason, updatedAt: yield* Clock.currentTimeMillis })
    })

    // Goal writes for one Session serialize so a command and the reviewer loop cannot overwrite each other. The lock
    // is per Session, so a slow command in one Session does not block another Session's goal.
    const locks = KeyedMutex.makeUnsafe<Session.ID>()
    const exclusive = <A, E, R>(sessionID: Session.ID, effect: Effect.Effect<A, E, R>) =>
      locks.withLock(sessionID)(effect)

    const pauseActive = (sessionID: Session.ID, reason: string) =>
      exclusive(
        sessionID,
        read(sessionID).pipe(
          Effect.flatMap((goal) =>
            goal?.status === "active" ? settle(sessionID, goal, "paused", reason) : Effect.void,
          ),
        ),
      )

    // Pauses the goal the loop decided on if, read again under the lock, it is still that goal and still active. A
    // resume gives the goal a new id, so a pause decided before it is dropped; queueing another objective keeps the
    // current goal's id, so the pause still applies.
    const pauseGoal = (sessionID: Session.ID, goalID: string, reason: string) =>
      exclusive(
        sessionID,
        Effect.gen(function* () {
          const current = yield* read(sessionID)
          if (current?.id !== goalID || current.status !== "active") return
          yield* settle(sessionID, current, "paused", reason)
        }),
      )

    // Puts back the goal a `/goal` command replaced when the message meant to drive the new one was not admitted.
    // Runs under the command's lock.
    const restore = (sessionID: Session.ID, goal: State | undefined) =>
      write(sessionID, goal).pipe(
        Effect.catchCause((cause) =>
          Effect.logWarning("failed to restore the goal after its message was not admitted", { sessionID, cause }),
        ),
      )

    // A new goal starts at round 0 with its own budget; `queue` holds the objectives still waiting behind it.
    const start = (objective: string, queue: ReadonlyArray<string>, updatedAt: number): State => ({
      id: crypto.randomUUID(),
      objective,
      status: "active",
      rounds: 0,
      maxRounds: MAX_ROUNDS,
      boot: boot(),
      updatedAt,
      ...(queue.length > 0 ? { queue } : {}),
    })

    // Timelines show a described synthetic message as one notice row instead of the whole kickoff.
    const kickoff = (goal: State, previous?: string) => {
      const met = previous === undefined ? "" : truncate(previous.trim(), 500)
      return {
        text: render(KICKOFF, {
          objective: escape(goal.objective),
          previous: met === "" ? "" : `The previous goal was met: ${escape(met)}\n`,
        }),
        description: `Goal: ${truncate(goal.objective, 120)}`,
        metadata: { source: "goal", goalID: goal.id },
      }
    }

    // Once a goal is met, the next queued objective takes its place without ending the execution.
    const finish = Effect.fn("GoalPlugin.finish")(function* (sessionID: Session.ID, goal: State, reason: string) {
      const [next, ...rest] = goal.queue ?? []
      if (next === undefined) return yield* settle(sessionID, goal, "complete", reason)
      const started = start(next, rest, yield* Clock.currentTimeMillis)
      // One write replaces the met goal, so no state is ever "complete" with objectives still queued behind it.
      if (!(yield* replace(sessionID, goal, started))) return
      yield* ctx.session.synthetic({ sessionID, ...kickoff(started, reason) })
    })

    // One compaction per round when the reviewer's request is too large; a second overflow pauses instead. An entry
    // lives only until the reviewer answers or the hook finds the goal no longer active.
    const compacted = new Map<Session.ID, string>()

    // Whether the model called any tool since the goal's last kickoff or continuation. Without that message in view,
    // for example after a compaction, the round counts as progress.
    const usedTools = Effect.fn("GoalPlugin.usedTools")(function* (sessionID: Session.ID, goalID: string) {
      const messages = yield* ctx.session.context({ sessionID })
      const begin = messages.findLastIndex(
        (message) => (message.type === "synthetic" || message.type === "user") && message.metadata?.goalID === goalID,
      )
      return (
        begin === -1 ||
        messages
          .slice(begin + 1)
          .some((message) => message.type === "assistant" && message.content.some((part) => part.type === "tool"))
      )
    })

    const judge = Effect.fn("GoalPlugin.judge")(function* (
      sessionID: Session.ID,
      goal: State,
      shells: ReadonlyArray<string>,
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
        wait:
          shells.length === 0 ? "" : '{"verdict":"wait","reason":"<the running shell whose result the goal needs>"}\n',
      })
      const attempt = ctx.session.generate({ sessionID, prompt }).pipe(
        Effect.map((result) => {
          const verdict = parseVerdict(result.text)
          // "wait" is only offered while a shell runs; without one, nothing would wake the Session to judge again.
          return verdict?.verdict === "wait" && shells.length === 0 ? undefined : verdict
        }),
        // The reviewer runs right after the last step, before the next step's automatic compaction, so a long final
        // step can leave more history than the model takes.
        Effect.catchIf(
          (error) => error instanceof AIError && error.details.kind === "context-overflow",
          () => Effect.succeed("overflow" as const),
        ),
      )
      const first = yield* attempt
      if (first !== undefined) return first
      return yield* attempt
    })

    // Stop-hook style loop: the runner fires this only once the Session would go idle with nothing pending, and input
    // admitted here continues the same execution.
    const idle = Effect.fn("GoalPlugin.idle")(function* (
      sessionID: Session.ID,
      background: ReadonlyArray<SessionIdleBackground>,
    ) {
      const goal = yield* read(sessionID)
      if (goal?.status !== "active") {
        compacted.delete(sessionID)
        return
      }
      if (goal.boot !== boot())
        return yield* pauseGoal(sessionID, goal.id, "The server restarted while the goal was active")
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
      if (goal.rounds >= goal.maxRounds)
        return yield* pauseGoal(sessionID, goal.id, `Reached the limit of ${goal.maxRounds} rounds`)

      // Only the Session's own shells wake it when they finish. A subagent's leftover shell wakes the subagent, so
      // waiting on it would leave this Session idle until the wait limit pauses the goal.
      const shells = background.flatMap((work) =>
        work.kind === "shell" && work.sessionID === sessionID ? [work.command] : [],
      )
      const verdict = yield* judge(sessionID, goal, shells)
      if (verdict !== "overflow") compacted.delete(sessionID)
      if (verdict === "overflow") {
        // Read and write under the same lock as the command path, so a queued objective that landed while the
        // reviewer ran is kept and a pause or clear still wins.
        const action = yield* exclusive(
          sessionID,
          Effect.gen(function* () {
            const latest = yield* read(sessionID)
            if (latest?.id !== goal.id || latest.status !== "active") {
              compacted.delete(sessionID)
              return "stop" as const
            }
            const key = `${latest.id}:${latest.rounds}`
            if (compacted.get(sessionID) === key) {
              compacted.delete(sessionID)
              yield* settle(sessionID, latest, "paused", "The goal reviewer's request is too large for the model")
              return "stop" as const
            }
            compacted.set(sessionID, key)
            return "compact" as const
          }),
        )
        // The runner compacts before going idle, then runs this hook again on the smaller history.
        if (action === "compact") yield* ctx.session.compact({ sessionID })
        return
      }
      return yield* exclusive(
        sessionID,
        Effect.gen(function* () {
          // `/goal pause`, `clear`, a queued objective or a new goal may have landed while the reviewer ran.
          const latest = yield* read(sessionID)
          if (latest?.id !== goal.id || latest.status !== "active") return
          if (verdict === undefined)
            return yield* settle(sessionID, latest, "paused", "The goal reviewer gave no usable verdict")
          if (verdict.verdict === "wait") return
          if (verdict.verdict === "done") return yield* finish(sessionID, latest, verdict.reason)
          if (verdict.verdict !== "continue") return yield* settle(sessionID, latest, "paused", verdict.reason)

          const stalled = sameReason(latest.reason, verdict.reason) || !(yield* usedTools(sessionID, latest.id))
          const stalls = stalled ? (latest.stalls ?? 0) + 1 : 0
          if (stalls >= MAX_STALLS)
            return yield* settle(sessionID, latest, "paused", `Not making progress: ${verdict.reason}`)

          const next = {
            ...latest,
            rounds: latest.rounds + 1,
            stalls,
            reason: verdict.reason,
            updatedAt: yield* Clock.currentTimeMillis,
          }
          if (!(yield* replace(sessionID, latest, next))) return
          // No description: timelines hide the continuation, and the pinned goal shows that the loop is still running.
          yield* ctx.session.synthetic({
            sessionID,
            text: continuation(next, [verdict.reason, verdict.next_step && `Next step: ${verdict.next_step}`]),
            metadata: { source: "goal", goalID: next.id },
          })
        }),
      )
    })

    yield* ctx.session.hook("experimental.idle", (event) =>
      idle(event.sessionID, event.background).pipe(
        Effect.catchCause((cause) =>
          Cause.hasInterruptsOnly(cause)
            ? Effect.interrupt
            : Effect.logWarning("goal continuation failed", { sessionID: event.sessionID, cause }).pipe(
                Effect.andThen(pauseActive(event.sessionID, "The goal stopped after an error")),
                Effect.catchCause(() => Effect.void),
              ),
        ),
      ),
    )

    // Until the next continuation restates the objective, a compacted history may not show it. Add it right after the
    // first message, the compaction summary, without persisting it. The last message carries the conversation's cache
    // point, so a reminder at the tail would move every step and no request would reuse the previous one's cache.
    yield* ctx.session.hook("context", (event) =>
      read(event.sessionID).pipe(
        Effect.map((goal) => {
          if (goal?.status !== "active") return
          const objective = objectiveBlock(goal.objective)
          if (event.messages.some((message) => message.role === "user" && textOf(message).includes(objective))) return
          event.messages.splice(
            Math.min(1, event.messages.length),
            0,
            Message.user(render(REMINDER, { objective: escape(goal.objective) })),
          )
        }),
        Effect.catchCause((cause) => Effect.logWarning("failed to remind the model of the goal", { cause })),
      ),
    )

    // An active goal only sits idle while it waits on background work, whose notice wakes the Session. If nothing has
    // run in the Session or below it for WAIT_LIMIT (a hung subagent, a shell that never exits, a missed wake), pause
    // instead of staying active.
    const timers = yield* FiberMap.make<string>()
    const watch = (sessionID: Session.ID) =>
      read(sessionID).pipe(
        Effect.flatMap((goal) =>
          goal?.status !== "active"
            ? Effect.void
            : FiberMap.run(
                timers,
                sessionID,
                Effect.sleep(WAIT_LIMIT).pipe(
                  Effect.andThen(
                    pauseGoal(
                      sessionID,
                      goal.id,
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
          "session.deleted",
        ],
      })
      .pipe(
        Stream.runForEach((event) => {
          const sessionID = event.data.sessionID
          if (event.type === "session.deleted")
            return FiberMap.remove(timers, sessionID).pipe(
              Effect.andThen(exclusive(sessionID, ctx.storage.remove(PREFIX + sessionID))),
            )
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

    // A goal an earlier process left active would show as running while nothing drives it, unless something wakes the
    // Session, so pause those now; the boot check in the hook covers any that wake first. Goals of Sessions deleted
    // while no instance listened are dropped. This assumes one server process per database: a second one would pause
    // the first one's live goals.
    yield* Effect.gen(function* () {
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
            if (goal?.status !== "active" || goal.boot === boot()) return
            yield* pauseGoal(session.value.id, goal.id, "The server restarted while the goal was active")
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
        description: "keep working until an objective is met, then start the next [pause|resume|clear]",
        execute: (input) =>
          exclusive(
            input.sessionID,
            Effect.gen(function* () {
              const raw = input.prompt.text.trim()
              const text = unquote(raw)
              // Subcommands are matched before unquoting, so `/goal "pause"` sets the objective "pause".
              const control = raw.toLowerCase()
              const goal = yield* read(input.sessionID)
              if (text === "") return yield* Effect.fail(new Error(goal ? `${describe(goal)}\n${USAGE}` : USAGE))
              const attached = [input.prompt.files, input.prompt.agents, input.prompt.skills].some(
                (items) => items !== undefined && items.length > 0,
              )
              if (attached && (control === "pause" || control === "resume" || control === "clear"))
                return yield* Effect.fail(new Error("Attachments are only allowed with a new goal objective."))

              if (control === "pause") {
                if (goal?.status !== "active") return yield* Effect.fail(new Error("No active goal to pause."))
                // The user's command wins over the loop, so it writes without the loop's guard.
                return yield* write(input.sessionID, {
                  ...goal,
                  status: "paused",
                  reason: "Paused by the user",
                  updatedAt: yield* Clock.currentTimeMillis,
                })
              }
              if (control === "resume") {
                if (goal?.status !== "paused") return yield* Effect.fail(new Error("No paused goal to resume."))
                const resumed: State = {
                  // A new id makes every decision the loop took before the pause stale: a reviewer verdict still in
                  // flight, a pending round-limit pause and the overflow bookkeeping all compare it.
                  id: crypto.randomUUID(),
                  objective: goal.objective,
                  status: "active",
                  // The resume continuation is the first round of the new budget.
                  rounds: 1,
                  maxRounds: goal.maxRounds,
                  boot: boot(),
                  updatedAt: yield* Clock.currentTimeMillis,
                  ...(goal.queue && goal.queue.length > 0 ? { queue: goal.queue } : {}),
                }
                yield* write(input.sessionID, resumed)
                // Without its continuation nothing drives the resumed goal, so a failure puts the paused goal back.
                return yield* ctx.session
                  .synthetic({
                    sessionID: input.sessionID,
                    text: continuation(resumed, ["The user resumed the goal."]),
                    metadata: { source: "goal", goalID: resumed.id },
                    delivery: input.delivery,
                  })
                  .pipe(Effect.onError(() => restore(input.sessionID, goal)))
              }
              if (control === "clear") {
                if (!goal) return yield* Effect.fail(new Error("No goal is set."))
                return yield* write(input.sessionID, undefined)
              }

              if (text.length > MAX_OBJECTIVE)
                return yield* Effect.fail(
                  new Error(`A goal objective is limited to ${MAX_OBJECTIVE} characters (got ${text.length}).`),
                )
              // A goal that is still running or paused keeps its place, and the objective starts once it is met.
              if (goal && goal.status !== "complete") {
                // Attachments belong to one prompt, and a queued goal has no prompt to carry them yet.
                if (attached)
                  return yield* Effect.fail(
                    new Error("Another goal is already set. Clear it before setting a goal with attachments."),
                  )
                yield* write(input.sessionID, {
                  ...goal,
                  queue: [...(goal.queue ?? []), text],
                  updatedAt: yield* Clock.currentTimeMillis,
                })
                return
              }
              const session = yield* ctx.session.get({ sessionID: input.sessionID })
              // Titles come from the first user message, and a notice kickoff is not one, so name an untitled root
              // Session here. Child Sessions are never auto-titled.
              const titled = { title: session.title, time: { created: DateTime.toEpochMillis(session.time.created) } }
              const rename = session.parentID === undefined && isExactRootFallback(titled)
              const created = start(text, [], yield* Clock.currentTimeMillis)
              yield* write(input.sessionID, created)
              // Without its kickoff nothing drives the goal, and later objectives would queue behind it for good, so a
              // failure from here on, such as an attachment that cannot be read, restores the goal and the title.
              yield* Effect.gen(function* () {
                if (rename) yield* ctx.session.update({ sessionID: input.sessionID, title: truncate(text, 60) })
                // Timelines show a described synthetic message as one notice row instead of the whole kickoff. Only a
                // prompt can carry attachments, so those still go through as the user's message.
                const notice = kickoff(created)
                if (attached)
                  return yield* ctx.session.prompt({
                    ...input.prompt,
                    sessionID: input.sessionID,
                    text: notice.text,
                    metadata: notice.metadata,
                    delivery: input.delivery,
                  })
                yield* ctx.session.synthetic({
                  sessionID: input.sessionID,
                  ...notice,
                  delivery: input.delivery,
                })
              }).pipe(
                Effect.onError(() =>
                  restore(input.sessionID, goal).pipe(
                    Effect.andThen(
                      // A title cannot be unset. Auto-titling treats the exact fallback as untitled, so the
                      // first message still names the Session; a client that only checks for a missing title
                      // shows the string until then.
                      rename
                        ? ctx.session.update({ sessionID: input.sessionID, title: withTimestampedFallback(titled) })
                        : Effect.void,
                    ),
                    Effect.catchCause((cause) =>
                      Effect.logWarning("failed to restore the session title after a goal kickoff failed", {
                        sessionID: input.sessionID,
                        cause,
                      }),
                    ),
                  ),
                ),
              )
            }).pipe(Effect.asVoid),
          ),
      })
    })
  }),
})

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

function textOf(message: Message) {
  return message.content.flatMap((part) => (part.type === "text" ? [part.text] : [])).join("\n")
}

function sameReason(previous: string | undefined, next: string) {
  const normalize = (text: string) => text.trim().toLowerCase().replace(/\s+/g, " ")
  return previous !== undefined && normalize(previous) === normalize(next)
}

function describe(goal: State) {
  const status = goal.status === "active" ? "Goal active" : goal.status === "paused" ? "Goal paused" : "Goal achieved"
  const queued =
    goal.queue === undefined || goal.queue.length === 0
      ? undefined
      : `${goal.queue.length} more ${goal.queue.length === 1 ? "goal" : "goals"} queued`
  return [`${status}: ${goal.objective}`, goal.reason, queued].filter(Boolean).join("\n")
}

// Reviewers sometimes wrap the JSON in a code fence or add a sentence around it.
function parseVerdict(text: string): Verdict | undefined {
  const start = text.indexOf("{")
  const end = text.lastIndexOf("}")
  if (start === -1 || end < start) return undefined
  return Option.getOrUndefined(decodeVerdict(text.slice(start, end + 1)))
}

// `/goal "Ship the release"` and `/goal Ship the release` set the same objective. Text that only starts and ends with
// a quote, like `"Fix" the "parser"`, is kept as typed.
function unquote(text: string) {
  const quoted = /^(["'“‘])([\s\S]*)(["'”’])$/.exec(text)
  if (!quoted) return text
  const pairs: Record<string, string> = { '"': '"', "'": "'", "“": "”", "‘": "’" }
  const open = quoted[1] ?? ""
  const close = quoted[3] ?? ""
  if (pairs[open] !== close) return text
  const inner = quoted[2] ?? ""
  // An apostrophe inside a word, as in `don't`, `don’t`, `90's` or `café's`, is not a closing quote. One that only
  // borders a word, as in `players' scores`, stays ambiguous, and the text is kept as typed.
  const marks = inner.replace(/(?<=[\p{L}\p{N}\p{M}\p{Extended_Pictographic}])['’](?=[\p{L}\p{N}])/gu, "")
  return balanced(marks, open, close) ? inner.trim() : text
}

// Straight quotes cannot nest, so any inner one ends the string early; curly quotes nest when they pair up.
function balanced(text: string, open: string, close: string) {
  if (open === close) return !text.includes(close)
  const depth = [...text].reduce((depth, char) => {
    if (depth < 0) return depth
    if (char === open) return depth + 1
    if (char === close) return depth - 1
    return depth
  }, 0)
  return depth === 0
}

// One pass, so an objective that contains a placeholder is not expanded again.
function render(template: string, values: Record<string, string>) {
  return template.replace(/\$\{(\w+)\}/g, (match, key: string) => values[key] ?? match)
}

// Counts graphemes, so an emoji, a flag or an accented letter is never cut in half.
function truncate(text: string, length: number) {
  const line = text.replace(/\s+/g, " ")
  const graphemes = Array.from(
    new Intl.Segmenter(undefined, { granularity: "grapheme" }).segment(line),
    (part) => part.segment,
  )
  return graphemes.length > length ? `${graphemes.slice(0, length - 1).join("")}…` : line
}

function escape(text: string) {
  return text.replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll(">", "&gt;")
}
