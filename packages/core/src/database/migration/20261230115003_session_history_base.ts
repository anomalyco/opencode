import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20261230115003_session_history_base",
  statements: [
    `
        CREATE TABLE \`session_history_base\` (
          \`session_id\` text PRIMARY KEY,
          \`base_session_id\` text NOT NULL,
          \`base_seq\` integer NOT NULL,
          \`excluded_ids\` text NOT NULL,
          CONSTRAINT \`fk_session_history_base_session_id_session_v2_id_fk\` FOREIGN KEY (\`session_id\`) REFERENCES \`session_v2\`(\`id\`) ON DELETE CASCADE,
          CONSTRAINT \`fk_session_history_base_base_session_id_session_v2_id_fk\` FOREIGN KEY (\`base_session_id\`) REFERENCES \`session_v2\`(\`id\`) ON DELETE RESTRICT
        );
      `,
    `CREATE INDEX \`session_history_base_base_session_idx\` ON \`session_history_base\` (\`base_session_id\`,\`base_seq\`);`,
  ],
}

export default migration
