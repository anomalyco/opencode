import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20270101005304_automation_outcome_meta",
  statements: [
    `ALTER TABLE \`automation\` ADD \`last_outcome_at\` integer;`,
    `ALTER TABLE \`automation\` ADD \`last_delivery_session_id\` text;`,
  ],
}

export default migration
