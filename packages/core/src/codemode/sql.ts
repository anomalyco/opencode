import { blob, index, integer, primaryKey, sqliteTable, text } from "drizzle-orm/sqlite-core"
import type { SessionSchema } from "../session/schema.js"
import { SessionTable } from "../session/sql.js"

/**
 * Latest persisted idle Code Mode REPL root snapshot per session.
 * Unloaded top-level bindings live in `codemode_repl_blob` and are referenced via `codemode_repl_blob_ref`.
 */
export interface CodeModeReplMetadata {
  readonly mode?: string
  readonly build?: string
}

export const CodeModeReplSessionTable = sqliteTable(
  "codemode_repl_session",
  {
    session_id: text()
      .$type<SessionSchema.ID>()
      .primaryKey()
      .references(() => SessionTable.id, { onDelete: "cascade" }),
    visible_seq: integer().notNull(),
    root_blob: blob({ mode: "buffer" }).notNull(),
    bytes: integer().notNull(),
    metadata: text({ mode: "json" }).$type<CodeModeReplMetadata>(),
    time_updated: integer().notNull(),
  },
  (table) => [index("codemode_repl_session_time_updated_idx").on(table.time_updated)],
)

/** Content-addressed compressed blobs written by the REPL `SessionStore` (SHA-256 hex key of uncompressed bytes). */
export const CodeModeReplBlobTable = sqliteTable("codemode_repl_blob", {
  hash: text().primaryKey(),
  bytes: integer().notNull(),
  data: blob({ mode: "buffer" }).notNull(),
})

/** Reference links between a session's saved REPL snapshot and its unloaded blobs (shared zero-copy across forks). */
export const CodeModeReplBlobRefTable = sqliteTable(
  "codemode_repl_blob_ref",
  {
    session_id: text()
      .$type<SessionSchema.ID>()
      .notNull()
      .references(() => SessionTable.id, { onDelete: "cascade" }),
    hash: text().notNull(),
  },
  (table) => [
    primaryKey({ columns: [table.session_id, table.hash] }),
    index("codemode_repl_blob_ref_hash_idx").on(table.hash),
  ],
)
