import { integer, sqliteTable, text, uniqueIndex } from "drizzle-orm/sqlite-core"

export const DeviceClientTable = sqliteTable(
  "device_client",
  {
    id: text().primaryKey(),
    name: text(),
    /** Stored client role (`"client"` for new rows; legacy `"desktop"` rows are read as `"client"`). */
    role: text().notNull(),
    platform: text(),
    /** Base64url-encoded 32-byte Ed25519 public key for P2P devices. Null for token-only clients. */
    key: text(),
    /** Lowercase hex SHA-256 hash of the client's `ocdev_*` bearer token. Null for P2P-only clients. */
    token_hash: text(),
    /** Linked worker machine ID (`MachineTable.id`) when this client device also acts as a worker. */
    worker_id: text(),
    /** Base64url-encoded 32-byte Ed25519 public key for the linked worker. Null when worker mode is off. */
    worker_key: text(),
    time_created: integer().notNull(),
    time_last_seen: integer().notNull(),
  },
  (table) => [
    uniqueIndex("device_client_key_idx").on(table.key),
    uniqueIndex("device_client_token_hash_idx").on(table.token_hash),
    uniqueIndex("device_client_worker_id_idx").on(table.worker_id),
    uniqueIndex("device_client_worker_key_idx").on(table.worker_key),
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

