import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20261222182757_session_mute",
  statements: [
    `ALTER TABLE \`session_v2\` ADD \`mute\` text;`,
    `ALTER TABLE \`session_v2\` ADD \`unread\` integer DEFAULT false NOT NULL;`,
  ],
}

export default migration
