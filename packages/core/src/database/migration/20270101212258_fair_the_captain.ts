import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20270101212258_fair_the_captain",
  statements: [
    `ALTER TABLE \`credential\` ADD \`name\` text;`,
    `ALTER TABLE \`credential\` ADD \`scope\` text;`,
    `ALTER TABLE \`credential\` ADD \`scope_key\` text;`,
    `ALTER TABLE \`credential\` ADD \`project_id\` text REFERENCES \`project\`(\`id\`) ON DELETE CASCADE;`,
    `CREATE UNIQUE INDEX \`credential_secret_scope_name_idx\` ON \`credential\` (\`scope_key\`,\`name\`);`,
  ],
}

export default migration
