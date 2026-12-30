import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20261230113201_session_fork_cache_root",
  statements: [
    `ALTER TABLE \`session_v2\` ADD \`cache_root_id\` text;`,
    `CREATE INDEX \`session_v2_fork_session_idx\` ON \`session_v2\` (\`fork_session_id\`) WHERE "session_v2"."fork_session_id" is not null;`,
  ],
}

export default migration
