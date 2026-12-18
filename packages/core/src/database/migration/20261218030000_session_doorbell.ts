import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20261218030000_session_doorbell",
  statements: [
    `ALTER TABLE \`session_v2\` ADD \`doorbell\` integer DEFAULT false NOT NULL;`,
    `CREATE INDEX \`session_v2_doorbell_idx\` ON \`session_v2\` (\`id\`) WHERE "session_v2"."doorbell" = 1;`,
    `UPDATE \`session_v2\` SET \`doorbell\` = 1 WHERE \`id\` IN (SELECT \`session_id\` FROM \`session_inbox\` WHERE \`wake_on_restart\` = 1);`,
    `UPDATE \`session_inbox\` SET \`wake_on_restart\` = 0 WHERE \`wake_on_restart\` = 1;`,
  ],
}

export default migration
