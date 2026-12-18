import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20261218002718_inbox_quick_reply",
  statements: [`ALTER TABLE \`session_inbox\` ADD \`quick_reply\` text;`],
}

export default migration
