export * as CodeModeSnapshotSweep from "./snapshot-sweep.js"

import { sql } from "drizzle-orm"
import { Duration, Effect, Layer, Schedule } from "effect"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { Database } from "../database/database.js"
import { EnvironmentHost } from "../environment/host.js"
import { Flag } from "../flag.js"
import { JobTable } from "../job/sql.js"
import { SessionMessageTable, SessionPartTable, SessionTable } from "../session/sql.js"
import { CodeModeSnapshotFile } from "./snapshot-file.js"
import { CodeModeSnapshots } from "./snapshots.js"

/**
 * The run IDs a snapshot still belongs to: an execute call whose part is running, and a Code Mode job that has not
 * settled. A backgrounded script's call is completed, so its job row is the only reference left. A job's ID is its
 * script's run ID, so the snapshot is named after the job.
 */
const keep = Effect.fn("CodeModeSnapshotSweep.keep")(function* (db: Database.Interface["db"]) {
  // Only a session holding an execution claim can have a running call. A backgrounded script's session may be idle,
  // so its running job rows are included too; the part and message reads are then bounded by the session_id indexes.
  // Each arm repeats its active-session subquery instead of sharing one `UNION` CTE: a compound CTE is materialized
  // and makes the planner scan every session row, while a plain `IN (SELECT ... WHERE time_suspended IS NOT NULL)`
  // reads the partial index. The arms overlap for a session that is both suspended and running a job; the Set below
  // dedups.
  const runs = yield* db
    .all<{ readonly runID: unknown }>(
      sql`
        SELECT json_extract(part.data, '$.state.data.runID') AS runID
        FROM ${SessionPartTable} AS part
        WHERE part.session_id IN (SELECT id FROM ${SessionTable} WHERE time_suspended IS NOT NULL)
          AND part.type = 'tool'
          AND json_extract(part.data, '$.state.status') = 'running'
          AND json_extract(part.data, '$.state.data.runID') IS NOT NULL
        UNION ALL
        SELECT json_extract(part.data, '$.state.data.runID') AS runID
        FROM ${SessionPartTable} AS part
        WHERE part.session_id IN (SELECT session_id FROM ${JobTable} WHERE kind = 'codemode' AND status = 'running')
          AND part.type = 'tool'
          AND json_extract(part.data, '$.state.status') = 'running'
          AND json_extract(part.data, '$.state.data.runID') IS NOT NULL
        UNION ALL
        SELECT json_extract(content.value, '$.state.data.runID') AS runID
        FROM ${SessionMessageTable} AS message, json_each(message.data, '$.content') AS content
        WHERE message.session_id IN (SELECT id FROM ${SessionTable} WHERE time_suspended IS NOT NULL)
          AND message.type = 'assistant'
          AND json_array_length(message.data, '$.content') > 0
          AND json_extract(content.value, '$.type') = 'tool'
          AND json_extract(content.value, '$.state.status') = 'running'
          AND json_extract(content.value, '$.state.data.runID') IS NOT NULL
        UNION ALL
        SELECT json_extract(content.value, '$.state.data.runID') AS runID
        FROM ${SessionMessageTable} AS message, json_each(message.data, '$.content') AS content
        WHERE message.session_id IN (SELECT session_id FROM ${JobTable} WHERE kind = 'codemode' AND status = 'running')
          AND message.type = 'assistant'
          AND json_array_length(message.data, '$.content') > 0
          AND json_extract(content.value, '$.type') = 'tool'
          AND json_extract(content.value, '$.state.status') = 'running'
          AND json_extract(content.value, '$.state.data.runID') IS NOT NULL
        UNION ALL
        SELECT id AS runID FROM ${JobTable} WHERE kind = 'codemode' AND status = 'running'
      `,
    )
    .pipe(Effect.orDie)
  return new Set(runs.flatMap((run) => (typeof run.runID === "string" ? [run.runID] : [])))
})

/** Deletes snapshots no running call or job refers to, and stale temporary files. Only with full Code Mode on. */
export const sweep = Effect.fn("CodeModeSnapshotSweep.sweep")(function* () {
  if (!(yield* Flag.enabled("full_codemode"))) return
  const database = yield* Database.Service
  const db = database.db
  const store = yield* CodeModeSnapshots.Service
  yield* store.sweep({ keep: keep(db) })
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
