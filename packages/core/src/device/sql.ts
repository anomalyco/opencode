import { integer, sqliteTable, text, uniqueIndex } from "drizzle-orm/sqlite-core"
import type { Environment } from "../environment/index.js"

export const DeviceTable = sqliteTable(
  "device",
  {
    id: text().primaryKey(),
    name: text(),
    /** Single capability owned by this row: `"client"` (including legacy tokens) or `"worker"`. */
    capability: text().$type<"client" | "worker">().notNull(),
    /** Worker machine name (`Environment.ID`, e.g. `apollo`, `gpu`) for `gpu:/path` and `tools.machine`. Set only on `worker` rows. */
    worker_name: text().$type<Environment.ID>(),
    /** Platform string (e.g. `linux/x64`, `ios`) or legacy token `user_agent`. */
    platform: text(),
    /** Base64url-encoded 32-byte Ed25519 public key for a P2P client or worker (`opencode-link/1`). Null when unpaired or HTTP-only. */
    key: text(),
    /** Lowercase hex SHA-256 hash of an `ocdev_*` bearer token or legacy session token. Set only on `client` rows. */
    token_hash: text(),
    /** True for older legacy password-derived session tokens (`old_*`). */
    legacy: integer({ mode: "boolean" }).notNull().default(false),
    /** Unix epoch milliseconds when a legacy token was revoked. */
    time_revoked: integer(),
    time_created: integer().notNull(),
    time_last_seen: integer(),
  },
  (table) => [
    uniqueIndex("device_worker_name_idx").on(table.worker_name),
    uniqueIndex("device_key_idx").on(table.key),
    uniqueIndex("device_token_hash_idx").on(table.token_hash),
  ],
)
