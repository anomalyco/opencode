export * as CancelTool from "./cancel.js"

import type { Context } from "@opencode/plugin/effect/plugin"
import { Effect, Option, Schema } from "effect"
import { Flag } from "../../flag.js"
import { Job } from "../../job.js"
import type { JobList } from "../../job/list.js"
import { Session } from "../../session.js"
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

type Outcome = "cancelled" | "finished" | "missing"

const line = (id: string, outcome: Outcome) =>
  outcome === "cancelled"
    ? `Cancelled ${id}.`
    : outcome === "finished"
      ? `${id} had already finished.`
      : `No running background work with id ${id}.`

export const Plugin = {
  id: "opencode.tool.cancel",
  effect: Effect.fn("CancelTool.Plugin")(function* (ctx: Context) {
    const jobs = yield* Job.Service
    const sessions = yield* Session.Service
    const flags = yield* Flag.Service
    const { stopTree } = SessionStopTree.make(sessions, jobs)

    // Only the caller's own running work; another session's jobs read as missing.
    const cancelJob = Effect.fnUntraced(function* (job: JobList.Item) {
      const info = yield* jobs.cancel(job.id, { quiet: true })
      // It finished, started reporting or was cancelled by someone else first, so its <background-result> still follows.
      return info?.quiet ? ("cancelled" as const) : ("finished" as const)
    })

    // A subagent is a child session of the caller. Its job entry goes once it reports while its own work still runs, so
    // it's found by session too. Stopping it stops its jobs and subagents, waits until they're idle, and keeps every
    // report in the tree from reaching the caller, as `w.close()` does.
    const stopSubagent = Effect.fnUntraced(function* (
      callerID: Session.ID,
      id: string,
      listed: ReadonlyArray<JobList.Item>,
    ) {
      const sessionID = Schema.decodeUnknownOption(Session.ID)(id)
      if (Option.isNone(sessionID)) return "missing" as const
      const child = yield* sessions.get(sessionID.value).pipe(Effect.option)
      if (Option.isNone(child) || child.value.parentID !== callerID) return "missing" as const
      const busy =
        (yield* sessions.active).has(child.value.id) ||
        listed.some((job) => job.status === "running" && (job.id === id || job.sessionID === id))
      if (!busy) return "finished" as const
      yield* stopTree(child.value.id)
      return "cancelled" as const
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
              const listed = yield* jobs.backgroundJobs
              const running = new Map(
                listed
                  .filter((job) => job.sessionID === context.sessionID && job.status === "running")
                  .map((job) => [job.id, job]),
              )
              const outcome = (id: string) => {
                const job = running.get(id)
                if (job && job.kind !== "subagent") return cancelJob(job)
                return stopSubagent(context.sessionID, id, listed)
              }
              // Uninterruptible like Job.cancel: a stop that began runs to the end.
              const lines = yield* Effect.forEach([...new Set(input.ids)], (id) =>
                outcome(id).pipe(
                  Effect.uninterruptible,
                  Effect.map((result) => line(id, result)),
                ),
              )
              return { output: lines.join("\n") }
            }),
        })
      })
      .pipe(Effect.orDie)
  }),
}
