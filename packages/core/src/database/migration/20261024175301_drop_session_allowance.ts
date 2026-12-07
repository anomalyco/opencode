import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20261024175301_drop_session_allowance",
  statements: [`ALTER TABLE \`session_v2\` DROP COLUMN \`allowance\`;`],
}

export default migration
