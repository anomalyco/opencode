import { blob, sqliteTable, text, integer, index, primaryKey, real, uniqueIndex } from "drizzle-orm/sqlite-core"
import { sql } from "drizzle-orm"
import { directoryColumn, pathColumn } from "../database/path.js"
import { ProjectTable } from "../project/sql.js"
import { BlobV2Table } from "../blob-store/sql.js"
import type { BlobStore } from "@opencode/schema/blob-store"
import type { SessionMessage } from "./message.js"
import type { SessionInbox } from "./inbox.js"
import type { Agent } from "@opencode/schema/agent"
import type { FileDiff } from "@opencode/schema/file-diff"
import type { Permission } from "@opencode/schema/permission"
import type { Project } from "@opencode/schema/project"
import type { SessionSchema } from "./schema.js"
import type { SessionStored } from "./stored.js"
import type { Workspace } from "@opencode/schema/workspace"
import { Timestamps } from "../database/schema.sql.js"
import type { Instruction } from "@opencode/schema/instruction"
import type { Session } from "@opencode/schema/session"
import type { CompactionPayload, MovePayload, SyntheticPayload } from "@opencode/schema/session-inbox"
import type { RevertV1 } from "@opencode/schema/session-revert"
import type { SessionAsset } from "@opencode/schema/session-asset"
import type { ToolDefinitionInput } from "@opencode/ai/effect"
import type { Schema } from "effect"

type DistributiveOmit<T, K extends PropertyKey> = T extends unknown ? Omit<T, K> : never
type SessionMessageData = DistributiveOmit<
  Exclude<(typeof SessionMessage.Info)["Encoded"], { readonly type: "user" }> | (typeof SessionStored.User)["Encoded"],
  "type" | "id"
>
export type SessionPartData = SessionMessage.AssistantContentEncoded

// SessionSearchIndex creates runtime session_search* triggers and the
// session_search_source view outside migrations on session_v2, session_message,
// and session_part. Any migration that rebuilds or renames these tables, or
// drops/renames an indexed column, must drop all session_search* triggers and
// views first (otherwise Linux/Windows fail with legacy_alter_table = OFF, and
// macOS silently orphans the remaining triggers with legacy_alter_table = ON).
// SessionSearchIndex.ensure detects the missing objects and recreates/rebuilds
// the index on next startup.
export const SessionTable = sqliteTable(
  "session_v2",
  {
    id: text().$type<SessionSchema.ID>().primaryKey(),
    project_id: text()
      .$type<Project.ID>()
      .notNull()
      .references(() => ProjectTable.id, { onDelete: "cascade" }),
    workspace_id: text().$type<Workspace.ID>(),
    parent_id: text().$type<SessionSchema.ID>(),
    fork_session_id: text().$type<SessionSchema.ID>(),
    fork_boundary: text({ mode: "json" }).$type<Session.ForkBoundary>(),
    /** Root session ID used for provider prompt-cache routing across nested forks and subagents. */
    cache_root_id: text().$type<SessionSchema.ID>(),
    /** Owning session when this fork is attached (hidden from default lists/search; moves and deletes with its owner). */
    attached_to_session_id: text().$type<SessionSchema.ID>(),
    /** Feature/plugin identifier for an attached fork (for example, "btw"). */
    attached_source: text(),
    /** First message sequence belonging to this fork rather than its inherited prefix. */
    own_start_seq: integer(),
    slug: text().notNull(),
    directory: directoryColumn().notNull(),
    path: pathColumn(),
    title: text(),
    version: text().notNull(),
    share_url: text(),
    summary_additions: integer(),
    summary_deletions: integer(),
    summary_files: integer(),
    summary_diffs: text({ mode: "json" }).$type<FileDiff.LegacyInfo[]>(),
    metadata: text({ mode: "json" }).$type<Session.Metadata>(),
    cost: real().notNull().default(0),
    tokens_input: integer().notNull().default(0),
    tokens_output: integer().notNull().default(0),
    tokens_reasoning: integer().notNull().default(0),
    tokens_cache_read: integer().notNull().default(0),
    tokens_cache_write: integer().notNull().default(0),
    revert: text({ mode: "json" }).$type<Session.Revert | RevertV1>(),
    permission: text({ mode: "json" }).$type<Permission.Ruleset>(),
    agent: text().$type<Agent.ID>(),
    model: text({ mode: "json" }).$type<{
      id: string
      providerID: string
      variant?: string
    }>(),
    ...Timestamps,
    time_busy: integer(),
    time_idle: integer(),
    time_viewed: integer(),
    idle_outcome: text().$type<NonNullable<Session.Info["outcome"]>>(),
    time_compacting: integer(),
    time_archived: integer(),
    /** The execution claim timestamp (historical column name; see SessionStore.claim). */
    time_suspended: integer(),
    resume_attempts: integer().notNull().default(0),
    /** Work recorded for the Session that no drain has taken yet (see SessionDoorbell). */
    doorbell: integer({ mode: "boolean" }).notNull().default(false),
  },
  (table) => [
    index("session_v2_project_idx").on(table.project_id),
    index("session_v2_workspace_idx").on(table.workspace_id),
    index("session_v2_parent_time_updated_idx").on(table.parent_id, table.time_updated),
    index("session_v2_fork_session_idx")
      .on(table.fork_session_id)
      .where(sql`${table.fork_session_id} is not null`),
    index("session_v2_attached_to_idx")
      .on(table.attached_to_session_id)
      .where(sql`${table.attached_to_session_id} is not null`),
    index("session_v2_time_suspended_idx")
      .on(table.time_suspended)
      .where(sql`${table.time_suspended} is not null`),
    index("session_v2_doorbell_idx")
      .on(table.id)
      .where(sql`${table.doorbell} = 1`),
  ],
)

