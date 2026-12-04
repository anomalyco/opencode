export * as CodeModeSnapshotSweep from "./snapshot-sweep.js"

import { and, eq, sql } from "drizzle-orm"
import { Duration, Effect, Layer, Schedule } from "effect"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { Database } from "../database/database.js"
import { EnvironmentHost } from "../environment/host.js"
import { Flag } from "../flag.js"
import { JobTable } from "../job/sql.js"
import { SessionMessageTable, SessionPartTable } from "../session/sql.js"
import { CodeModeSnapshotFile } from "./snapshot-file.js"
import { CodeModeSnapshots } from "./snapshots.js"

/**
 * The run IDs a snapshot still belongs to: an execute call whose part is running, and a Code Mode job that has not
 * settled. A backgrounded script's call is completed, so its job row is the only reference left.
 */
export const keep = Effect.fn("CodeModeSnapshotSweep.keep")(function* () {
  const db = (yield* Database.Service).db
  // Tool parts live in their own rows, or inline in the message when part rows are off.
  const parts = yield* db
    .all<{ readonly runID: unknown }>(
      sql`
        SELECT json_extract(part.data, '$.state.data.runID') AS runID
        FROM ${SessionPartTable} AS part
        WHERE part.type = 'tool'
          AND json_extract(part.data, '$.state.status') = 'running'
          AND json_extract(part.data, '$.state.data.runID') IS NOT NULL
        UNION ALL
        SELECT json_extract(content.value, '$.state.data.runID') AS runID
        FROM ${SessionMessageTable} AS message, json_each(message.data, '$.content') AS content
        WHERE message.type = 'assistant'
          AND json_array_length(message.data, '$.content') > 0
          AND json_extract(content.value, '$.type') = 'tool'
          AND json_extract(content.value, '$.state.status') = 'running'
          AND json_extract(content.value, '$.state.data.runID') IS NOT NULL
      `,
    )
    .pipe(Effect.orDie)
  const jobs = yield* db
    .select({ id: JobTable.id })
    .from(JobTable)
    .where(and(eq(JobTable.kind, "codemode"), eq(JobTable.status, "running")))
    .all()
    .pipe(Effect.orDie)
  return new Set([
    ...parts.flatMap((part) => (typeof part.runID === "string" ? [part.runID] : [])),
    ...jobs.map((job) => job.id),
  ])
})

/** Deletes snapshots no running call or job refers to, and stale temporary files. Only with full Code Mode on. */
export const sweep = Effect.fn("CodeModeSnapshotSweep.sweep")(function* () {
  if (!(yield* Flag.enabled("full_codemode"))) return
  const runs = yield* keep()
  const store = yield* CodeModeSnapshots.Service
  yield* store.sweep({ keep: (runID) => runs.has(runID) })
})

/** Boots one sweep and repeats it hourly, like the shell-output cleanup. */
export const node = makeLocationNode({
  name: "codemode-snapshot-sweep",
  layer: Layer.effectDiscard(
    Effect.gen(function* () {
      // Runtimes without a local execution plane (such as workerd) have no cache directory to sweep and must not hold
      // an idle periodic timer open.
      const host = yield* EnvironmentHost.Service
      if (!host.available) return
      yield* sweep().pipe(
        // A database or filesystem defect must not take the cleanup fiber down for good.
        Effect.catchDefect((defect) => Effect.logWarning("failed to sweep Code Mode snapshots", { defect })),
        Effect.repeat(Schedule.spaced(Duration.hours(1))),
        Effect.forkScoped,
      )
    }),
  ),
  deps: [Flag.node, Database.node, CodeModeSnapshotFile.node, EnvironmentHost.node],
})
