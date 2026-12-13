export * as CancelTool from "./cancel.js"

import type { Context } from "@opencode/plugin/effect/plugin"
import { Automation } from "@opencode/schema/automation"
import { Clock, Deferred, Effect, Exit, Option, Schema, Scope } from "effect"
import { CodeModeAgents } from "../../codemode/agents.js"
import { Flag } from "../../flag.js"
import { Job } from "../../job.js"
import { Session } from "../../session.js"
import { SessionBackground } from "../../session/background.js"
import { SessionStopTree } from "../../session/stop-tree.js"

export const name = "cancel"

export const Input = Schema.Struct({
  ids: Schema.Array(Schema.String)
    .check(Schema.isMinLength(1))
    .annotate({ description: "Ids of the background work to cancel." }),
})

const description = [
  "Cancel background work by the id from its <background-result> tag or the call that started it.",
  "A cancelled job sends no <background-result>; this call's result is the last word on it.",
].join(" ")

const lines = {
  cancelled: (id: string) => `Cancelled ${id}.`,
  finished: (id: string) => `${id} had already finished.`,
  missing: (id: string) => `No running background work with id ${id}.`,
  stopping: (id: string) => `Stopping ${id}. Cleanup is still running.`,
}

/** How long the caller waits for committed cleanup before reporting that it is still stopping. */
const STOP_BUDGET_MS = 2_000

type StopOutcome = "cancelled" | "finished" | "missing"
type StopGroup = "job" | "tree"

