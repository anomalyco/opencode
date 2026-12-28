import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20261228052453_tool_state",
  statements: [
    `
        CREATE TABLE \`tool_blob\` (
          \`hash\` text PRIMARY KEY,
          \`value\` text NOT NULL
        );
      `,
    `
        CREATE TABLE \`tool_state\` (
          \`session_id\` text PRIMARY KEY,
          \`model\` text NOT NULL,
          \`epoch_start\` integer NOT NULL,
          \`baseline\` text NOT NULL,
          \`changes\` text NOT NULL,
          CONSTRAINT \`fk_tool_state_session_id_session_v2_id_fk\` FOREIGN KEY (\`session_id\`) REFERENCES \`session_v2\`(\`id\`) ON DELETE CASCADE
        );
      `,
  ],
}

export default migration
