export * as CodeModeReplRetention from "./repl-retention.js"

import { Duration, Effect, Layer, Schedule } from "effect"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { Database } from "../database/database.js"
import { EnvironmentHost } from "../environment/host.js"
import { CodeModeRepl } from "./repl.js"

/** Removes old or oversized persisted REPL state that no active claim or running Code Mode job needs. */
export const sweep = Effect.gen(function* () {
  const repl = yield* CodeModeRepl.Service
  const db = (yield* Database.Service).db
  return yield* repl.sweepPersisted(db)
})

/** Runs one sweep at boot and repeats hourly, like the other cache and output retention sweepers. */
export const node = makeGlobalNode({
  name: "codemode-repl-retention",
  layer: Layer.effectDiscard(
    Effect.gen(function* () {
      // Runtimes without a local execution plane (such as workerd) do not run persistent Code Mode REPLs.
      const host = yield* EnvironmentHost.Service
      if (!host.available) return
      yield* sweep.pipe(
        // A database defect must not take the retention fiber down for good.
        Effect.catchDefect((defect) => Effect.logWarning("failed to sweep persisted Code Mode REPL state", { defect })),
        Effect.repeat(Schedule.spaced(Duration.hours(1))),
        Effect.forkScoped,
      )
    }),
  ),
  deps: [EnvironmentHost.node, Database.node, CodeModeRepl.node],
})
