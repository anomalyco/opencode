import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20261116181958_automation_event_position",
  statements: [`ALTER TABLE \`automation\` ADD \`event_position\` text;`],
}

export default migration
