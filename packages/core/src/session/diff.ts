export * as SessionDiff from "./diff.js"

import { and, asc, desc, eq, gt, lt, sql } from "drizzle-orm"
import { Context, Effect, Schema } from "effect"
import { Location } from "@opencode/schema/location"
import { Database } from "../database/database.js"
import { LocationServiceMap } from "../location-service-map.js"
import { Snapshot } from "../snapshot.js"
import { PATCH_CONTEXT_LINES } from "../vcs/patch.js"
import { MessageNotFoundError } from "./error.js"
import { SessionMessage } from "./message.js"
import { SessionSchema } from "./schema.js"
import { SessionMessageTable } from "./sql.js"

export class TurnRangeError extends Schema.TaggedError<TurnRangeError>()("Session.TurnRangeError", {
  sessionID: SessionSchema.ID,
  field: Schema.Literals(["from", "to"]),
  message: Schema.String,
}) {}

const decodeLocation = Schema.decodeUnknownSync(Schema.fromJsonString(Location.Ref))

/**
 * Diff the files changed by the turn containing a user message. A turn runs from
 * the first prompt after the Session was last idle until the next idle marker, so
 * prompts steered in while it was busy belong to the same turn; `to` extends the
 * range through the turn containing a later user message. Compares the range's
 * first recorded start snapshot with its last recorded end snapshot; only a step
 * still running in the active Session compares against the working copy. Like VCS
 * diffs, an omitted `context` yields full-file patches.
 *
 * A Session without any idle marker predates them, so its prompts span until the
 * next user message instead.
 *
 * Snapshot trees live in the repository of the Location that captured them, so a
 * range spanning a location switch is rejected rather than diffed wrongly.
 */
