import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20261024002554_session_allowance",
  statements: [`ALTER TABLE \`session_v2\` ADD \`allowance\` real DEFAULT 0 NOT NULL;`],
}

export default migration
