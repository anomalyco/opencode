import { integer, sqliteTable, text } from "drizzle-orm/sqlite-core"

export const ExecutionLeaseTable = sqliteTable("execution_lease", {
  key: text().primaryKey(),
  generation: text().notNull(),
  expires_at: integer().notNull(),
})
