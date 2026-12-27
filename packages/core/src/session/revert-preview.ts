export * as SessionRevertPreview from "./revert-preview.js"

import { and, asc, eq, gte } from "drizzle-orm"
import { DateTime, Effect } from "effect"
import { RevertPreview } from "@opencode/schema/session-revert-preview"
import { Database } from "../database/database.js"
import { Instance } from "../instance/service.js"
import { RelativePath } from "../schema.js"
import { Snapshot } from "../snapshot.js"
import { PATCH_CONTEXT_LINES } from "../vcs/patch.js"
import { MessageNotFoundError } from "./error.js"
import { SessionHistory } from "./history.js"
import { SessionMessage } from "./message.js"
import { SessionSchema } from "./schema.js"
import { SessionMessageTable } from "./sql.js"
import { SessionStep } from "./step-boundary.js"

/** Tools whose only lasting effect is inside the project, so a file rollback undoes them. */
const EDIT_TOOLS = new Set(["edit", "write", "patch", "multiedit"])

/** Tools that change nothing, so a rollback has nothing of theirs to undo. */
const READ_TOOLS = new Set([
  "read",
  "glob",
  "grep",
  "list",
  "search",
  "todowrite",
  "todoread",
  "question",
  "classify",
  "skill",
  "cd",
  "cancel",
  "interrupt",
  "session_search",
  "list_mcp_resources",
  "read_mcp_resource",
  "list_mcp_events",
])

/** Shell: what it wrote inside the project rolls back, anything else it did does not. */
const SHELL_TOOLS = new Set(["shell", "bash"])

export type ToolClass = "edit" | "shell" | "external" | "read"

/**
 * How reversible a tool call is. A name in none of the tables is counted `external`: MCP and plugin
 * tools are named `<server>_<tool>`, and an unrecognised name is assumed to have left the machine
 * rather than assumed safe.
 */
export const classifyTool = (name: string): ToolClass => {
  const lower = name.toLowerCase()
  if (EDIT_TOOLS.has(lower)) return "edit"
  if (SHELL_TOOLS.has(lower)) return "shell"
  if (READ_TOOLS.has(lower)) return "read"
  return "external"
}

export interface Input {
  readonly session: SessionSchema.Info
  readonly messageID: SessionMessage.ID
  /** Matches `session.revert.stage`: `false` previews a context-only rollback. */
  readonly files?: boolean
  /** The session is executing, so the preview describes a state that is still moving. */
  readonly running?: boolean
}

/**
 * What staging a revert at `messageID` would discard, computed without changing session state or the
 * working copy. The boundary message and everything after it is what a commit deletes, so that is
 * what the preview covers.
 *
 * The only write it makes is a content-addressed capture in the snapshot store, which the working
 * copy never sees. It is what tells a clean rollback from one that would overwrite a later edit.
 */
