import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20261214101347_session_system_prompt",
  statements: [
    `
        CREATE TABLE \`session_system_prompt\` (
          \`session_id\` text NOT NULL,
          \`message_id\` text NOT NULL,
          \`seq\` integer NOT NULL,
          \`hash\` text NOT NULL,
          \`parts\` text NOT NULL,
          CONSTRAINT \`session_system_prompt_pk\` PRIMARY KEY(\`session_id\`, \`seq\`),
          CONSTRAINT \`fk_session_system_prompt_message_id_session_message_id_fk\` FOREIGN KEY (\`message_id\`) REFERENCES \`session_message\`(\`id\`) ON DELETE CASCADE
        );
      `,
    `CREATE INDEX \`session_system_prompt_message_idx\` ON \`session_system_prompt\` (\`message_id\`);`,
  ],
}

export default migration
