import { sql } from "drizzle-orm"
import { index, integer, sqliteTable, text } from "drizzle-orm/sqlite-core"
import type { Schema } from "effect"
import type { Automation } from "@opencode/schema/automation"
import type { Agent } from "@opencode/schema/agent"
import type { ProjectID } from "@opencode/schema/project-id"
import { Timestamps } from "../database/schema.sql.js"
import type { SessionMessage } from "../session/message.js"
import type { SessionSchema } from "../session/schema.js"

/** On-disk JSON shape for `automation.trigger`, kept stable so older binaries can still read rows on downgrade. */
export type StoredTrigger =
  | { readonly type: "at"; readonly at: string; readonly tz?: string }
  | { readonly type: "every"; readonly every: string; readonly tz?: string }
  | { readonly type: "cron"; readonly cron: string; readonly tz?: string }
  | {
      readonly type: "event"
      readonly server: string
      readonly event: string
      readonly args?: Readonly<Record<string, Schema.Json>>
    }

/** On-disk JSON shape for a prompt target, kept stable so older binaries can still read rows on downgrade. */
export type StoredTarget =
  | { readonly session: SessionSchema.ID; readonly subagent?: never; readonly model?: never }
  | { readonly subagent: Agent.ID; readonly session?: never; readonly model?: string }

/** On-disk JSON shape for `automation.action`, kept stable so older binaries can still read rows on downgrade. */
export type StoredAction =
  | { readonly type: "prompt"; readonly prompt: string; readonly to: StoredTarget }
  | { readonly type: "code"; readonly code: string; readonly args?: Schema.Json }
  | { readonly type: "shell"; readonly command: string }

export const AutomationTable = sqliteTable(
  "automation",
  {
    id: text().$type<Automation.ID>().primaryKey(),
    project_id: text().$type<ProjectID>().notNull(),
    /** The Session that created it. No foreign key: deleting that Session keeps the automation. */
    session_id: text().$type<SessionSchema.ID>(),
    /** Where it runs, recorded at creation. */
    directory: text().notNull(),
    name: text().notNull(),
    trigger: text({ mode: "json" }).$type<StoredTrigger>().notNull(),
    tz: text().notNull(),
    action: text({ mode: "json" }).$type<StoredAction>().notNull(),
    status: text().$type<Automation.Status>().notNull().default("active"),
    next_due_at: integer(),
    expires_at: integer(),
    run_count: integer().notNull().default(0),
    failures: integer().notNull().default(0),
    last_run_at: integer(),
    last_message_id: text().$type<SessionMessage.ID>(),
    last_outcome: text().$type<Automation.Outcome>(),
    last_outcome_at: integer(),
    last_output: text(),
    last_delivery_session_id: text().$type<SessionSchema.ID>(),
    /** The run time limit as a duration string. Null means no limit. */
    timeout: text(),
    /** The loop leaves a due row alone until then, e.g. while its location has automations turned off. */
    retry_at: integer(),
    /** Code action state persisted across runs. */
    state: text({ mode: "json" }).$type<Schema.Json>(),
    /** The authorizing agent and resume point. No cursor before the first open; null means no replay. */
    event_position: text({ mode: "json" }).$type<{
      agent: Agent.ID
      cursor?: string | null
    }>(),
    ...Timestamps,
  },
  (table) => [
    index("automation_project_idx").on(table.project_id),
    index("automation_session_idx").on(table.session_id),
    // Active watches have no due time; both they and timers belong in the scheduler's index.
    index("automation_active_idx")
      .on(table.next_due_at)
      .where(sql`${table.status} = 'active'`),
  ],
)