/**
 * Physical prefix inherited by a reference-backed fork, separate from logical `session_v2.fork_session_id`
 * (which is also set on copied forks and flat imports whose parent may not exist).
 * `SessionLineage.ensureGuard` installs `session_history_base_message_guard` on `session_message` when the first
 * row is written; any migration rebuilding `session_message` must drop that trigger first.
 */
export const SessionHistoryBaseTable = sqliteTable(
  "session_history_base",
  {
    session_id: text()
      .$type<SessionSchema.ID>()
      .primaryKey()
      .references(() => SessionTable.id, { onDelete: "cascade" }),
    base_session_id: text()
      .$type<SessionSchema.ID>()
      .notNull()
      .references(() => SessionTable.id, { onDelete: "restrict" }),
    /** Inclusive highest sequence inherited from `base_session_id` (and its own ancestors). */
    base_seq: integer().notNull(),
    /** Message IDs at or below `base_seq` that were still unsettled when the fork was taken. */
    excluded_ids: text({ mode: "json" }).notNull().$type<ReadonlyArray<SessionMessage.ID>>(),
  },
  (table) => [index("session_history_base_base_session_idx").on(table.base_session_id, table.base_seq)],
)

export const SessionMessageTable = sqliteTable(
  "session_message",
  {
    id: text().$type<SessionMessage.ID>().primaryKey(),
    session_id: text()
      .$type<SessionSchema.ID>()
      .notNull()
      .references(() => SessionTable.id, { onDelete: "cascade" }),
    type: text().$type<SessionMessage.Type>().notNull(),
    seq: integer().notNull(),
    ...Timestamps,
    data: text({ mode: "json" }).notNull().$type<SessionMessageData>(),
  },
  (table) => [
    uniqueIndex("session_message_session_seq_idx").on(table.session_id, table.seq),
    index("session_message_session_type_seq_idx").on(table.session_id, table.type, table.seq),
    index("session_message_session_time_created_id_idx").on(table.session_id, table.time_created, table.id),
    index("session_message_time_created_idx").on(table.time_created),
  ],
)

