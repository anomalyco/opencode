import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20260428004200_add_session_path",
  statements: [`ALTER TABLE \`session\` ADD \`path\` text;`],
}

export default migration
