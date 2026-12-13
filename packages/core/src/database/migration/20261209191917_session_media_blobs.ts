import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20261209191917_session_media_blobs",
  statements: [
    `
        CREATE TABLE \`blob_ref_v2\` (
          \`session_id\` text NOT NULL,
          \`message_id\` text NOT NULL,
          \`blob_id\` text NOT NULL,
          \`seq\` integer NOT NULL,
          CONSTRAINT \`blob_ref_v2_pk\` PRIMARY KEY(\`session_id\`, \`message_id\`, \`blob_id\`),
          CONSTRAINT \`fk_blob_ref_v2_session_id_session_v2_id_fk\` FOREIGN KEY (\`session_id\`) REFERENCES \`session_v2\`(\`id\`) ON DELETE CASCADE,
          CONSTRAINT \`fk_blob_ref_v2_blob_id_blob_v2_id_fk\` FOREIGN KEY (\`blob_id\`) REFERENCES \`blob_v2\`(\`id\`) ON DELETE CASCADE
        );
      `,
    `CREATE INDEX \`blob_v2_session_hash_idx\` ON \`blob_v2\` (\`session_id\`,\`hash\`);`,
    `CREATE INDEX \`blob_ref_v2_blob_idx\` ON \`blob_ref_v2\` (\`blob_id\`);`,
    `CREATE INDEX \`blob_ref_v2_session_seq_idx\` ON \`blob_ref_v2\` (\`session_id\`,\`seq\`);`,
  ],
}

export default migration
