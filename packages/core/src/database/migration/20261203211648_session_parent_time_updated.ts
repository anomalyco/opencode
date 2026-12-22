import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20261203211648_session_parent_time_updated",
  statements: [
    `DROP INDEX IF EXISTS \`session_v2_parent_idx\`;`,
    `CREATE INDEX \`session_v2_parent_time_updated_idx\` ON \`session_v2\` (\`parent_id\`,\`time_updated\`);`,
  ],
}

export default migration
