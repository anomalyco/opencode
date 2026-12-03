import { sqliteTable, text, uniqueIndex } from "drizzle-orm/sqlite-core"
import type { EnvSecret } from "@opencode/schema/env-secret"
import { Timestamps } from "../database/schema.sql.js"
import type { ProjectSchema } from "../project/schema.js"
import { ProjectTable } from "../project/sql.js"

export const EnvSecretTable = sqliteTable(
  "env_secret",
  {
    id: text().$type<EnvSecret.ID>().primaryKey(),
    name: text().$type<EnvSecret.Name>().notNull(),
    scope: text().$type<EnvSecret.Scope>().notNull(),
    scope_key: text().notNull(),
    project_id: text()
      .$type<ProjectSchema.ID>()
      .references(() => ProjectTable.id, { onDelete: "cascade" }),
    value: text().notNull(),
    ...Timestamps,
  },
  (table) => [uniqueIndex("env_secret_scope_key_name_idx").on(table.scope_key, table.name)],
)