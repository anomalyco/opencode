export * as RevertPreview from "./session-revert-preview.js"

import { Schema } from "effect"
import { Agent } from "./agent.js"
import { FileDiff } from "./file-diff.js"
import { Model } from "./model.js"
import { Money } from "./money.js"
import { NonNegativeInt, PositiveInt, RelativePath, optional } from "./schema.js"
import { SessionMessage } from "./session-message.js"
import { Snapshot } from "./snapshot.js"
import { TokenUsage } from "./token-usage.js"

/**
 * Which filesystem state a rollback would apply. `files` restores the paths the reverted steps
 * changed; `context` leaves the working copy exactly as it is.
 */
export const Mode = Schema.Literals(["context", "files"]).annotate({ identifier: "Session.RevertPreview.Mode" })
export type Mode = typeof Mode.Type

/** Why part of the preview could not be computed, or why applying it is not fully reversible. */
export const WarningCode = Schema.Literals([
  /** At least one reverted step has no start snapshot, so its writes cannot be undone. */
  "snapshot-missing",
  /** Snapshots are unavailable for this location (not a Git project), so only context can be reverted. */
  "snapshot-unavailable",
  /** A reverted tool call reached outside the filesystem (network, shell, database) and cannot be undone. */
  "external-side-effects",
  /** A reverted step's tool call never settled, so what it did is not fully recorded. */
  "unsettled-tool-calls",
  /** The reverted range contains a context compaction; the discarded summary is not rebuilt. */
  "spans-compaction",
  /** The reverted range started subagents whose own sessions are not reverted. */
  "spans-subagents",
  /** The session is executing; the preview describes the state as of now and may go stale. */
  "session-running",
]).annotate({ identifier: "Session.RevertPreview.WarningCode" })
export type WarningCode = typeof WarningCode.Type

export interface Warning extends Schema.Schema.Type<typeof Warning> {}
export const Warning = Schema.Struct({
  code: WarningCode,
  message: Schema.String,
  /** Paths, tool names or message IDs the warning is about, for display. */
  subjects: Schema.Array(Schema.String).pipe(optional),
}).annotate({ identifier: "Session.RevertPreview.Warning" })

/** One inference step inside the reverted range. */
export interface Step extends Schema.Schema.Type<typeof Step> {}
export const Step = Schema.Struct({
  messageID: SessionMessage.ID,
  /** 1-based position of the step inside its turn. */
  ordinal: PositiveInt,
  /** 1-based position of the step's turn, counted from the first turn in the session. */
  turn: PositiveInt,
  /** How many steps that turn holds, so a client can say "step 3 of 5" without reading the transcript. */
  total: PositiveInt,
  agent: Agent.ID,
  model: Model.Ref,
  status: Schema.Literals(["completed", "failed", "running"]),
  /** Short deterministic summary derived from the step's own content, never a model request. */
  summary: Schema.String,
  /** Tool names the step called, in call order, with duplicates kept. */
  tools: Schema.Array(Schema.String),
  /** Project-relative paths the step's own snapshot recorded as changed. */
  files: Schema.Array(RelativePath),
  /** Milliseconds from the step's request to its recorded completion, when both exist. */
  duration: NonNegativeInt.pipe(optional),
  tokens: TokenUsage.Info.pipe(optional),
  cost: Money.USD.pipe(optional),
}).annotate({ identifier: "Session.RevertPreview.Step" })

/** How many messages of each kind the rollback would discard. */
export interface Messages extends Schema.Schema.Type<typeof Messages> {}
export const Messages = Schema.Struct({
  total: NonNegativeInt,
  steps: NonNegativeInt,
  user: NonNegativeInt,
  other: NonNegativeInt,
}).annotate({ identifier: "Session.RevertPreview.Messages" })

/** Tool calls the rollback would discard, split by how reversible they are. */
export interface Tools extends Schema.Schema.Type<typeof Tools> {}
export const Tools = Schema.Struct({
  total: NonNegativeInt,
  /** Calls that only wrote files inside the project, so a file rollback undoes them. */
  edits: NonNegativeInt,
  /** Shell commands; their filesystem writes roll back, anything else they did does not. */
  shell: NonNegativeInt,
  /** Calls that left the machine (network, MCP, subagents); not reversible. */
  external: NonNegativeInt,
  /** Read-only calls; nothing to reverse. */
  reads: NonNegativeInt,
  /** Calls still running or never settled. */
  unsettled: NonNegativeInt,
}).annotate({ identifier: "Session.RevertPreview.Tools" })

/**
 * What `session.revert.stage` would do for a boundary, computed without changing session state or
 * the working copy. The boundary message and every message after it are discarded.
 */
export interface Info extends Schema.Schema.Type<typeof Info> {}
export const Info = Schema.Struct({
  /** The boundary: the first message the rollback discards. */
  messageID: SessionMessage.ID,
  /** The boundary message's kind, so a client can tell a step rollback from a prompt rollback. */
  kind: Schema.Literals(["assistant", "user", "other"]),
  /** Set when the boundary is an inference step: its position in the session. */
  target: Step.pipe(optional),
  mode: Mode,
  messages: Messages,
  /** Every inference step inside the reverted range, oldest first. */
  steps: Schema.Array(Step),
  tools: Tools,
  /** Per-file diffs a `files` rollback would apply, computed from the recorded snapshots. */
  files: Schema.Array(FileDiff.Info),
  /**
   * Paths in the rollback set whose current content differs from what the reverted steps left, so
   * something outside those steps changed them. Reverting these discards that later change.
   */
  conflicts: Schema.Array(RelativePath),
  /** The tree a `files` rollback restores the rollback set to. */
  snapshot: Snapshot.ID.pipe(optional),
  warnings: Schema.Array(Warning),
  /**
   * The session's newest message when the preview was taken. A client refreshes the preview when
   * this stops matching, so a confirmation never applies to a stale plan.
   */
  /**
   * The session's newest step when the preview was taken, so a client can tell a stale preview from a current one.
   * A step, not a message: a settled session ends with an `idle` marker.
   */
  head: SessionMessage.ID.pipe(optional),
  /** Whether the session was executing when the preview was taken. */
  running: Schema.Boolean,
}).annotate({ identifier: "Session.RevertPreview.Info" })
