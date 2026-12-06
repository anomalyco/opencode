import { DateTime, Schema } from "effect"
import type { Model } from "@opencode/schema/model"
import type { Provider } from "@opencode/schema/provider"
import type { AbsolutePath, RelativePath } from "../schema.js"
import { SessionCwdStore } from "./cwd-store.js"
import type { SessionSchema } from "./schema.js"
import { SessionTable } from "./sql.js"
import { PersistedRevert } from "@opencode/schema/session-revert"
import type { Money } from "@opencode/schema/money"

const decodeRevert = Schema.decodeUnknownSync(PersistedRevert)

export const sessionInfoColumns = {
  id: SessionTable.id,
  project_id: SessionTable.project_id,
  workspace_id: SessionTable.workspace_id,
  parent_id: SessionTable.parent_id,
  fork_session_id: SessionTable.fork_session_id,
  fork_boundary: SessionTable.fork_boundary,
  directory: SessionTable.directory,
  path: SessionTable.path,
  title: SessionTable.title,
  metadata: SessionTable.metadata,
  cost: SessionTable.cost,
  tokens_input: SessionTable.tokens_input,
  tokens_output: SessionTable.tokens_output,
  tokens_reasoning: SessionTable.tokens_reasoning,
  tokens_cache_read: SessionTable.tokens_cache_read,
  tokens_cache_write: SessionTable.tokens_cache_write,
  revert: SessionTable.revert,
  permission: SessionTable.permission,
  agent: SessionTable.agent,
  model: SessionTable.model,
  time_created: SessionTable.time_created,
  time_updated: SessionTable.time_updated,
  time_busy: SessionTable.time_busy,
  time_idle: SessionTable.time_idle,
  time_viewed: SessionTable.time_viewed,
  idle_outcome: SessionTable.idle_outcome,
  time_archived: SessionTable.time_archived,
} as const

export type SessionInfoRow = Pick<typeof SessionTable.$inferSelect, keyof typeof sessionInfoColumns>

// Rows come from validated projection writes; constructing the plain object directly avoids
// re-validating every nested field and brand on every SessionStore.get / list call.
export function fromRow(row: SessionInfoRow): SessionSchema.Info {
  return {
    id: row.id,
    projectID: row.project_id,
    title: row.title ?? undefined,
    parentID: row.parent_id ?? undefined,
    fork:
      row.fork_session_id && row.fork_boundary
        ? {
            sessionID: row.fork_session_id,
            boundary: row.fork_boundary,
          }
        : undefined,
    agent: row.agent ?? undefined,
    model: row.model
      ? {
          id: row.model.id as Model.ID,
          providerID: row.model.providerID as Provider.ID,
          variant: (row.model.variant ?? "default") as Model.VariantID,
        }
      : undefined,
    cost: row.cost as Money.USD,
    tokens: {
      input: row.tokens_input,
      output: row.tokens_output,
      reasoning: row.tokens_reasoning,
      cache: {
        read: row.tokens_cache_read,
        write: row.tokens_cache_write,
      },
    },
    location: {
      directory: row.directory as AbsolutePath,
      workspaceID: row.workspace_id ?? undefined,
    },
    subpath: row.path ? (row.path as RelativePath) : undefined,
    metadata: SessionCwdStore.readStored(row.metadata).metadata,
    permissions: row.permission ?? undefined,
    revert: row.revert ? decodeRevert(row.revert) : undefined,
    outcome: row.idle_outcome ?? undefined,
    time: {
      created: DateTime.makeUnsafe(row.time_created),
      updated: DateTime.makeUnsafe(row.time_updated),
      busy: row.time_busy === null ? undefined : DateTime.makeUnsafe(row.time_busy),
      idle: row.time_idle === null ? undefined : DateTime.makeUnsafe(row.time_idle),
      viewed: row.time_viewed === null ? undefined : DateTime.makeUnsafe(row.time_viewed),
      archived: row.time_archived === null ? undefined : DateTime.makeUnsafe(row.time_archived),
    },
  }
}
