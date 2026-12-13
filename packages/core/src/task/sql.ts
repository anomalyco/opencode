import { index, sqliteTable, text } from "drizzle-orm/sqlite-core"
import type { ProjectID } from "@opencode/schema/project-id"
import type { SessionSchema } from "../session/schema.js"
import { Timestamps } from "../database/schema.sql.js"

export const TaskStatuses = ["pending", "in_progress", "completed", "cancelled"] as const
export type Status = (typeof TaskStatuses)[number]

/** The shared per-project task ledger. */
export const TaskTable = sqliteTable(
  "task",
  {
    id: text().primaryKey(),
    project_id: text().$type<ProjectID>().notNull(),
    /** The Session that created the task. No foreign key: deleting that Session keeps the task. */
    session_id: text().$type<SessionSchema.ID>(),
    subject: text().notNull(),
    description: text(),
    status: text().$type<Status>().notNull().default("pending"),
    /** The Session currently working the task, once one has claimed it. */
    owner: text().$type<SessionSchema.ID>(),
    ...Timestamps,
  },
  (table) => [index("task_project_idx").on(table.project_id)],
)