export * as CancelTool from "./cancel.js"

import type { Context } from "@opencode/plugin/effect/plugin"
import { Clock, Deferred, Effect, Option, Ref, Schema, Scope } from "effect"
import { Flag } from "../../flag.js"
import { Job } from "../../job.js"
import type { JobList } from "../../job/list.js"
import { Session } from "../../session.js"
import { SessionStopTree } from "../../session/stop-tree.js"
import { SessionBackground } from "../../session/background.js"
import { CodeModeAgents } from "../../codemode/agents.js"
import { Automation } from "@opencode/schema/automation"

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

type PendingStop = {
  readonly owner: Session.ID
  readonly group: "job" | "tree"
  readonly id: string
  readonly token: string
  readonly done: Deferred.Deferred<StopOutcome>
}

type StopAttempt =
  | { readonly id: string; readonly outcome: StopOutcome }
  | { readonly id: string; readonly pending: PendingStop["done"] }

const isPending = (attempt: StopAttempt): attempt is { readonly id: string; readonly pending: PendingStop["done"] } =>
  "pending" in attempt

export const Plugin = {
  id: "opencode.tool.cancel",
  effect: Effect.fn("CancelTool.Plugin")(function* (ctx: Context) {
    const jobs = yield* Job.Service
    const sessions = yield* Session.Service
    const flags = yield* Flag.Service
    const { stopTree } = SessionStopTree.make(sessions, jobs)
    // Cancellation is committed before its slow hook and scope finalizers run. Keep that cleanup attached to the
    // plugin lifetime, not the tool call, so a caller can report progress without interrupting or stranding it.
    const supervisor = yield* Scope.fork(yield* Effect.scope)
    const pending = yield* Ref.make(new Map<string, PendingStop>())

    const pendingKey = (owner: Session.ID, group: PendingStop["group"], id: string, token: string) =>
      `${owner}:${group}:${id}:${token}`

    const findPending = (owner: Session.ID, group: PendingStop["group"], id: string, token?: string) =>
      Ref.get(pending).pipe(
        Effect.map((entries) => {
          if (token !== undefined) return entries.get(pendingKey(owner, group, id, token))
          // The newest entry owns the current busiest period for a reused id.
          let found: PendingStop | undefined
          for (const entry of entries.values()) {
            if (entry.owner === owner && entry.group === group && entry.id === id) found = entry
          }
          return found
        }),
      )

    // At most one cleanup runs for a job generation. A repeated cancel joins it, and a later generation with the same
    // id gets its own entry instead of adopting this one.
    const supervise = Effect.fnUntraced(function* (input: {
      readonly owner: Session.ID
      readonly group: PendingStop["group"]
      readonly id: string
      readonly token: string
      readonly stop: Effect.Effect<StopOutcome>
    }) {
      const key = pendingKey(input.owner, input.group, input.id, input.token)
      // The claim and its fork must be one uninterruptible step. Otherwise an interrupted caller could leave an
      // unresolved entry that every later cancel joins forever.
      return yield* Effect.uninterruptible(
        Effect.gen(function* () {
          const [entry, created] = yield* Ref.modify(
            pending,
            (entries): readonly [readonly [PendingStop, boolean], Map<string, PendingStop>] => {
              const existing = entries.get(key)
              if (existing) return [[existing, false], entries]
              const created: PendingStop = {
                owner: input.owner,
                group: input.group,
                id: input.id,
                token: input.token,
                done: Deferred.makeUnsafe<StopOutcome>(),
              }
              return [[created, true], new Map(entries).set(key, created)]
            },
          )
          if (created)
            yield* input.stop.pipe(
              Effect.onExit((exit) =>
                Deferred.done(entry.done, exit).pipe(
                  Effect.ensuring(
                    Ref.update(pending, (entries) => {
                      if (entries.get(key) !== entry) return entries
                      const next = new Map(entries)
                      next.delete(key)
                      return next
                    }),
                  ),
                ),
              ),
              Effect.forkIn(supervisor, { startImmediately: true }),
            )
          return entry.done
        }),
      )
    })

    // Only the caller's own running work; another session's jobs read as missing.
    const cancelJob = Effect.fnUntraced(function* (owner: Session.ID, job: JobList.Item) {
      const generation = yield* jobs.currentGeneration(job.id)
      // Without a live generation there is nothing safe to cancel: a new job may claim the id at any moment.
      if (!generation) {
        const existing = yield* findPending(owner, "job", job.id)
        return existing ? { id: job.id, pending: existing.done } : { id: job.id, outcome: "finished" as const }
      }
      const token = String(generation.generation)
      const existing = yield* findPending(owner, "job", job.id, token)
      if (existing) return { id: job.id, pending: existing.done }
      const cleanup = Effect.gen(function* () {
        const info = yield* jobs.cancel(job.id, { quiet: true, generation: generation.generation })
        // It finished, started reporting or was cancelled by someone else first, so its <background-result> still follows.
        return info?.quiet ? ("cancelled" as const) : ("finished" as const)
      })
      return {
        id: job.id,
        pending: yield* supervise({ owner, group: "job", id: job.id, token, stop: cleanup }),
      }
    })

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

    const stopSubagentAttempt = Effect.fnUntraced(function* (owner: Session.ID, id: string) {
      const existing = yield* findPending(owner, "tree", id)
      if (existing) return { id, pending: existing.done }
      return {
        id,
        pending: yield* supervise({
          owner,
          group: "tree",
          id,
          token: "tree",
          stop: stopSubagent(owner, id),
        }),
      }
    })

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
              // Read per id: an earlier id's stop can take a while, and work finishes meanwhile.
              const attempt = Effect.fnUntraced(function* (id: string): Effect.fn.Return<StopAttempt> {
                const matching = (yield* jobs.backgroundJobs).filter(
                  (job) => job.id === id && job.sessionID === context.sessionID,
                )
                // A finished row for an older generation may still be in the listing while a reused id is running.
                const job = matching.find((job) => job.status === "running") ?? matching[0]
                if (job && job.kind !== "subagent" && job.status === "running")
                  return yield* cancelJob(context.sessionID, job)

                // A committed cancel keeps its entry while hook, scope and consumption finish, even after listing no
                // longer shows it. Join the generation's cleanup so a repeated call reports progress, not missing.
                const current = matching.length > 0 ? yield* jobs.currentGeneration(id) : undefined
                const existing = yield* findPending(
                  context.sessionID,
                  "job",
                  id,
                  current === undefined ? undefined : String(current.generation),
                )
                if (existing) return { id, pending: existing.done }
                if (job && job.kind !== "subagent") return { id, outcome: "finished" as const }
                return yield* stopSubagentAttempt(context.sessionID, id)
              })
              const attempts = yield* Effect.forEach([...new Set(input.ids)], attempt)
              const pendingAttempts = attempts.filter(isPending)
              const outcomes = new Map<string, StopOutcome>()
              if (pendingAttempts.length > 0) {
                const remaining = STOP_BUDGET_MS - ((yield* Clock.currentTimeMillis) - startedAt)
                const settled =
                  remaining > 0
                    ? yield* Effect.timeoutOption(
                        Effect.forEach(pendingAttempts, (item) =>
                          Deferred.await(item.pending).pipe(Effect.map((outcome) => [item.id, outcome] as const)),
                        ),
                        remaining,
                      )
                    : Option.none()
                if (Option.isSome(settled)) {
                  for (const [id, outcome] of settled.value) outcomes.set(id, outcome)
                } else {
                  // A batch may finish some cleanups while another holds the shared budget. Report those truthfully.
                  yield* Effect.forEach(
                    pendingAttempts,
                    (item) =>
                      Deferred.isDone(item.pending).pipe(
                        Effect.flatMap((done) =>
                          done
                            ? Deferred.await(item.pending).pipe(
                                Effect.map((outcome) => void outcomes.set(item.id, outcome)),
                              )
                            : Effect.void,
                        ),
                      ),
                    { discard: true },
                  )
                }
              }
              const output = attempts.map((item) => {
                if (!isPending(item)) return lines[item.outcome](item.id)
                const outcome = outcomes.get(item.id)
                return outcome ? lines[outcome](item.id) : lines.stopping(item.id)
              })
              return { output: output.join("\n") }
            }),
        })
      })
      .pipe(Effect.orDie)
  }),
}
