import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20260910120000_clear_v1_session_permission",
  statements: [`UPDATE \`session_v2\` SET \`permission\` = NULL;`],
}

export default migration
