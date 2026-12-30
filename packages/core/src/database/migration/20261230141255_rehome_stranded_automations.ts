import { containsDirectory } from "@opencode/util/path"
import { sql } from "drizzle-orm"
import { Effect } from "effect"
import type { DatabaseMigration } from "../migration.js"

// Before automations followed a directory's new project identity, re-identifying a directory (for example a plain
// folder becoming a git repo) moved its sessions but left their automations under the old project. Every run of such
// an automation then fails because its session moved to another project, and nothing moves it later because the
// directory already resolves to the new project. Re-home those automations to their session's project when both the
// automation's directory and its old project's worktree lie inside that project's worktree. A prompt to another
// session follows that target session's project, not its creator's.
const migration: DatabaseMigration.Imperative = {
  id: "20261230141255_rehome_stranded_automations",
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
          WHEN json_extract(automation.action, '$.type') = 'prompt'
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