export const SessionPartTable = sqliteTable(
  "session_part",
  {
    message_id: text()
      .$type<SessionMessage.ID>()
      .notNull()
      .references(() => SessionMessageTable.id, { onDelete: "cascade" }),
    session_id: text()
      .$type<SessionSchema.ID>()
      .notNull()
      .references(() => SessionTable.id, { onDelete: "cascade" }),
    ordinal: integer().notNull(),
    type: text().$type<SessionMessage.AssistantContent["type"]>().notNull(),
    call_id: text(),
    ...Timestamps,
    data: text({ mode: "json" }).notNull().$type<SessionPartData>(),
  },
  (table) => [
    primaryKey({ columns: [table.message_id, table.ordinal] }),
    index("session_part_session_message_idx").on(table.session_id, table.message_id, table.ordinal),
  ],
)

export const SessionInboxTable = sqliteTable(
  "session_inbox",
  {
    id: text().$type<SessionMessage.ID>().primaryKey(),
    session_id: text()
      .$type<SessionSchema.ID>()
      .notNull()
      .references(() => SessionTable.id, { onDelete: "cascade" }),
    type: text().$type<SessionInbox.Info["type"]>().notNull(),
    payload: text({ mode: "json" })
      .$type<SessionStored.UserPayload | SyntheticPayload | CompactionPayload | MovePayload>()
      .notNull(),
    delivery: text().$type<SessionInbox.Delivery>().notNull(),
    // Deprecated: unused, retained for downgrade compatibility.
    wake_on_restart: integer({ mode: "boolean" }).notNull().default(false),
    enqueued_seq: integer().notNull(),
    time_created: integer()
      .notNull()
      .$default(() => Date.now()),
  },
  (table) => [
    index("session_inbox_session_delivery_seq_idx").on(table.session_id, table.delivery, table.enqueued_seq),
    uniqueIndex("session_inbox_session_enqueued_seq_idx").on(table.session_id, table.enqueued_seq),
  ],
)

export const InstructionEntryTable = sqliteTable(
  "instruction_entry",
  {
    session_id: text()
      .$type<SessionSchema.ID>()
      .notNull()
      .references(() => SessionTable.id, { onDelete: "cascade" }),
    key: text().notNull(),
    value: text({ mode: "json" }).$type<Schema.Json>(),
    removed: integer({ mode: "boolean" }).notNull().default(false),
    ...Timestamps,
  },
  (table) => [primaryKey({ columns: [table.session_id, table.key] })],
)

export const InstructionBlobTable = sqliteTable("instruction_blob", {
  hash: text().$type<Instruction.Hash>().primaryKey(),
  value: text({ mode: "json" }).$type<Schema.Json>(),
})

export const InstructionStateTable = sqliteTable("instruction_state", {
  session_id: text()
    .$type<SessionSchema.ID>()
    .primaryKey()
    .references(() => SessionTable.id, { onDelete: "cascade" }),
  epoch_start: integer().notNull(),
  through_seq: integer().notNull(),
  initial_values: text({ mode: "json" }).notNull().$type<Instruction.Values>(),
  current_values: text({ mode: "json" }).notNull().$type<Instruction.Values>(),
})

export type ToolStateEntry = readonly [name: string, hash: string]
export interface ToolStateChange {
  readonly after: number
  readonly add: ReadonlyArray<ToolStateEntry>
  readonly remove: ReadonlyArray<string>
}

export const ToolBlobTable = sqliteTable("tool_blob", {
  hash: text().primaryKey(),
  value: text({ mode: "json" }).notNull().$type<ToolDefinitionInput>(),
})

export const ToolStateTable = sqliteTable("tool_state", {
  session_id: text()
    .$type<SessionSchema.ID>()
    .primaryKey()
    .references(() => SessionTable.id, { onDelete: "cascade" }),
  model: text().notNull(),
  epoch_start: integer().notNull(),
  baseline: text({ mode: "json" }).notNull().$type<ReadonlyArray<ToolStateEntry>>(),
  changes: text({ mode: "json" }).notNull().$type<ReadonlyArray<ToolStateChange>>(),
})

