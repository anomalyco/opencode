import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20270102042713_device_table",
  statements: [
    `
        CREATE TABLE \`device\` (
          \`id\` text PRIMARY KEY,
          \`name\` text,
          \`worker_name\` text,
          \`platform\` text,
          \`client_key\` text,
          \`worker_key\` text,
          \`token_hash\` text,
          \`legacy\` integer DEFAULT false NOT NULL,
          \`time_revoked\` integer,
          \`time_created\` integer NOT NULL,
          \`time_last_seen\` integer
        );
      `,
    `
        INSERT INTO \`device\` (
          \`id\`,
          \`name\`,
          \`worker_name\`,
          \`platform\`,
          \`client_key\`,
          \`worker_key\`,
          \`token_hash\`,
          \`legacy\`,
          \`time_revoked\`,
          \`time_created\`,
          \`time_last_seen\`
        )
        SELECT
          dc.\`id\`,
          dc.\`name\`,
          dc.\`worker_id\`,
          dc.\`platform\`,
          dc.\`key\`,
          COALESCE(m.\`key\`, dc.\`worker_key\`),
          dc.\`token_hash\`,
          0,
          NULL,
          dc.\`time_created\`,
          dc.\`time_last_seen\`
        FROM \`device_client\` dc
        LEFT JOIN \`machine\` m ON m.\`id\` = dc.\`worker_id\`;
      `,
    `
        INSERT INTO \`device\` (
          \`id\`,
          \`name\`,
          \`worker_name\`,
          \`platform\`,
          \`client_key\`,
          \`worker_key\`,
          \`token_hash\`,
          \`legacy\`,
          \`time_revoked\`,
          \`time_created\`,
          \`time_last_seen\`
        )
        SELECT
          'dev_' || lower(hex(randomblob(12))),
          NULL,
          m.\`id\`,
          NULL,
          NULL,
          m.\`key\`,
          NULL,
          0,
          NULL,
          m.\`time_created\`,
          NULL
        FROM \`machine\` m
        WHERE NOT EXISTS (
          SELECT 1 FROM \`device_client\` dc WHERE dc.\`worker_id\` = m.\`id\`
        );
      `,
    `
        INSERT INTO \`device\` (
          \`id\`,
          \`name\`,
          \`worker_name\`,
          \`platform\`,
          \`client_key\`,
          \`worker_key\`,
          \`token_hash\`,
          \`legacy\`,
          \`time_revoked\`,
          \`time_created\`,
          \`time_last_seen\`
        )
        SELECT
          \`id\`,
          NULL,
          NULL,
          \`user_agent\`,
          NULL,
          NULL,
          \`token_hash\`,
          1,
          \`revoked_at\`,
          \`first_seen\`,
          \`last_seen\`
        FROM \`device_legacy_token\`;
      `,
    `DROP TABLE \`device_client\`;`,
    `DROP TABLE \`device_legacy_token\`;`,
    // Keep `machine` so downgrading to v2.7.0 (which reads it on startup) still boots; drop with IF EXISTS later.
    `CREATE UNIQUE INDEX \`device_worker_name_idx\` ON \`device\` (\`worker_name\`);`,
    `CREATE UNIQUE INDEX \`device_client_key_idx\` ON \`device\` (\`client_key\`);`,
    `CREATE UNIQUE INDEX \`device_worker_key_idx\` ON \`device\` (\`worker_key\`);`,
    `CREATE UNIQUE INDEX \`device_token_hash_idx\` ON \`device\` (\`token_hash\`);`,
  ],
}

export default migration