export const compute = Effect.fn("SessionRevertPreview.compute")(function* (input: Input) {
  const instances = yield* Instance.Service
  const database = yield* Database.Service
  const db = database.db
  const sessionID = input.session.id
  const wantsFiles = input.files !== false

  const boundary = yield* db
    .select({ seq: SessionMessageTable.seq, type: SessionMessageTable.type })
    .from(SessionMessageTable)
    .where(and(eq(SessionMessageTable.session_id, sessionID), eq(SessionMessageTable.id, input.messageID)))
    .get()
    .pipe(Effect.orDie)
  if (!boundary) return yield* new MessageNotFoundError({ sessionID, messageID: input.messageID })

  // The newest step, not the newest message: a settled session ends with an `idle` marker and a queued prompt ends
  // with a user message, and a client compares this against its own newest step to tell a stale preview from a
  // current one, so an id of any other type would make every preview read as stale.
  const head = yield* SessionStep.latest(db, sessionID)
  const rows = yield* db
    .select()
    .from(SessionMessageTable)
    .where(and(eq(SessionMessageTable.session_id, sessionID), gte(SessionMessageTable.seq, boundary.seq)))
    .orderBy(asc(SessionMessageTable.seq))
    .all()
    .pipe(Effect.orDie)
  const discarded = (yield* SessionHistory.withParts(db, rows)).map((row) => SessionHistory.decodeMessageRowSync(row))
  // Step numbering counts from the start of the turn, which can begin before the boundary.
  const positions = yield* SessionStep.ordinals(db, sessionID)

  const assistants = discarded.flatMap((message) => (message.type === "assistant" ? [message] : []))
  const calls = assistants.flatMap((message) =>
    message.content.flatMap((part) => (part.type === "tool" ? [part] : [])),
  )
  const tools: RevertPreview.Tools = {
    total: calls.length,
    edits: calls.filter((call) => classifyTool(call.name) === "edit").length,
    shell: calls.filter((call) => classifyTool(call.name) === "shell").length,
    external: calls.filter((call) => classifyTool(call.name) === "external").length,
    reads: calls.filter((call) => classifyTool(call.name) === "read").length,
    unsettled: calls.filter((call) => call.state.status === "streaming" || call.state.status === "running").length,
  }
  const steps = assistants.map((message): RevertPreview.Step => {
    const position = positions.get(message.id)
    const names = message.content.flatMap((part) => (part.type === "tool" ? [part.name] : []))
    return {
      messageID: message.id,
      ordinal: position?.ordinal ?? 1,
      turn: position?.turn ?? 1,
      total: position?.total ?? 1,
      agent: message.agent,
      model: message.model,
      status: message.error ? "failed" : message.time.completed === undefined ? "running" : "completed",
      summary: SessionStep.summarize(message),
      tools: names,
      files: message.snapshot?.files ?? [],
      ...(message.time.completed === undefined
        ? {}
        : {
            duration: Math.max(
              0,
              DateTime.toEpochMillis(message.time.completed) - DateTime.toEpochMillis(message.time.created),
            ),
          }),
      ...(message.tokens === undefined ? {} : { tokens: message.tokens }),
      ...(message.cost === undefined ? {} : { cost: message.cost }),
    }
  })

  // Oldest wins: the first discarded step that touched a path holds the state to go back to. The
  // paths an earlier staged revert already restored come along, as `SessionRevert.stage` does.
  const restore = new Map<RelativePath, Snapshot.ID>()
  for (const message of assistants) {
    if (!message.snapshot?.start) continue
    for (const file of message.snapshot.files ?? []) if (!restore.has(file)) restore.set(file, message.snapshot.start)
  }
  if (wantsFiles && input.session.revert?.snapshot)
    for (const file of input.session.revert.files ?? [])
      restore.set(RelativePath.make(file.file), input.session.revert.snapshot)
  // The newest tree the discarded steps left behind, to tell their own writes from a later change.
  const settled = assistants.findLast((message) => message.snapshot?.end)?.snapshot?.end

  const external = [...new Set(calls.flatMap((call) => (classifyTool(call.name) === "external" ? [call.name] : [])))]
  const warnings: RevertPreview.Warning[] = [
    ...(input.running === true
      ? [
          {
            code: "session-running" as const,
            message: "The session is still running, so this preview can go out of date before it is applied.",
          },
        ]
      : []),
    ...(external.length > 0
      ? [
          {
            code: "external-side-effects" as const,
            message: "Tool calls that left this machine cannot be undone.",
            subjects: external.sort(),
          },
        ]
      : []),
    ...(tools.shell > 0
      ? [
          {
            code: "external-side-effects" as const,
            message: "Shell commands roll back only what they wrote inside the project.",
            subjects: ["shell"],
          },
        ]
      : []),
    ...(tools.unsettled > 0
      ? [
          {
            code: "unsettled-tool-calls" as const,
            message: `${tools.unsettled} tool call${tools.unsettled === 1 ? " never settled, so what it" : "s never settled, so what they"} changed is not fully recorded.`,
          },
        ]
      : []),
    ...(discarded.some((message) => message.type === "compaction")
      ? [
          {
            code: "spans-compaction" as const,
            message: "A context compaction is discarded with this range; its summary is not rebuilt.",
          },
        ]
      : []),
    ...(calls.some((call) => call.name.toLowerCase() === "subagent" || call.name.toLowerCase() === "task")
      ? [
          {
            code: "spans-subagents" as const,
            message: "Subagent sessions started here keep their own history and are not reverted.",
          },
        ]
      : []),
    ...(wantsFiles &&
    assistants.some((message) => (message.snapshot?.files ?? []).length > 0 && !message.snapshot?.start)
      ? [
          {
            code: "snapshot-missing" as const,
            message: "A step recorded file changes without a snapshot, so those writes cannot be undone.",
          },
        ]
      : []),
  ]

  const base = {
    messageID: input.messageID,
    kind: boundary.type === "assistant" ? ("assistant" as const) : boundary.type === "user" ? ("user" as const) : ("other" as const),
    ...(steps.find((step) => step.messageID === input.messageID) === undefined
      ? {}
      : { target: steps.find((step) => step.messageID === input.messageID) }),
    mode: wantsFiles ? ("files" as const) : ("context" as const),
    messages: {
      total: discarded.length,
      steps: assistants.length,
      user: discarded.filter((message) => message.type === "user").length,
      other: discarded.length - assistants.length - discarded.filter((message) => message.type === "user").length,
    },
    steps,
    tools,
    ...(head === undefined ? {} : { head }),
    running: input.running === true,
  }

  if (!wantsFiles || restore.size === 0)
    return { ...base, warnings, files: [], conflicts: [] } satisfies RevertPreview.Info

  return yield* Effect.gen(function* () {
    const snapshots = yield* Snapshot.Service
    const current = yield* snapshots.capture()
    if (current === undefined)
      return {
        ...base,
        warnings: [
          ...warnings,
          {
            code: "snapshot-unavailable" as const,
            message: "This location keeps no snapshots, so file changes cannot be reverted here.",
          },
        ],
        files: [],
        conflicts: [],
      } satisfies RevertPreview.Info
    // Diffed from the working copy to the state the rollback writes, so additions and deletions read
    // the way the rollback applies them rather than the way the steps made them.
    const paths = [...restore.keys()]
    const target = [...new Set(restore.values())][0]
    const files = target
      ? yield* snapshots
          .diff({ from: current, to: target, paths, context: PATCH_CONTEXT_LINES })
          .pipe(Effect.orElseSucceed(() => []))
      : []
    // A path that changed after the discarded steps' own end snapshot was touched by something else:
    // a user edit, a formatter, another process. Restoring it would discard that later change.
    const conflicts =
      settled && settled !== current
        ? yield* snapshots.files({ from: settled, to: current }).pipe(
            Effect.map((changed) => changed.filter((file) => restore.has(file))),
            Effect.orElseSucceed(() => [] as readonly RelativePath[]),
          )
        : []
    return {
      ...base,
      warnings,
      files,
      conflicts,
      ...(target === undefined ? {} : { snapshot: target }),
    } satisfies RevertPreview.Info
  }).pipe(instances.provide(input.session))
})

/**
 * The paths a `files` rollback at `messageID` would restore that something outside the discarded
 * steps has changed since. `SessionRevert.stage` refuses the rollback when this is not empty and the
 * caller asked for a safe one.
 */
export const conflicts = Effect.fn("SessionRevertPreview.conflicts")(function* (input: {
  readonly session: SessionSchema.Info
  readonly restore: ReadonlyMap<RelativePath, Snapshot.ID>
  readonly settled: Snapshot.ID | undefined
}) {
  if (input.restore.size === 0 || input.settled === undefined) return [] as readonly RelativePath[]
  const snapshots = yield* Snapshot.Service
  const current = yield* snapshots.capture()
  if (current === undefined || current === input.settled) return [] as readonly RelativePath[]
  return yield* snapshots.files({ from: input.settled, to: current }).pipe(
    Effect.map((changed) => changed.filter((file) => input.restore.has(file))),
    Effect.orElseSucceed(() => [] as readonly RelativePath[]),
  )
})
