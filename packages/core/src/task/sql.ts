import { index, primaryKey, sqliteTable, text } from "drizzle-orm/sqlite-core"
import type { ProjectID } from "@opencode/schema/project-id"
import { Schema } from "effect"
import type { SessionSchema } from "../session/schema.js"
import { Timestamps } from "../database/schema.sql.js"

export const TaskStatuses = ["pending", "in_progress", "completed"] as const
export type Status = (typeof TaskStatuses)[number]

/** The status values task.update accepts: the stored three plus the write-only "deleted" removal. */
export const UpdateStatuses = [...TaskStatuses, "deleted"] as const
export type UpdateStatus = (typeof UpdateStatuses)[number]

/** Arbitrary metadata on a task: keys are open, values must be JSON-serializable. */
export const TaskMetadata = Schema.Record(Schema.String, Schema.Json)
export type TaskMetadata = typeof TaskMetadata.Type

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
    /** Present-continuous form shown while the task is in_progress (e.g. "Running tests"). */
    active_form: text(),
    /** Arbitrary JSON metadata; a null value on update deletes the key. */
    metadata: text({ mode: "json" }).$type<TaskMetadata>(),
    ...Timestamps,
  },
  (table) => [index("task_project_idx").on(table.project_id)],
)

/**
 * Directed dependency edges: `blocked_id` cannot start until `blocking_id` completes. One row per
 * edge; both read directions (blockedBy/blocks) derive from it, filtered to open endpoints.
 */
export const TaskDependencyTable = sqliteTable(
  "task_dependency",
  {
    blocked_id: text().notNull(),
    blocking_id: text().notNull(),
  },
  (table) => [
    primaryKey({ columns: [table.blocked_id, table.blocking_id] }),
    index("task_dependency_blocking_idx").on(table.blocking_id),
  ],
)