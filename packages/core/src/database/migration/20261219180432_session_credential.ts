import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20261219180432_session_credential",
  statements: [`ALTER TABLE \`session_v2\` ADD \`credentials\` text;`],
}

export default migration
