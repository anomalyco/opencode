import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20260611035744_credential",
  statements: [
    `
        CREATE TABLE \`credential\` (
          \`id\` text PRIMARY KEY,
          \`connector_id\` text NOT NULL,
          \`method_id\` text NOT NULL,
          \`label\` text NOT NULL,
          \`value\` text NOT NULL,
          \`active\` integer DEFAULT false NOT NULL,
          \`time_created\` integer NOT NULL,
          \`time_updated\` integer NOT NULL
        );
      `,
    `CREATE UNIQUE INDEX \`credential_connector_active_idx\` ON \`credential\` (\`connector_id\`) WHERE "credential"."active" = 1;`,
  ],
}

export default migration
