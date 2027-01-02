export * as ArtifactProgress from "./progress.js"

import type { Progress } from "@opencode/schema/job"
import { Context, Effect, Option } from "effect"
import { Job } from "../job.js"

/** Publishes artifact progress to a direct tool call, such as its tool-progress metadata. */
export const Report = Context.Reference<((progress: Progress) => Effect.Effect<void>) | undefined>(
  "@opencode/ArtifactProgress/Report",
  { defaultValue: () => undefined },
)

/** Reports directory and upload progress to the enclosing tool call and, when present, its Code Mode job. */
export const report = Effect.fnUntraced(function* (progress: Progress) {
  const reporter = yield* Report
  if (reporter !== undefined) yield* reporter(progress)
  const parent = yield* Job.BlockingParent
  if (parent === undefined) return
  const jobs = yield* Effect.serviceOption(Job.Service)
  if (Option.isNone(jobs)) return
  yield* jobs.value.progress(parent, progress).pipe(Effect.ignore)
})