export const Plugin = {
  id: "opencode.tool.cancel",
  effect: Effect.fn("CancelTool.Plugin")(function* (ctx: Context) {
    const jobs = yield* Job.Service
    const sessions = yield* Session.Service
    const flags = yield* Flag.Service
    const { stopTree } = SessionStopTree.make(sessions, jobs)
    // Cancellation is committed before its slow hook and scope finalizers run. Keep that cleanup attached to the
    // plugin lifetime, not the tool call, so a caller can report progress without interrupting or stranding it.
    const supervisor = yield* Scope.fork(yield* Effect.scope, "parallel")
    // One cleanup per owner, group and job generation. A repeated cancel joins it; a reused id gets its own entry.
    const pending = new Map<string, Deferred.Deferred<StopOutcome>>()

    const key = (owner: Session.ID, group: StopGroup, id: string, token: string) =>
      `${owner}\0${group}\0${id}\0${token}`

    const supervise = (
      owner: Session.ID,
      group: StopGroup,
      id: string,
      token: string,
      stop: Effect.Effect<StopOutcome>,
    ) =>
      // The claim and its fork must be one uninterruptible step. Otherwise an interrupted caller could leave an
      // unresolved entry that every later cancel joins forever.
      Effect.uninterruptible(
        Effect.suspend(() => {
          const entry = key(owner, group, id, token)
          const existing = pending.get(entry)
          if (existing) return Effect.succeed(existing)
          const done = Deferred.makeUnsafe<StopOutcome>()
          pending.set(entry, done)
          return stop.pipe(
            Effect.onExit((exit) =>
              Deferred.done(done, exit).pipe(
                Effect.ensuring(
                  Effect.sync(() => {
                    if (pending.get(entry) === done) pending.delete(entry)
                  }),
                ),
              ),
            ),
            Effect.forkIn(supervisor, { startImmediately: true }),
            Effect.as(done),
          )
        }),
      )

    // A finished cleanup removes its generation, so join the newest entry left for the id.
    const findPending = (owner: Session.ID, group: StopGroup, id: string, token?: string) => {
      if (token !== undefined) return pending.get(key(owner, group, id, token))
      const prefix = `${owner}\0${group}\0${id}\0`
      let found: Deferred.Deferred<StopOutcome> | undefined
      for (const [entry, done] of pending) if (entry.startsWith(prefix)) found = done
      return found
    }

    const settled = (outcome: StopOutcome) => {
      const done = Deferred.makeUnsafe<StopOutcome>()
      Deferred.doneUnsafe(done, Exit.succeed(outcome))
      return done
    }

    // Only the caller's own running background work; another session's jobs read as missing.
    const cancelJob = (owner: Session.ID, id: string, generation: number) =>
      supervise(
        owner,
        "job",
        id,
        String(generation),
        Effect.gen(function* () {
          const info = yield* jobs.cancel(id, { quiet: true, generation })
          // It finished, started reporting or was cancelled by someone else first, so its <background-result> still follows.
          return info?.quiet ? ("cancelled" as const) : ("finished" as const)
        }),
      )

    // A subagent is a child session of the caller. Its job entry goes once it reports while its own work still runs, so
    // it's found by session too. Stopping it stops its jobs and subagents, waits until they're idle, and keeps every
    // report in the tree from reaching the caller, as `w.close()` does.
    const stopSubagent = Effect.fnUntraced(function* (callerID: Session.ID, id: string) {
      const sessionID = Schema.decodeUnknownOption(Session.ID)(id)
      if (Option.isNone(sessionID)) return "missing" as const
      const found = yield* sessions.get(sessionID.value).pipe(Effect.option)
      if (Option.isNone(found) || found.value.parentID !== callerID) return "missing" as const
      const child = found.value
      // An agent() worker belongs to its script, and an automation run to its automation.
      if (Automation.isRunSession(child.id) || CodeModeAgents.sessionMarker(child.id, child.metadata) !== undefined)
        return "missing" as const
      const active = yield* sessions.active
      const lookup = {
        get: (id: Session.ID) => sessions.get(id).pipe(Effect.option, Effect.map(Option.getOrUndefined)),
      }
      const busy =
        active.has(child.id) || (yield* SessionBackground.outstanding(jobs, lookup, child.id, active)).length > 0
      // A report already admitted waits in the caller's inbox while this call runs, and is delivered after it.
      const reported = sessions.inbox(callerID).pipe(
        Effect.orElseSucceed(() => []),
        Effect.map((inbox) =>
          inbox.some((item) => item.type === "synthetic" && item.payload.metadata?.childID === child.id),
        ),
      )
      // Idle: either its report is still on the way, or nothing is coming, as when it was already cancelled.
      if (!busy) return (yield* reported) ? ("finished" as const) : ("missing" as const)
      // Stopping marks the tree first, so a report not yet admitted is dropped.
      yield* stopTree(child.id)
      return (yield* reported) ? ("finished" as const) : ("cancelled" as const)
    })

    const stopSubagentAttempt = (owner: Session.ID, id: string) =>
      supervise(owner, "tree", id, "tree", stopSubagent(owner, id))

    yield* ctx.tool
      .transform((editor) => {
        if (!flags.current().full_codemode.enabled) return
        editor.add({
          name,
          description,
          input: Input,
          output: Schema.String,
          options: { codemode: false },
          execute: (input, context) =>
            Effect.gen(function* () {
              const startedAt = yield* Clock.currentTimeMillis
              const attempt = Effect.fnUntraced(function* (id: string) {
                // The live entry is authoritative for both owner and generation. A listing snapshot could otherwise
                // cancel a newer job that reused the id after it was taken.
                const current = yield* jobs.currentGeneration(id)
                if (current?.backgrounded && current.running && current.sessionID === context.sessionID) {
                  if (current.subagent) return yield* stopSubagentAttempt(context.sessionID, id)
                  return yield* cancelJob(context.sessionID, id, current.generation)
                }
                // A committed cancel keeps its entry while hook, scope and consumption finish, even after the job
                // leaves the listing. Join that generation's cleanup instead of reporting missing. Only fall back to
                // any generation when the live entry cannot tell which generation the caller's cancel belongs to.
                const token =
                  current === undefined || current.sessionID !== context.sessionID
                    ? undefined
                    : String(current.generation)
                const existing = findPending(context.sessionID, "job", id, token)
                if (existing) return existing
                if (
                  current &&
                  current.backgrounded &&
                  !current.running &&
                  !current.subagent &&
                  current.sessionID === context.sessionID
                )
                  return settled("finished")
                return yield* stopSubagentAttempt(context.sessionID, id)
              })
              const attempts = yield* Effect.forEach([...new Set(input.ids)], (id) =>
                attempt(id).pipe(Effect.map((done) => ({ id, done }))),
              )
              const outcomes = new Map<string, StopOutcome>()
              const collect = Effect.forEach(
                attempts,
                ({ id, done }) =>
                  Deferred.poll(done).pipe(
                    Effect.flatMap(
                      Option.match({
                        onNone: () => Effect.void,
                        onSome: (effect) => effect.pipe(Effect.map((outcome) => void outcomes.set(id, outcome))),
                      }),
                    ),
                  ),
                { discard: true },
              )
              yield* collect
              const waiting = attempts.filter(({ id }) => !outcomes.has(id))
              if (waiting.length > 0) {
                // One budget covers the whole batch, so later ids cannot extend the caller's stop.
                const remaining = STOP_BUDGET_MS - ((yield* Clock.currentTimeMillis) - startedAt)
                if (remaining > 0)
                  yield* Effect.timeoutOption(
                    Effect.forEach(
                      waiting,
                      ({ id, done }) =>
                        Deferred.await(done).pipe(Effect.map((outcome) => void outcomes.set(id, outcome))),
                      { discard: true },
                    ),
                    remaining,
                  )
                // A stalled member does not hide members that finished inside the budget.
                yield* collect
              }
              return {
                output: attempts.map(({ id }) => lines[outcomes.get(id) ?? "stopping"](id)).join("\n"),
              }
            }),
        })
      })
      .pipe(Effect.orDie)
  }),
}
