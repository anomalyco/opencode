export * as CancelTool from "./cancel.js"

import type { Context } from "@opencode/plugin/effect/plugin"
import { Effect, Option, Schema } from "effect"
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
  idle: (id: string) => `${id} is already idle.`,
  missing: (id: string) => `No running background work with id ${id}.`,
}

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

    // Whether the caller's inbox holds an admitted <background-result> for this work, delivered after this call.
    const inboxed = (callerID: Session.ID, key: "childID" | "jobID", id: string) =>
      sessions.inbox(callerID).pipe(
        Effect.orElseSucceed(() => []),
        Effect.map((inbox) => inbox.some((item) => item.type === "synthetic" && item.payload.metadata?.[key] === id)),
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
        active.has(child.id) ||
        (yield* jobs.get(child.id))?.status === "running" ||
        (yield* SessionBackground.pendingInboxTree(child.id, {
          inbox: (id) => sessions.inbox(id).pipe(Effect.orElseSucceed(() => [])),
          children: (id) =>
            sessions
              .list({ parentID: id, limit: 1000 })
              .pipe(Effect.orElseSucceed(() => ({ data: [] })))
              .pipe(Effect.map((result) => result.data.map((item) => item.id))),
        })).length > 0 ||
        (yield* SessionBackground.outstanding(jobs, lookup, child.id, active)).length > 0
      // A report already admitted waits in the caller's inbox while this call runs, and is delivered after it.
      const reported = inboxed(callerID, "childID", child.id)
      // Idle: either its report is still on the way, or nothing is coming, as when it was already cancelled.
      if (!busy) return (yield* reported) ? ("finished" as const) : ("idle" as const)
      // Stopping marks the tree first, so a report not yet admitted is dropped.
      yield* stopTree(child.id)
      return (yield* reported) ? ("finished" as const) : ("cancelled" as const)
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
              // Read per id: an earlier id's stop can take a while, and work finishes meanwhile.
              const outcome = Effect.fnUntraced(function* (id: string) {
                const job = (yield* jobs.backgroundJobs).find(
                  (job) => job.id === id && job.sessionID === context.sessionID,
                )
                if (job && job.kind !== "subagent") {
                  if (job.status === "running") return yield* cancelJob(job)
                  // Settled, its <background-result> waiting to be admitted.
                  if (job.status === "completed" || job.status === "error") return "finished" as const
                }
                // Its <background-result> already admitted to the caller's inbox, delivered after this call.
                if (yield* inboxed(context.sessionID, "jobID", id)) return "finished" as const
                return yield* stopSubagent(context.sessionID, id)
              })
              const output = yield* Effect.forEach([...new Set(input.ids)], (id) =>
                outcome(id).pipe(Effect.map((result) => lines[result](id))),
              )
              return { output: output.join("\n") }
            }),
        })
      })
      .pipe(Effect.orDie)
  }),
}
