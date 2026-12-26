import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20261224050003_automation_code_slot",
  statements: [`ALTER TABLE \`automation\` ADD \`code_started_for\` integer;`],
}

export default migration
