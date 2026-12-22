import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20261010180456_project_time_archived",
  statements: [`ALTER TABLE \`project\` ADD \`time_archived\` integer;`],
}

export default migration
