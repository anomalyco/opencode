export * as Persistent from "./persistent.js"

import { and, desc, eq, or, sql } from "drizzle-orm"
import { Clock, Effect, Schema } from "effect"
import type { Bus } from "../../bus.js"
import type { Database } from "../../database/database.js"
import { Instructions } from "../../instructions/index.js"
import type { SessionContext } from "../../session/context.js"
import { SessionEvent } from "../../session/event.js"
import type { SessionSchema } from "../../session/schema.js"
import type { SessionMessage } from "../../session/message.js"
import { SessionMessageTable } from "../../session/sql.js"

export const astra = (provider: string | undefined, id: string | undefined) =>
  provider === "openai" && id === "gpt-6.3-astra"

const key = Instructions.Key.make("openai/persistent")
const guide = `<persistent_mode>
Persistent mode is active until disabled. Follow the user's goals through to a verified result. New requests add to ongoing work unless the user redirects, pauses or cancels it.
Before finishing, consider what you would do if the user said "keep going". If another in-scope step would materially improve or verify the result, do it now. Try a different approach when blocked. Give progress updates during long tasks, and finish when the objective is met or you need the user's help.
Respect explicit time limits, permissions and scope. The default 24-hour budget renews after 12 hours of work. It is not a minimum: do not invent work to fill it. Use the current time reminders and clock_curr_time to track time. Do useful independent work before waiting. For a requested timed pause use clock_sleep; never sleep to poll background jobs.
</persistent_mode>`

export const instructions = (active: boolean) =>
  Instructions.make({
    key,
    codec: Schema.toCodecJson(Schema.String),
    read: Effect.succeed(active ? guide : Instructions.removed),
    render: {
      initial: (text) => text,
      changed: (_, text) => text,
      removed: () => "Persistent mode is disabled. Its instructions and task deadline no longer apply.",
    },
  })

export const utc = (ms: number) => new Date(ms).toISOString().slice(0, 19).replace("T", " ") + " UTC"

const day = 86_400_000
const Timestamp = Schema.Int.check(Schema.isBetween({ minimum: 0, maximum: Date.UTC(9999, 11, 31) - day }))
const Timing = Schema.Struct({
  now: Timestamp,
  start: Timestamp,
  budget: Schema.Literals(["initial", "renew", "unchanged"]),
})
const timing = Schema.is(Timing)

function render(value: typeof Timing.Type) {
  const time = `<current_time_reminder>It is ${utc(value.now)}.</current_time_reminder>`
  if (value.budget === "unchanged") return time
  const deadline = `The task deadline is ${utc(value.start + day)}.`
  if (value.budget === "renew")
    return `${time}\n<developer_instructions>${deadline} This replaces the previous task deadline.</developer_instructions>`
  return `${time}\n<developer_instructions>Use the available time for thorough work and verification. An earlier user limit takes precedence.</developer_instructions>\n${deadline}`
}

// Synthetic input is also available to clients. Only the fixed clock format may become developer text.
export function isReminder(message: SessionMessage.Synthetic) {
  const value = message.metadata?.persistentClock
  return value !== undefined && timing(value) && message.text === render(value)
}

// Compaction cuts the visible history, not the active budget. An idle marker retires it, including on stop or failure.
const beforeWindow = Effect.fnUntraced(function* (db: Database.Interface["db"], sessionID: SessionSchema.ID) {
  const row = yield* db
    .select({ data: SessionMessageTable.data })
    .from(SessionMessageTable)
    .where(
      and(
        eq(SessionMessageTable.session_id, sessionID),
        or(
          eq(SessionMessageTable.type, "idle"),
          and(
            eq(SessionMessageTable.type, "synthetic"),
            sql`json_type(${SessionMessageTable.data}, '$.metadata.persistentClock') IS NOT NULL`,
          ),
        ),
      ),
    )
    .orderBy(desc(SessionMessageTable.seq))
    .limit(1)
    .get()
    .pipe(Effect.orDie)
  return row?.data.metadata?.persistentClock
})

// Only a committed decision to run the model can add a reminder. Never enqueue input or schedule a wake.
export const remind = Effect.fnUntraced(function* (
  db: Database.Interface["db"],
  bus: Bus.Interface,
  loaded: SessionContext.Loaded,
  turn: { started: number; fresh: boolean },
) {
  const messages = loaded.messages
  const last = messages.findLast(
    (m) =>
      m.type === "idle" ||
      (m.type === "synthetic" && isReminder(m)) ||
      (m.type === "system" &&
        Array.isArray(m.metadata?.instructionSources) &&
        m.metadata.instructionSources.includes(key)),
  )
  const compacted = !last && messages.some((m) => m.type === "compaction" && m.status === "completed")
  const previous =
    turn.fresh || last?.type === "system"
      ? undefined
      : compacted
        ? yield* beforeWindow(db, loaded.session.id)
        : last?.metadata?.persistentClock
  const now = yield* Clock.currentTimeMillis
  const prior = timing(previous) ? previous : undefined
  const start = prior?.start ?? turn.started
  const renew = now - start >= day / 2
  if (prior && !compacted && !renew && now >= prior.now && now - prior.now < 1000) return
  const value: typeof Timing.Type = {
    now,
    start: renew ? now : start,
    budget: !prior || compacted ? "initial" : renew ? "renew" : "unchanged",
  }
  const text = render(value)
  yield* bus.publish(SessionEvent.Synthetic, {
    sessionID: loaded.session.id,
    text,
    metadata: { persistentClock: value },
  })
  return text
})
