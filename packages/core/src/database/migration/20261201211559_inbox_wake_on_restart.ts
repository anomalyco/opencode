import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20261201211559_inbox_wake_on_restart",
  statements: [`ALTER TABLE \`session_inbox\` ADD \`wake_on_restart\` integer DEFAULT false NOT NULL;`],
}

export default migration
