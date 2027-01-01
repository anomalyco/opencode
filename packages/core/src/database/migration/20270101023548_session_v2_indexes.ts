import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20270101023548_session_v2_indexes",
  statements: [
    `DROP INDEX IF EXISTS \`session_v2_parent_time_updated_idx\`;`,
    `CREATE INDEX \`session_v2_time_updated_id_idx\` ON \`session_v2\` (\`time_updated\`,\`id\`);`,
    `CREATE INDEX \`session_v2_parent_updated_id_idx\` ON \`session_v2\` (\`parent_id\`,\`time_updated\`,\`id\`);`,
    `CREATE INDEX \`session_v2_project_parent_updated_id_idx\` ON \`session_v2\` (\`project_id\`,\`parent_id\`,\`time_updated\`,\`id\`);`,
    `CREATE INDEX \`session_v2_directory_parent_updated_id_idx\` ON \`session_v2\` (\`directory\`,\`parent_id\`,\`time_updated\`,\`id\`);`,
    `CREATE INDEX \`session_v2_fork_idx\` ON \`session_v2\` (\`fork_session_id\`,\`time_updated\`,\`id\`) WHERE "session_v2"."fork_session_id" is not null;`,
  ],
}

export default migration
