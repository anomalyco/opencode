import { integer, sqliteTable, text, uniqueIndex } from "drizzle-orm/sqlite-core"
import { Timestamps } from "../database/schema.sql.js"
import type { Credential } from "../credential.js"
import type { ProjectSchema } from "../project/schema.js"
import { ProjectTable } from "../project/sql.js"

export const CredentialTable = sqliteTable("credential", {
  id: text().$type<Credential.ID>().primaryKey(),
  integration_id: text().$type<Credential.Info["integrationID"]>(),
  label: text().notNull(),
  value: text({ mode: "json" }).$type<Credential.StoredValue>().notNull(),
  connector_id: text(),
  method_id: text(),
  active: integer({ mode: "boolean" }),
  name: text().$type<Credential.SecretName>(),
  scope: text().$type<Credential.SecretScope>(),
  scope_key: text(),
  project_id: text()
    .$type<ProjectSchema.ID>()
    .references(() => ProjectTable.id, { onDelete: "cascade" }),
  ...Timestamps,
}, (table) => [uniqueIndex("credential_secret_scope_name_idx").on(table.scope_key, table.name)])
