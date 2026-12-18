import { sql } from "drizzle-orm"
import { Effect } from "effect"
import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Imperative = {
  id: "20261218000000_session_doorbell",
  up: (tx) =>
    Effect.gen(function* () {
      // Earlier drafts of this PR dropped wake_on_restart under 20261202195633; restore it for those databases.
      if (!(yield* tx.get(sql`SELECT 1 FROM pragma_table_info('session_inbox') WHERE name = 'wake_on_restart'`)))
        yield* tx.run(sql`ALTER TABLE session_inbox ADD wake_on_restart integer DEFAULT false NOT NULL`)
      if (!(yield* tx.get(sql`SELECT 1 FROM pragma_table_info('session_v2') WHERE name = 'doorbell'`)))
        yield* tx.run(sql`ALTER TABLE session_v2 ADD doorbell integer DEFAULT false NOT NULL`)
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
