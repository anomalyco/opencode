import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20261218193410_claim_pid",
  statements: [`ALTER TABLE \`job\` ADD \`pid\` integer;`, `ALTER TABLE \`session_v2\` ADD \`suspended_pid\` integer;`],
}

export default migration
