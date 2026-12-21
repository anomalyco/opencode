import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20261120004954_machine-key",
  statements: [
    `ALTER TABLE \`machine\` ADD \`key\` text;`,
    `CREATE UNIQUE INDEX \`machine_key_idx\` ON \`machine\` (\`key\`);`,
  ],
}

export default migration
