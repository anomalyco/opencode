import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20261125002931_artifact-provider",
  statements: [
    `ALTER TABLE \`artifact\` ADD \`visibility\` text;`,
    `ALTER TABLE \`artifact\` ADD \`destination\` text;`,
    `ALTER TABLE \`artifact\` ADD \`manifest\` text DEFAULT '{"spa":false,"bindings":[],"crons":[]}' NOT NULL;`,
    `ALTER TABLE \`artifact\` ADD \`receipt\` text;`,
    // Before providers declared audiences, Console's artifacts were its members' and local ones this server's.
    `UPDATE \`artifact\` SET \`visibility\` = 'private' WHERE \`provider\` = 'console';`,
    `UPDATE \`artifact\` SET \`visibility\` = 'local', \`destination\` = 'local' WHERE \`provider\` = 'local';`,
  ],
}

export default migration
