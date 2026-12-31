import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20261226141734_session_question",
  statements: [
    `
        CREATE TABLE \`session_question\` (
          \`id\` text PRIMARY KEY,
          \`session_id\` text NOT NULL,
          \`message_id\` text NOT NULL,
          \`tool_id\` text NOT NULL,
          \`form\` text NOT NULL,
          \`state\` text NOT NULL,
          \`time_created\` integer NOT NULL,
          \`time_settled\` integer,
          \`created_by\` text NOT NULL,
          \`settled_by\` text,
          \`owner\` text NOT NULL,
          \`pid\` integer NOT NULL,
          CONSTRAINT \`fk_session_question_session_id_session_v2_id_fk\` FOREIGN KEY (\`session_id\`) REFERENCES \`session_v2\`(\`id\`) ON DELETE CASCADE,
          CONSTRAINT \`fk_session_question_message_id_session_message_id_fk\` FOREIGN KEY (\`message_id\`) REFERENCES \`session_message\`(\`id\`) ON DELETE CASCADE
        );
      `,
    `CREATE UNIQUE INDEX \`session_question_tool_idx\` ON \`session_question\` (\`session_id\`,\`message_id\`,\`tool_id\`);`,
    `CREATE INDEX \`session_question_settled_idx\` ON \`session_question\` (\`time_settled\`);`,
  ],
}

export default migration
