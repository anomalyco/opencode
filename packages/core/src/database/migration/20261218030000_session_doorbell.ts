import { sql } from "drizzle-orm"
import { Effect } from "effect"
import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Imperative = {
  id: "20261218030000_session_doorbell",
  up: (tx) =>
    Effect.gen(function* () {
      // Earlier drafts of this PR dropped wake_on_restart under 20261202195633; restore it for those databases.
      if (!(yield* tx.get(sql`SELECT 1 FROM pragma_table_info('session_inbox') WHERE name = 'wake_on_restart'`)))
        yield* tx.run(sql`ALTER TABLE session_inbox ADD wake_on_restart integer DEFAULT false NOT NULL`)
      const doorbell = yield* tx.get<{ type: string; notnull: number }>(
        sql`SELECT lower(type) AS type, "notnull" FROM pragma_table_info('session_v2') WHERE name = 'doorbell'`,
      )
      if (!doorbell) {
        yield* tx.run(sql`ALTER TABLE session_v2 ADD doorbell integer DEFAULT false NOT NULL`)
      } else if (doorbell.type !== "integer" || doorbell.notnull === 0) {
        // Pre-boolean preview drafts created doorbell as nullable text; rebuild it while preserving ringing wakes.
        const ringing = yield* tx.all<{ id: string }>(
          sql`SELECT id FROM session_v2 WHERE doorbell IS NOT NULL AND doorbell != '0'`,
        )
        yield* tx.run(sql`DROP INDEX IF EXISTS session_v2_doorbell_idx`)
        yield* tx.run(sql`ALTER TABLE session_v2 DROP COLUMN doorbell`)
        yield* tx.run(sql`ALTER TABLE session_v2 ADD doorbell integer DEFAULT false NOT NULL`)
        for (const row of ringing) yield* tx.run(sql`UPDATE session_v2 SET doorbell = 1 WHERE id = ${row.id}`)
      }
      yield* tx.run(
        sql`CREATE INDEX IF NOT EXISTS session_v2_doorbell_idx ON session_v2 (id) WHERE "session_v2"."doorbell" = 1`,
      )
      yield* tx.run(
        sql`UPDATE session_v2 SET doorbell = 1 WHERE id IN (SELECT session_id FROM session_inbox WHERE wake_on_restart = 1)`,
      )
      yield* tx.run(sql`UPDATE session_inbox SET wake_on_restart = 0 WHERE wake_on_restart = 1`)
    }),
}

export default migration
