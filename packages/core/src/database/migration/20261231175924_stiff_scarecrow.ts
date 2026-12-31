import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20261231175924_stiff_scarecrow",
  statements: [
    `
        CREATE TABLE \`device_client\` (
          \`id\` text PRIMARY KEY,
          \`name\` text,
          \`role\` text NOT NULL,
          \`platform\` text,
          \`key\` text,
          \`token_hash\` text,
          \`time_created\` integer NOT NULL,
          \`time_last_seen\` integer NOT NULL
        );
      `,
    `
        CREATE TABLE \`device_legacy_token\` (
          \`id\` text PRIMARY KEY,
          \`token_hash\` text NOT NULL,
          \`user_agent\` text,
          \`first_seen\` integer NOT NULL,
          \`last_seen\` integer NOT NULL,
          \`revoked_at\` integer
        );
      `,
    `CREATE UNIQUE INDEX \`device_client_key_idx\` ON \`device_client\` (\`key\`);`,
    `CREATE UNIQUE INDEX \`device_client_token_hash_idx\` ON \`device_client\` (\`token_hash\`);`,
    `CREATE UNIQUE INDEX \`device_legacy_token_hash_idx\` ON \`device_legacy_token\` (\`token_hash\`);`,
  ],
}

export default migration
