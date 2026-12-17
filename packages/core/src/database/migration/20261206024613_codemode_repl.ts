import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20261206024613_codemode_repl",
  statements: [
    `
        CREATE TABLE \`codemode_repl_blob_ref\` (
          \`session_id\` text NOT NULL,
          \`hash\` text NOT NULL,
          CONSTRAINT \`codemode_repl_blob_ref_pk\` PRIMARY KEY(\`session_id\`, \`hash\`),
          CONSTRAINT \`fk_codemode_repl_blob_ref_session_id_session_v2_id_fk\` FOREIGN KEY (\`session_id\`) REFERENCES \`session_v2\`(\`id\`) ON DELETE CASCADE
        );
      `,
    `
        CREATE TABLE \`codemode_repl_blob\` (
          \`hash\` text PRIMARY KEY,
          \`bytes\` integer NOT NULL,
          \`data\` blob NOT NULL
        );
      `,
    `
        CREATE TABLE \`codemode_repl_session\` (
          \`session_id\` text PRIMARY KEY,
          \`mode_key\` text NOT NULL,
          \`visible_seq\` integer NOT NULL,
          \`root_blob\` blob NOT NULL,
          \`bytes\` integer NOT NULL,
          \`binding_names\` text NOT NULL,
          \`time_updated\` integer NOT NULL,
          CONSTRAINT \`fk_codemode_repl_session_session_id_session_v2_id_fk\` FOREIGN KEY (\`session_id\`) REFERENCES \`session_v2\`(\`id\`) ON DELETE CASCADE
        );
      `,
    `CREATE INDEX \`codemode_repl_blob_ref_hash_idx\` ON \`codemode_repl_blob_ref\` (\`hash\`);`,
  ],
}

export default migration
