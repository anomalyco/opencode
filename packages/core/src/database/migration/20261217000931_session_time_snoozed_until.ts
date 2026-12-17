import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20261217000931_session_time_snoozed_until",
  statements: [`ALTER TABLE \`session_v2\` ADD \`time_snoozed_until\` integer;`],
}

export default migration
