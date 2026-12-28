import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20261210230000_session_side_threads",
  statements: [`ALTER TABLE \`session_v2\` ADD \`fork_side\` integer;`],
}

export default migration
