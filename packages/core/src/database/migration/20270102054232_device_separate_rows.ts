import type { DatabaseMigration } from "../migration.js"

const migration: DatabaseMigration.Migration = {
  id: "20270102054232_device_separate_rows",
  statements: [
    `
        CREATE TABLE \`__new_device\` (
          \`id\` text PRIMARY KEY,
          \`name\` text,
          \`capability\` text NOT NULL,
          \`worker_name\` text,
          \`platform\` text,
          \`key\` text,
          \`token_hash\` text,
          \`legacy\` integer DEFAULT false NOT NULL,
          \`time_revoked\` integer,
          \`time_created\` integer NOT NULL,
          \`time_last_seen\` integer
        );
      `,
    `
        INSERT INTO \`__new_device\` (
          \`id\`,
          \`name\`,
          \`capability\`,
          \`worker_name\`,
          \`platform\`,
          \`key\`,
          \`token_hash\`,
          \`legacy\`,
          \`time_revoked\`,
          \`time_created\`,
          \`time_last_seen\`
        )
        SELECT
          \`id\`,
          \`name\`,
          'client',
          NULL,
          \`platform\`,
          \`client_key\`,
          \`token_hash\`,
          \`legacy\`,
          \`time_revoked\`,
          \`time_created\`,
          \`time_last_seen\`
        FROM \`device\`
        WHERE \`legacy\` = 1 OR \`client_key\` IS NOT NULL OR \`token_hash\` IS NOT NULL;
      `,
    `
        INSERT INTO \`__new_device\` (
          \`id\`,
          \`name\`,
          \`capability\`,
          \`worker_name\`,
          \`platform\`,
          \`key\`,
          \`token_hash\`,
          \`legacy\`,
          \`time_revoked\`,
          \`time_created\`,
          \`time_last_seen\`
        )
        SELECT
          'dev_' || lower(hex(randomblob(12))),
          \`worker_name\`,
          'worker',
          \`worker_name\`,
          \`platform\`,
          \`worker_key\`,
          NULL,
          0,
          NULL,
          \`time_created\`,
          \`time_last_seen\`
        FROM \`device\`
        WHERE \`legacy\` = 0
          AND (\`client_key\` IS NOT NULL OR \`token_hash\` IS NOT NULL)
          AND (\`worker_name\` IS NOT NULL OR \`worker_key\` IS NOT NULL);
      `,
    `
        INSERT INTO \`__new_device\` (
          \`id\`,
          \`name\`,
          \`capability\`,
          \`worker_name\`,
          \`platform\`,
          \`key\`,
          \`token_hash\`,
          \`legacy\`,
          \`time_revoked\`,
          \`time_created\`,
          \`time_last_seen\`
        )
        SELECT
          \`id\`,
          \`name\`,
          'worker',
          \`worker_name\`,
          \`platform\`,
          \`worker_key\`,
          NULL,
          0,
          \`time_revoked\`,
          \`time_created\`,
          \`time_last_seen\`
        FROM \`device\`
        WHERE \`legacy\` = 0
          AND \`client_key\` IS NULL
          AND \`token_hash\` IS NULL;
      `,
    `DROP TABLE \`device\`;`,
    `ALTER TABLE \`__new_device\` RENAME TO \`device\`;`,
    `CREATE UNIQUE INDEX \`device_worker_name_idx\` ON \`device\` (\`worker_name\`);`,
    `CREATE UNIQUE INDEX \`device_key_idx\` ON \`device\` (\`key\`);`,
    `CREATE UNIQUE INDEX \`device_token_hash_idx\` ON \`device\` (\`token_hash\`);`,
  ],
}

export default migration
