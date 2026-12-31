import { integer, sqliteTable, text, uniqueIndex } from "drizzle-orm/sqlite-core"

export const DeviceClientTable = sqliteTable(
  "device_client",
  {
    id: text().primaryKey(),
    name: text(),
    /** Open string role (`"client"` | `"worker"`). */
    role: text().notNull(),
    platform: text(),
    /** Base64url-encoded 32-byte Ed25519 public key for P2P devices. Null for token-only clients. */
    key: text(),
    /** Lowercase hex SHA-256 hash of the client's `ocdev_*` bearer token. Null for P2P-only clients. */
    token_hash: text(),
    time_created: integer().notNull(),
    time_last_seen: integer().notNull(),
  },
  (table) => [
    uniqueIndex("device_client_key_idx").on(table.key),
    uniqueIndex("device_client_token_hash_idx").on(table.token_hash),
  ],
)

export const DeviceLegacyTokenTable = sqliteTable(
  "device_legacy_token",
  {
    id: text().primaryKey(),
    token_hash: text().notNull(),
    user_agent: text(),
    first_seen: integer().notNull(),
    last_seen: integer().notNull(),
    revoked_at: integer(),
  },
  (table) => [uniqueIndex("device_legacy_token_hash_idx").on(table.token_hash)],
)

/** Idempotent DDL statements ensuring device tables exist prior to Drizzle schema regeneration. */
export const DEVICE_TABLES_DDL: readonly string[] = [
  `CREATE TABLE IF NOT EXISTS \`device_client\` (
    \`id\` text PRIMARY KEY,
    \`name\` text,
    \`role\` text NOT NULL,
    \`platform\` text,
    \`key\` text,
    \`token_hash\` text,
    \`time_created\` integer NOT NULL,
    \`time_last_seen\` integer NOT NULL
  );`,
  `CREATE UNIQUE INDEX IF NOT EXISTS \`device_client_key_idx\` ON \`device_client\` (\`key\`);`,
  `CREATE UNIQUE INDEX IF NOT EXISTS \`device_client_token_hash_idx\` ON \`device_client\` (\`token_hash\`);`,
  `CREATE TABLE IF NOT EXISTS \`device_legacy_token\` (
    \`id\` text PRIMARY KEY,
    \`token_hash\` text NOT NULL,
    \`user_agent\` text,
    \`first_seen\` integer NOT NULL,
    \`last_seen\` integer NOT NULL,
    \`revoked_at\` integer
  );`,
  `CREATE UNIQUE INDEX IF NOT EXISTS \`device_legacy_token_hash_idx\` ON \`device_legacy_token\` (\`token_hash\`);`,
]