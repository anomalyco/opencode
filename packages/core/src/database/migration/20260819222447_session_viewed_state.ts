import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20260819222447_session_viewed_state",
  statements: [
    `ALTER TABLE \`session_v2\` ADD \`time_idle\` integer;`,
    `ALTER TABLE \`session_v2\` ADD \`time_viewed\` integer;`,
    `ALTER TABLE \`session_v2\` ADD \`idle_outcome\` text;`,
  ],
}

export default migration
