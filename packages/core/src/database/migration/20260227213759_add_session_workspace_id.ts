import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20260227213759_add_session_workspace_id",
  statements: [
    `ALTER TABLE \`session\` ADD \`workspace_id\` text;`,
    `CREATE INDEX \`session_workspace_idx\` ON \`session\` (\`workspace_id\`);`,
  ],
}

export default migration
