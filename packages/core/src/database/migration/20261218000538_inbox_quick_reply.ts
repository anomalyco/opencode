import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20261218000538_inbox_quick_reply",
  statements: [
    `ALTER TABLE \`session_inbox\` ADD \`quick_reply_status\` text;`,
    `ALTER TABLE \`session_inbox\` ADD \`quick_reply_text\` text;`,
  ],
}

export default migration
