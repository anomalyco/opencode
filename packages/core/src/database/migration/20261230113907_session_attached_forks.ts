import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20261230113907_session_attached_forks",
  statements: [
    `ALTER TABLE \`session_v2\` ADD \`attached_to_session_id\` text;`,
    `ALTER TABLE \`session_v2\` ADD \`attached_source\` text;`,
    `ALTER TABLE \`session_v2\` ADD \`own_start_seq\` integer;`,
    `CREATE INDEX \`session_v2_attached_to_idx\` ON \`session_v2\` (\`attached_to_session_id\`) WHERE "session_v2"."attached_to_session_id" is not null;`,
  ],
}

export default migration
