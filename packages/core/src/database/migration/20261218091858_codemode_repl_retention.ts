import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20261218091858_codemode_repl_retention",
  statements: [
    `CREATE INDEX \`codemode_repl_session_time_updated_idx\` ON \`codemode_repl_session\` (\`time_updated\`);`,
  ],
}

export default migration
