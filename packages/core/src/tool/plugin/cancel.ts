export * as CancelTool from "./cancel.js"

import type { Context } from "@opencode/plugin/effect/plugin"
import { Effect, Schema } from "effect"
import { Flag } from "../../flag.js"
import { Job } from "../../job.js"
import { Session } from "../../session.js"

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

export const Plugin = {
  id: "opencode.tool.cancel",
  effect: Effect.fn("CancelTool.Plugin")(function* (ctx: Context) {
    const jobs = yield* Job.Service
    const flags = yield* Flag.Service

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
              // Only the caller's own running work: another session's jobs read as not running.
              const running = new Map(
                (yield* jobs.backgroundJobs)
                  .filter((job) => job.sessionID === context.sessionID && job.status === "running")
                  .map((job) => [job.id, job]),
              )
              const lines = yield* Effect.forEach(Array.from(new Set(input.ids)), (id) =>
                Effect.gen(function* () {
                  const job = running.get(id)
                  if (!job) return `No running background work with id ${id}.`
                  const info = yield* jobs.cancel(id, { quiet: true })
                  // It finished, or started reporting, after the list was read: its <background-result> still follows.
                  if (info?.status !== "cancelled" || !info.quiet) return `${id} had already finished.`
                  // A subagent's own commands and scripts stop with it.
                  if (job.kind === "subagent") yield* jobs.cancelSession(Session.ID.make(job.childSessionID))
                  return `Cancelled ${id}.`
                }),
              )
              return { output: lines.join("\n") }
            }),
        })
      })
      .pipe(Effect.orDie)
  }),
}
