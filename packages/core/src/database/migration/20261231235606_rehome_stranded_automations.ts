import { containsDirectory } from "@opencode/util/path"
import { sql } from "drizzle-orm"
import { Effect } from "effect"
import type { DatabaseMigration } from "../migration.js"

// Data-only backfill for automations left under an old project_id when a directory
// gained a new project identity (e.g. git init) before #69585 moved them with their
// sessions. Schema is unchanged and older versions ignore unknown migration IDs.
const migration: DatabaseMigration.Imperative = {
  id: "20261231235606_rehome_stranded_automations",
  up: (tx) =>
    Effect.gen(function* () {
      const rows = yield* tx.all<{
        id: string
        directory: string
        next_project_id: string
        next_worktree: string
        previous_id: string
        previous_worktree: string
      }>(sql`
        SELECT
          automation.id,
          automation.directory,
          session_v2.project_id AS next_project_id,
          next.worktree AS next_worktree,
          previous.id AS previous_id,
          previous.worktree AS previous_worktree
        FROM automation
        JOIN session_v2 ON session_v2.id = CASE
          WHEN json_valid(automation.action)
            AND json_extract(automation.action, '$.type') = 'prompt'
            AND json_extract(automation.action, '$.to.session') IS NOT NULL
            THEN json_extract(automation.action, '$.to.session')
          ELSE automation.session_id
        END
        JOIN project AS next ON next.id = session_v2.project_id
        JOIN project AS previous ON previous.id = automation.project_id
        WHERE session_v2.project_id <> automation.project_id
          AND session_v2.workspace_id IS NULL
          AND next.id <> 'global'
      `)
      const moved = rows.filter(
        (row) =>
          containsDirectory(row.next_worktree, row.directory) &&
          (row.previous_id === "global" || containsDirectory(row.next_worktree, row.previous_worktree)),
      )
      yield* Effect.forEach(
        moved,
        (row) => tx.run(sql`UPDATE automation SET project_id = ${row.next_project_id} WHERE id = ${row.id}`),
        { discard: true },
      )
    }),
}

export default migration
