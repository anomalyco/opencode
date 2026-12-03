import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20261203145000_session_image_budget",
  statements: [
    `
        CREATE TABLE \`session_image_budget\` (
          \`session_id\` text NOT NULL,
          \`epoch\` text NOT NULL,
          \`message_id\` text NOT NULL,
          \`image\` text NOT NULL,
          CONSTRAINT \`session_image_budget_pk\` PRIMARY KEY(\`session_id\`, \`epoch\`, \`message_id\`, \`image\`),
          CONSTRAINT \`fk_session_image_budget_session_id_session_v2_id_fk\` FOREIGN KEY (\`session_id\`) REFERENCES \`session_v2\`(\`id\`) ON DELETE CASCADE
        );
      `,
  ],
}

export default migration
