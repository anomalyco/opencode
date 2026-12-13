import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20261213032904_task_ledger",
  statements: [
    `
        CREATE TABLE \`task\` (
          \`id\` text PRIMARY KEY,
          \`project_id\` text NOT NULL,
          \`session_id\` text,
          \`subject\` text NOT NULL,
          \`description\` text,
          \`status\` text DEFAULT 'pending' NOT NULL,
          \`owner\` text,
          \`time_created\` integer NOT NULL,
          \`time_updated\` integer NOT NULL
        );
      `,
    `CREATE INDEX \`task_project_idx\` ON \`task\` (\`project_id\`);`,
  ],
}

export default migration
