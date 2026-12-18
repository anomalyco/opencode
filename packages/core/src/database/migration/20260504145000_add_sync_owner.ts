import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20260504145000_add_sync_owner",
  statements: [`ALTER TABLE \`event_sequence\` ADD \`owner_id\` text;`],
}

export default migration
