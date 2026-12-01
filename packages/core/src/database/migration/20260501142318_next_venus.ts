import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20260501142318_next_venus",
  statements: [`ALTER TABLE \`session\` ADD \`agent\` text;`, `ALTER TABLE \`session\` ADD \`model\` text;`],
}

export default migration
