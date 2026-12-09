import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20260622142730_simplify_session_context_epoch",
  statements: [
    `ALTER TABLE \`session_context_epoch\` DROP COLUMN \`agent\`;`,
    `ALTER TABLE \`session_context_epoch\` DROP COLUMN \`replacement_seq\`;`,
    `ALTER TABLE \`session_context_epoch\` DROP COLUMN \`revision\`;`,
  ],
}

export default migration
