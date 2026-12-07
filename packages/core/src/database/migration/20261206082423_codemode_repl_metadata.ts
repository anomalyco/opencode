import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20261206082423_codemode_repl_metadata",
  statements: [
    `ALTER TABLE \`codemode_repl_session\` ADD \`metadata\` text;`,
    `ALTER TABLE \`codemode_repl_session\` DROP COLUMN \`mode_key\`;`,
    `ALTER TABLE \`codemode_repl_session\` DROP COLUMN \`binding_names\`;`,
  ],
}

export default migration