/**
 * The session media store before `blob_v2`. Kept so older builds still run cleanly and pre-blob-store dev rows stay
 * readable and releasable through `SessionBlob`'s fallback without migrating them at startup.
 */
export const LegacyBlobTable = sqliteTable("blob", {
  hash: text().primaryKey(),
  mime: text().notNull(),
  bytes: integer().notNull(),
  width: integer(),
  height: integer(),
  data: blob({ mode: "buffer" }).notNull(),
  time_created: integer()
    .notNull()
    .$default(() => Date.now()),
})

/** See {@link LegacyBlobTable}. */
export const LegacyBlobRefTable = sqliteTable(
  "blob_ref",
  {
    session_id: text()
      .$type<SessionSchema.ID>()
      .notNull()
      .references(() => SessionTable.id, { onDelete: "cascade" }),
    message_id: text().$type<SessionMessage.ID>().notNull(),
    hash: text()
      .notNull()
      .references(() => LegacyBlobTable.hash, { onDelete: "cascade" }),
    seq: integer().notNull(),
  },
  (table) => [
    primaryKey({ columns: [table.session_id, table.message_id, table.hash] }),
    index("blob_ref_hash_idx").on(table.hash),
    index("blob_ref_session_seq_idx").on(table.session_id, table.seq),
  ],
)

/**
 * Which message or pending inbox row uses which blob, so a blob a session's media no longer needs can go. A paste's
 * message keeps a `media:<hash>` ref; this links it to the session's `blob_v2` row with those bytes.
 */
export const BlobRefTable = sqliteTable(
  "blob_ref_v2",
  {
    session_id: text()
      .$type<SessionSchema.ID>()
      .notNull()
      .references(() => SessionTable.id, { onDelete: "cascade" }),
    message_id: text().$type<SessionMessage.ID>().notNull(),
    blob_id: text()
      .$type<BlobStore.ID>()
      .notNull()
      .references(() => BlobV2Table.id, { onDelete: "cascade" }),
    seq: integer().notNull(),
  },
  (table) => [
    primaryKey({ columns: [table.session_id, table.message_id, table.blob_id] }),
    index("blob_ref_v2_blob_idx").on(table.blob_id),
    index("blob_ref_v2_session_seq_idx").on(table.session_id, table.seq),
  ],
)

/**
 * The session asset index: one row per appearance of an image, video, audio file or document in a session's transcript, written
 * by `SessionAsset` after the messages are projected. `key` is shared by every appearance of one file, and `time_created`
 * is its message's. `message_id`
 * has no foreign key: a committed revert removes the rows of the messages it deleted itself, so it can report them.
 */
export const SessionAssetTable = sqliteTable(
  "session_asset",
  {
    id: text().primaryKey(),
    session_id: text()
      .$type<SessionSchema.ID>()
      .notNull()
      .references(() => SessionTable.id, { onDelete: "cascade" }),
    message_id: text().$type<SessionMessage.ID>().notNull(),
    seq: integer().notNull(),
    position: integer().notNull(),
    call_id: text(),
    source: text().$type<SessionAsset.Source>().notNull(),
    type: text().$type<SessionAsset.Type>().notNull(),
    mime: text().notNull(),
    name: text(),
    key: text().notNull(),
    blob_id: text()
      .$type<BlobStore.ID>()
      .references(() => BlobV2Table.id, { onDelete: "set null" }),
    path: text(),
    environment_id: text(),
    bytes: integer(),
    width: integer(),
    height: integer(),
    duration_ms: integer(),
    text: text(),
    ...Timestamps,
  },
  (table) => [
    index("session_asset_session_seq_idx").on(table.session_id, table.seq, table.position),
    index("session_asset_session_key_idx").on(table.session_id, table.key),
    index("session_asset_blob_idx").on(table.blob_id),
  ],
)
