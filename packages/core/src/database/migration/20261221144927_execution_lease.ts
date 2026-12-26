import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20261221144927_execution_lease",
  statements: [
    `
        CREATE TABLE \`execution_lease\` (
          \`key\` text PRIMARY KEY,
          \`generation\` text NOT NULL,
          \`expires_at\` integer NOT NULL
        );
      `,
  ],
}

export default migration
