import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20261202195633_session_doorbell",
  statements: [
    `ALTER TABLE \`session_v2\` ADD \`doorbell\` text;`,
    `CREATE INDEX \`session_v2_doorbell_idx\` ON \`session_v2\` (\`id\`) WHERE "session_v2"."doorbell" IS NOT NULL;`,
    `UPDATE \`session_v2\` SET \`doorbell\` = 'steer' WHERE \`revert\` IS NULL AND \`id\` IN (SELECT \`session_id\` FROM \`session_inbox\` WHERE \`wake_on_restart\` = 1);`,
    `ALTER TABLE \`session_inbox\` DROP COLUMN \`wake_on_restart\`;`,
  ],
}

export default migration
