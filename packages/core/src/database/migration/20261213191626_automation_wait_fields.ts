import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20261213191626_automation_wait_fields",
  statements: [
    `ALTER TABLE \`automation\` ADD \`on_expire\` text;`,
    `ALTER TABLE \`automation\` ADD \`max_failures\` integer;`,
    `ALTER TABLE \`automation\` ADD \`recent_runs\` text;`,
  ],
}

export default migration
