export * as CodeModeHandoff from "./handoff.js"

import { Effect } from "effect"
import { CodeModeTool } from "./tool.js"

/**
 * Prepares a planned handoff's Code Mode work: no new script starts, and every running full Code Mode run gets one
 * attempt to save itself for the next server. Returns the runs left unsaved, which end with the interrupted step.
 */
export const prepare: Effect.Effect<ReadonlyArray<string>> = Effect.gen(function* () {
  // Before the save pass, so a script that starts during it is not missed by the snapshot of runs.
  yield* CodeModeTool.blockStarts
  return yield* CodeModeTool.suspendAll
})

/**
 * A failed or abandoned PTY handoff: the snapshots just written have no next server coming, so cancel those runs
 * through execute's cancel and let scripts start again on this server.
 */
export const discard: Effect.Effect<void> = Effect.gen(function* () {
  yield* CodeModeTool.cancelSaved
  yield* CodeModeTool.unblockStarts
})
