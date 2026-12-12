import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20261211112203_session_asset",
  statements: [
    `
        CREATE TABLE \`session_asset\` (
          \`id\` text PRIMARY KEY,
          \`session_id\` text NOT NULL,
          \`message_id\` text NOT NULL,
          \`seq\` integer NOT NULL,
          \`position\` integer NOT NULL,
          \`call_id\` text,
          \`source\` text NOT NULL,
          \`type\` text NOT NULL,
          \`mime\` text NOT NULL,
          \`name\` text,
          \`key\` text NOT NULL,
          \`blob_id\` text,
          \`path\` text,
          \`environment_id\` text,
          \`bytes\` integer,
          \`width\` integer,
          \`height\` integer,
          \`duration_ms\` integer,
          \`text\` text,
          \`time_created\` integer NOT NULL,
          \`time_updated\` integer NOT NULL,
          CONSTRAINT \`fk_session_asset_session_id_session_v2_id_fk\` FOREIGN KEY (\`session_id\`) REFERENCES \`session_v2\`(\`id\`) ON DELETE CASCADE,
          CONSTRAINT \`fk_session_asset_blob_id_blob_v2_id_fk\` FOREIGN KEY (\`blob_id\`) REFERENCES \`blob_v2\`(\`id\`) ON DELETE SET NULL
        );
      `,
    `CREATE INDEX \`session_asset_session_seq_idx\` ON \`session_asset\` (\`session_id\`,\`seq\`,\`position\`);`,
    `CREATE INDEX \`session_asset_session_key_idx\` ON \`session_asset\` (\`session_id\`,\`key\`);`,
    `CREATE INDEX \`session_asset_blob_idx\` ON \`session_asset\` (\`blob_id\`);`,
  ],
}

export default migration
