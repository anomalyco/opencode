export * as CancelTool from "./cancel.js"

import type { Context } from "@opencode/plugin/effect/plugin"
import { Effect, Schema } from "effect"
import { Flag } from "../../flag.js"
import { Job } from "../../job.js"
import type { JobList } from "../../job/list.js"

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

type Outcome = "cancelled" | "finished" | "subagent" | "missing"

const line = (id: string, outcome: Outcome) =>
  outcome === "cancelled"
    ? `Cancelled ${id}.`
    : outcome === "finished"
      ? `${id} had already finished.`
      : outcome === "subagent"
        ? `${id} is a subagent, which cancel doesn't stop yet.`
        : `No running background work with id ${id}.`

export const Plugin = {
  id: "opencode.tool.cancel",
  effect: Effect.fn("CancelTool.Plugin")(function* (ctx: Context) {
    const jobs = yield* Job.Service
    const flags = yield* Flag.Service

    // Only the caller's own running work; another session's jobs read as missing. Subagents report through their own
    // outbox and can start more work while they stop, so stopping one needs its whole tree; it's left for later.
    const cancel = Effect.fnUntraced(function* (job: JobList.Item | undefined) {
      if (!job) return "missing" as const
      if (job.kind === "subagent") return "subagent" as const
      const info = yield* jobs.cancel(job.id, { quiet: true })
      // It finished, started reporting or was cancelled by someone else first, so its <background-result> still follows.
      return info?.quiet ? ("cancelled" as const) : ("finished" as const)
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
              const running = new Map(
                (yield* jobs.backgroundJobs)
                  .filter((job) => job.sessionID === context.sessionID && job.status === "running")
                  .map((job) => [job.id, job]),
              )
              const lines = yield* Effect.forEach([...new Set(input.ids)], (id) =>
                cancel(running.get(id)).pipe(Effect.map((outcome) => line(id, outcome))),
              )
              return { output: lines.join("\n") }
            }),
        })
      })
      .pipe(Effect.orDie)
  }),
}
