import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20261230115313_session_execution_ownership",
  statements: [
    `
        CREATE TABLE \`execution_process\` (
          \`id\` text PRIMARY KEY,
          \`generation\` integer NOT NULL,
          \`managed\` integer NOT NULL,
          \`heartbeat_expires_at\` integer NOT NULL,
          \`retired_at\` integer
        );
      `,
    `ALTER TABLE \`session_v2\` ADD \`execution_owner\` text;`,
    `ALTER TABLE \`session_v2\` ADD \`execution_owner_generation\` integer;`,
    `ALTER TABLE \`session_v2\` ADD \`execution_generation\` integer;`,
    `ALTER TABLE \`session_v2\` ADD \`execution_heartbeat_expires_at\` integer;`,
  ],
}

export default migration
