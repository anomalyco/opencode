import { sqliteTable, text, uniqueIndex } from "drizzle-orm/sqlite-core"
import { Timestamps } from "../database/schema.sql.js"
import type { ProjectSchema } from "../project/schema.js"
import { ProjectTable } from "../project/sql.js"

/** @deprecated Unused since the env_secrets experiment was removed; retained for downgrade compatibility. */
export const EnvSecretTable = sqliteTable(
  "env_secret",
  {
    id: text().primaryKey(),
    name: text().notNull(),
    scope: text().notNull(),
    scope_key: text().notNull(),
    project_id: text()
      .$type<ProjectSchema.ID>()
      .references(() => ProjectTable.id, { onDelete: "cascade" }),
    value: text().notNull(),
    ...Timestamps,
  },
  (table) => [uniqueIndex("env_secret_scope_key_name_idx").on(table.scope_key, table.name)],
)