export const turn = Effect.fn("SessionDiff.turn")(function* (
  db: Database.Interface["db"],
  locations: Context.Service.Shape<typeof LocationServiceMap.Service>,
  input: {
    readonly session: SessionSchema.Info
    /** The process is currently executing this Session. */
    readonly active: boolean
    readonly from?: SessionMessage.ID
    readonly to?: SessionMessage.ID
    readonly context?: number
  },
) {
  const sessionID = input.session.id
  const resolve = Effect.fnUntraced(function* (field: "from" | "to", id: SessionMessage.ID) {
    const row = yield* db
      .select({ id: SessionMessageTable.id, type: SessionMessageTable.type, seq: SessionMessageTable.seq })
      .from(SessionMessageTable)
      .where(and(eq(SessionMessageTable.id, id), eq(SessionMessageTable.session_id, sessionID)))
      .get()
      .pipe(Effect.orDie)
    if (!row) return yield* new MessageNotFoundError({ sessionID, messageID: id })
    if (row.type !== "user")
      return yield* new TurnRangeError({ sessionID, field, message: `Message ${id} is not a user message` })
    return row
  })
  const anchor = input.from
    ? yield* resolve("from", input.from)
    : yield* db
        .select({ id: SessionMessageTable.id, seq: SessionMessageTable.seq })
        .from(SessionMessageTable)
        .where(and(eq(SessionMessageTable.session_id, sessionID), eq(SessionMessageTable.type, "user")))
        .orderBy(desc(SessionMessageTable.seq))
        .limit(1)
        .get()
        .pipe(Effect.orDie)
  if (!anchor) return []
  const last = input.to ? yield* resolve("to", input.to) : anchor
  if (last.seq < anchor.seq)
    return yield* new TurnRangeError({ sessionID, field: "to", message: `Message ${last.id} precedes ${anchor.id}` })

  // Each neighbor probe reads a single entry from the (session_id, type, seq) covering index.
  const prevSeq = (type: "user" | "idle", seq: number) =>
    db
      .select({ seq: SessionMessageTable.seq })
      .from(SessionMessageTable)
      .where(
        and(
          eq(SessionMessageTable.session_id, sessionID),
          eq(SessionMessageTable.type, type),
          lt(SessionMessageTable.seq, seq),
        ),
      )
      .orderBy(desc(SessionMessageTable.seq))
      .limit(1)
      .get()
      .pipe(
        Effect.map((row) => row?.seq),
        Effect.orDie,
      )
  const nextSeq = (type: "user" | "idle", seq: number) =>
    db
      .select({ seq: SessionMessageTable.seq })
      .from(SessionMessageTable)
      .where(
        and(
          eq(SessionMessageTable.session_id, sessionID),
          eq(SessionMessageTable.type, type),
          gt(SessionMessageTable.seq, seq),
        ),
      )
      .orderBy(asc(SessionMessageTable.seq))
      .limit(1)
      .get()
      .pipe(
        Effect.map((row) => row?.seq),
        Effect.orDie,
      )

  // Without any marker, history predates idle markers and a prompt's turn ends at the next prompt.
  const opened = yield* prevSeq("idle", anchor.seq)
  const nextIdle = yield* nextSeq("idle", last.seq)
  const hasBetweenIdle =
    opened === undefined && nextIdle === undefined && anchor.seq < last.seq
      ? (yield* nextSeq("idle", anchor.seq)) !== undefined
      : false
  const legacy = opened === undefined && nextIdle === undefined && !hasBetweenIdle
  // The turn opens with the first prompt after the previous idle marker; the anchor itself is the latest candidate.
  const start = legacy ? anchor.seq : ((yield* nextSeq("user", opened ?? -1)) ?? anchor.seq)
  const end = legacy ? yield* nextSeq("user", last.seq) : nextIdle
  const steps = yield* db
    .select({
      seq: SessionMessageTable.seq,
      start: sql<string | null>`json_extract(${SessionMessageTable.data}, '$.snapshot.start')`,
      end: sql<string | null>`json_extract(${SessionMessageTable.data}, '$.snapshot.end')`,
      completed: sql<number | null>`json_extract(${SessionMessageTable.data}, '$.time.completed')`,
    })
    .from(SessionMessageTable)
    .where(
      and(
        eq(SessionMessageTable.session_id, sessionID),
        eq(SessionMessageTable.type, "assistant"),
        gt(SessionMessageTable.seq, start),
        end === undefined ? undefined : lt(SessionMessageTable.seq, end),
      ),
    )
    .orderBy(asc(SessionMessageTable.seq))
    .all()
    .pipe(Effect.orDie)
  const first = steps[0]
  const final = steps[steps.length - 1]
  const from = steps.find((step) => step.start)?.start
  if (!first || !final || !from) return []

  if (first.seq < final.seq) {
    const inside = yield* db
      .select({ seq: SessionMessageTable.seq })
      .from(SessionMessageTable)
      .where(
        and(
          eq(SessionMessageTable.session_id, sessionID),
          eq(SessionMessageTable.type, "location-switched"),
          gt(SessionMessageTable.seq, first.seq),
          lt(SessionMessageTable.seq, final.seq),
        ),
      )
      .limit(1)
      .get()
      .pipe(Effect.orDie)
    if (inside)
      return yield* new TurnRangeError({ sessionID, field: "to", message: "Turn range spans a location change" })
  }
  const before = (yield* db
    .select({ location: sql<string>`json_extract(${SessionMessageTable.data}, '$.location')` })
    .from(SessionMessageTable)
    .where(
      and(
        eq(SessionMessageTable.session_id, sessionID),
        eq(SessionMessageTable.type, "location-switched"),
        lt(SessionMessageTable.seq, first.seq),
      ),
    )
    .orderBy(desc(SessionMessageTable.seq))
    .limit(1)
    .get()
    .pipe(Effect.orDie))?.location
  const after = before
    ? undefined
    : (yield* db
        .select({ previous: sql<string | null>`json_extract(${SessionMessageTable.data}, '$.previous.location')` })
        .from(SessionMessageTable)
        .where(
          and(
            eq(SessionMessageTable.session_id, sessionID),
            eq(SessionMessageTable.type, "location-switched"),
            gt(SessionMessageTable.seq, first.seq),
          ),
        )
        .orderBy(asc(SessionMessageTable.seq))
        .limit(1)
        .get()
        .pipe(Effect.orDie))?.previous
  const location = before ? decodeLocation(before) : after ? decodeLocation(after) : input.session.location
  const recorded = steps.findLast((step) => step.end)?.end
  return yield* Effect.gen(function* () {
    const snapshot = yield* Snapshot.Service
    const running = input.active && final.completed === null
    const to = running ? ((yield* snapshot.capture()) ?? recorded) : recorded
    if (!to) return []
    return yield* snapshot.diff({
      from: Snapshot.ID.make(from),
      to: Snapshot.ID.make(to),
      context: input.context ?? PATCH_CONTEXT_LINES,
    })
  }).pipe(Effect.provide(locations.get(location)))
})
