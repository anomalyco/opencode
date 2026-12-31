export * as CodeModeSnapshotSweep from "./snapshot-sweep.js"

import { and, eq, isNotNull } from "drizzle-orm"
import { Duration, Effect, Layer, Schedule } from "effect"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { isRecord } from "@opencode/util/record"
import { Database } from "../database/database.js"
import { EnvironmentHost } from "../environment/host.js"
import { JobTable } from "../job/sql.js"
import { SessionHistory } from "../session/history.js"
import { SessionTable } from "../session/sql.js"
import { CodeModeSnapshotFile } from "./snapshot-file.js"
import { CodeModeSnapshots } from "./snapshots.js"

/**
 * The run IDs a restart may still resume: an execute call running in an unfinished assistant message of a claimed
 * session, and a Code Mode job that has not settled. A backgrounded script's call is completed, so its job row is the
 * only reference left. A job's ID is its script's run ID, so the snapshot is named after the job.
 */
const keep = Effect.fn("CodeModeSnapshotSweep.keep")(function* (db: Database.Interface["db"]) {
  // Shutdown and crashes preserve the claim of every session with a call in flight.
  const claimed = yield* db
    .select({ id: SessionTable.id })
    .from(SessionTable)
    .where(isNotNull(SessionTable.time_suspended))
    .all()
    .pipe(Effect.orDie)
  const messages = yield* Effect.forEach(claimed, (session) =>
    SessionHistory.incompleteAssistants(db, session.id).pipe(Effect.orDie),
  )
  const calls = messages
    .flat()
    .flatMap((message) => (message.type === "assistant" ? message.content : []))
    .flatMap((part) =>
      part.type === "tool" &&
      part.name === "execute" &&
      part.state.status === "running" &&
      isRecord(part.state.data) &&
      typeof part.state.data.runID === "string"
        ? [part.state.data.runID]
        : [],
    )
  // Read after the calls: a resume writes the job row before it completes the call.
  const jobs = yield* db
    .select({ id: JobTable.id })
    .from(JobTable)
    .where(and(eq(JobTable.kind, "codemode"), eq(JobTable.status, "running")))
    .all()
    .pipe(Effect.orDie)
  return new Set([...calls, ...jobs.map((job) => job.id)])
})

/** Deletes snapshots no running call or job refers to, and stale temporary files. */
export const sweep = Effect.fn("CodeModeSnapshotSweep.sweep")(function* () {
  const database = yield* Database.Service
  const store = yield* CodeModeSnapshots.Service
  yield* store.sweep({ keep: keep(database.db) })
})

/** Boots one sweep and repeats it hourly, once per process, like the shell-output cleanup. */
export const node = makeGlobalNode({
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
  deps: [Database.node, CodeModeSnapshotFile.node, EnvironmentHost.node],
})
