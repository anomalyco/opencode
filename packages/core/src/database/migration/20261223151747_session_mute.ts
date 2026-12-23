import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20261223151747_session_mute",
  statements: [`ALTER TABLE \`session_v2\` ADD \`mute\` text;`],
}

export default migration
