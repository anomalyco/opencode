import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20261206072820_perf_composite_indexes",
  statements: [
    `DROP INDEX IF EXISTS \`session_v2_project_idx\`;`,
    `DROP INDEX IF EXISTS \`session_v2_parent_time_updated_idx\`;`,
    `CREATE INDEX \`session_v2_parent_time_updated_id_idx\` ON \`session_v2\` (\`parent_id\`,\`time_updated\`,\`id\`);`,
    `CREATE INDEX \`session_v2_time_updated_id_idx\` ON \`session_v2\` (\`time_updated\`,\`id\`);`,
    `CREATE INDEX \`session_v2_directory_time_updated_id_idx\` ON \`session_v2\` (\`directory\`,\`time_updated\`,\`id\`);`,
    `CREATE INDEX \`session_v2_project_time_updated_id_idx\` ON \`session_v2\` (\`project_id\`,\`time_updated\`,\`id\`);`,
  ],
}

export default migration
