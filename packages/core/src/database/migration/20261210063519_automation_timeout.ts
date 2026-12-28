import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20261210063519_automation_timeout",
  statements: [`ALTER TABLE \`automation\` ADD \`timeout\` text;`],
}

export default migration
