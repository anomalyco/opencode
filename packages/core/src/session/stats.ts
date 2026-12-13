export * as SessionStats from "./stats.js"

import { DateTime, Effect, Option, Schema, type Types } from "effect"
import { and, eq, gte, lt, sql } from "drizzle-orm"
import { Model } from "@opencode/schema/model"
import { Money } from "@opencode/schema/money"
import { Project } from "@opencode/schema/project"
import { Provider } from "@opencode/schema/provider"
import { Event } from "@opencode/schema/event"
import { SessionEvent } from "@opencode/schema/session-event"
import { ToolMode } from "@opencode/schema/session-stats"
import { TokenUsage } from "@opencode/schema/token-usage"
import { Database } from "../database/database.js"
import { EventTable } from "../event/sql.js"
import { SessionMessageTable, SessionPartTable, SessionTable } from "./sql.js"

type Input = {
  readonly from?: number
  readonly to?: number
  readonly projectID?: Project.ID
  readonly timezone?: string
  readonly tools?: ToolMode
}

type Tokens = Types.DeepMutable<TokenUsage.Info>

type SessionCountsRow = {
  totalDbSessions: number
  sessions: number
  subagents: number
  prompts: number
}

type AssistantRow = {
  id?: string
  timeCreated: number
  data: string
}

type PartPageRow = {
  rowid: number
  messageID: string
  data: string
}

type PartDataRow = {
  data: string
}

type ParsedAssistantData = {
  readonly model?: {
    readonly providerID?: string | null
    readonly id?: string | null
    readonly variant?: string | null
  } | null
  readonly tokens?: {
    readonly input?: number | null
    readonly output?: number | null
    readonly reasoning?: number | null
    readonly cache?: {
      readonly read?: number | null
      readonly write?: number | null
    } | null
  } | null
  readonly cost?: number | null
  readonly content?: ReadonlyArray<ParsedContentItem> | null
}

type ParsedContentItem = {
  readonly type?: string | null
  readonly name?: string | null
  readonly state?: {
    readonly status?: string | null
  } | null
  readonly time?: {
    readonly created?: number | null
    readonly ran?: number | null
    readonly completed?: number | null
  } | null
}

type ModelAggregate = {
  model: Model.Ref
  steps: number
  tokens: Tokens
  cost: number
}

type ToolTotals = {
  calls: number
  succeeded: number
  failed: number
  unfinished: number
}

type ToolAggregate = ToolTotals & {
  name: string
  durations: number[]
}

const decodeUsage = Schema.decodeUnknownOption(SessionEvent.UsageRecorded.data)
const UsageEventType = Event.versionedType(SessionEvent.UsageRecorded.type, SessionEvent.UsageRecorded.durable.version)
const DayMs = 86_400_000
const HourMs = 3_600_000
const Window = 31 * DayMs
const PartPageSize = 12_000
const YieldBudgetMs = 25

export class InvalidRangeError extends Schema.TaggedError<InvalidRangeError>()("SessionStats.InvalidRangeError", {
  from: Schema.Finite,
  to: Schema.Finite,
}) {}

export const get = Effect.fn("SessionStats.get")(function* (input: Input = {}) {
  const database = yield* Database.Service
  const db = database.db
  const to = input.to ?? Date.now()
  if (input.from !== undefined && input.from >= to) return yield* new InvalidRangeError({ from: input.from, to })

  const toolMode = input.tools ?? "summary"
  const timezone = input.timezone ?? "UTC"
  const isUtc = timezone === "UTC" || timezone === "Etc/UTC" || timezone === "GMT"
  const dateKey = isUtc ? undefined : makeDateKey(timezone)
  const project = input.projectID === undefined ? sql`` : sql`AND session.project_id = ${input.projectID}`
  const projectWhere = input.projectID === undefined ? sql`` : sql`WHERE session.project_id = ${input.projectID}`

  const from =
    input.from ??
    (yield* db
      .get<{ time: number | null }>(
        sql`
        SELECT min(message.time_created) AS time
        FROM ${SessionMessageTable} AS message
        JOIN ${SessionTable} AS session ON session.id = message.session_id
        WHERE message.type IN ('user', 'assistant')
          AND message.time_created < ${to}
          AND (session.fork_session_id IS NULL OR message.time_created >= session.time_created)
          ${project}
      `,
      )
      .pipe(Effect.orDie))?.time ??
    to

  const totals = {
    steps: 0,
    tokens: emptyTokens(),
    cost: 0,
  }
  const toolTotals: ToolTotals = { calls: 0, succeeded: 0, failed: 0, unfinished: 0 }

  if (from >= to) {
    return buildResult({
      from,
      to,
      sessions: 0,
      subagents: 0,
      prompts: 0,
      totals,
      toolMode,
      toolTotals,
      tools: new Map(),
      days: [],
      models: [],
    })
  }

  // Aggregate session, subagent, and root user prompt counts in SQL without reading message payloads.
  const counts = (yield* db
    .get<SessionCountsRow>(
      sql`
      SELECT
        (SELECT count(*) FROM ${SessionTable}) AS totalDbSessions,
        coalesce(sum(CASE WHEN session.parent_id IS NULL AND session.active = 1 THEN 1 ELSE 0 END), 0) AS sessions,
        coalesce(sum(CASE WHEN session.parent_id IS NOT NULL AND session.active = 1 THEN 1 ELSE 0 END), 0) AS subagents,
        coalesce(sum(CASE WHEN session.parent_id IS NULL AND session.active = 1 THEN (
          SELECT count(*)
          FROM ${SessionMessageTable} AS message
          WHERE message.session_id = session.id
            AND message.type = 'user'
            AND message.time_created >= CASE
              WHEN session.fork_session_id IS NOT NULL AND session.time_created > ${from} THEN session.time_created
              ELSE ${from}
            END
            AND message.time_created < ${to}
        ) ELSE 0 END), 0) AS prompts
      FROM (
        SELECT
          session.id,
          session.parent_id,
          session.fork_session_id,
          session.time_created,
          EXISTS (
            SELECT 1
            FROM ${SessionMessageTable} AS message
            WHERE message.session_id = session.id
              AND message.type IN ('user', 'assistant')
              AND message.time_created >= CASE
                WHEN session.fork_session_id IS NOT NULL AND session.time_created > ${from} THEN session.time_created
                ELSE ${from}
              END
              AND message.time_created < ${to}
          ) AS active
        FROM ${SessionTable} AS session
        ${projectWhere}
      ) AS session
    `,
    )
    .pipe(Effect.orDie)) ?? { totalDbSessions: 0, sessions: 0, subagents: 0, prompts: 0 }

  const activeSessions = counts.sessions + counts.subagents
  const useDirectPartScan = toolMode !== "none" && activeSessions * 4 >= counts.totalDbSessions
  const ranges = windows(from, to)
  const utcDayCounts = new Map<number, number>()
  const activity = new Map<string, number>()
  const models: ModelAggregate[] = []
  const modelIndex = new Map<string, Map<string, Map<string, ModelAggregate>>>()
  const tools = new Map<string, ToolAggregate>()
  const assistantIDs = useDirectPartScan ? new Set<string>() : undefined
  const slice = { lastYield: performance.now() }

  // Read each assistant message once and parse JSON in a single pass instead of repeated SQLite json_extract/json_each.
  if (activeSessions > 0) {
    yield* Effect.forEach(
      ranges,
      (range) =>
        Effect.gen(function* () {
          const idColumn = useDirectPartScan ? sql`message.id AS id,` : sql``
          const rows = yield* db
            .all<AssistantRow>(
              sql`
              SELECT
                ${idColumn}
                message.time_created AS timeCreated,
                message.data AS data
              FROM ${SessionMessageTable} AS message
              JOIN ${SessionTable} AS session ON session.id = message.session_id
              WHERE message.type = 'assistant'
                AND message.time_created >= ${range.from}
                AND message.time_created < ${range.to}
                AND (session.fork_session_id IS NULL OR message.time_created >= session.time_created)
                ${project}
            `,
            )
            .pipe(Effect.orDie)

          for (let i = 0; i < rows.length; i++) {
            const row = rows[i]!
            if (assistantIDs && row.id !== undefined) assistantIDs.add(row.id)
            const data = JSON.parse(row.data) as ParsedAssistantData
            totals.steps++

            const inputTokens = data.tokens?.input ?? 0
            const outputTokens = data.tokens?.output ?? 0
            const reasoningTokens = data.tokens?.reasoning ?? 0
            const cacheRead = data.tokens?.cache?.read ?? 0
            const cacheWrite = data.tokens?.cache?.write ?? 0
            const cost = data.cost ?? 0

            totals.tokens.input += inputTokens
            totals.tokens.output += outputTokens
            totals.tokens.reasoning += reasoningTokens
            totals.tokens.cache.read += cacheRead
            totals.tokens.cache.write += cacheWrite
            totals.cost += cost

            if (dateKey) {
              const day = dateKey(row.timeCreated)
              activity.set(day, (activity.get(day) ?? 0) + 1)
            }
            if (!dateKey) {
              const day = Math.floor(row.timeCreated / DayMs)
              utcDayCounts.set(day, (utcDayCounts.get(day) ?? 0) + 1)
            }

            const providerID = data.model?.providerID
            const modelID = data.model?.id
            if (providerID && modelID) {
              const model = getOrCreateModel(modelIndex, models, providerID, modelID, data.model?.variant)
              model.steps++
              model.cost += cost
              model.tokens.input += inputTokens
              model.tokens.output += outputTokens
              model.tokens.reasoning += reasoningTokens
              model.tokens.cache.read += cacheRead
              model.tokens.cache.write += cacheWrite
            }

            // Legacy inline tool calls live inside message.data.content and are counted here to avoid a second scan.
            if (toolMode !== "none" && Array.isArray(data.content) && data.content.length > 0) {
              for (let j = 0; j < data.content.length; j++) {
                const item = data.content[j]
                if (item && item.type === "tool") recordToolItem(item, toolMode, toolTotals, tools)
              }
            }
          }

          yield* yieldIfOverBudget(slice)
        }),
      { concurrency: 1, discard: true },
    )
  }

  if (toolMode !== "none" && totals.steps > 0) {
    if (assistantIDs) {
      // Broad queries scan session_part sequentially by rowid to avoid random lookups into session_message.
      let lastRowid = 0
      while (true) {
        const parts = yield* db
          .all<PartPageRow>(
            sql`
            SELECT
              part.rowid AS rowid,
              part.message_id AS messageID,
              part.data AS data
            FROM ${SessionPartTable} AS part
            WHERE part.rowid > ${lastRowid}
              AND part.type = 'tool'
            ORDER BY part.rowid
            LIMIT ${PartPageSize}
          `,
          )
          .pipe(Effect.orDie)
        if (parts.length === 0) break
        lastRowid = parts[parts.length - 1]!.rowid
        for (let i = 0; i < parts.length; i++) {
          const part = parts[i]!
          if (!assistantIDs.has(part.messageID)) continue
          recordToolJson(part.data, toolMode, toolTotals, tools)
        }
        if (parts.length < PartPageSize) break
        yield* yieldIfOverBudget(slice)
      }
    }
    if (!assistantIDs) {
      yield* Effect.forEach(
        ranges,
        (range) =>
          Effect.gen(function* () {
            const parts = yield* db
              .all<PartDataRow>(
                sql`
                SELECT part.data AS data
                FROM ${SessionPartTable} AS part
                JOIN ${SessionMessageTable} AS message ON message.id = part.message_id
                JOIN ${SessionTable} AS session ON session.id = message.session_id
                WHERE message.type = 'assistant'
                  AND message.time_created >= ${range.from}
                  AND message.time_created < ${range.to}
                  AND (session.fork_session_id IS NULL OR message.time_created >= session.time_created)
                  AND part.type = 'tool'
                  ${project}
              `,
              )
              .pipe(Effect.orDie)
            for (let i = 0; i < parts.length; i++) {
              recordToolJson(parts[i]!.data, toolMode, toolTotals, tools)
            }
            yield* yieldIfOverBudget(slice)
          }),
        { concurrency: 1, discard: true },
      )
    }
  }

  // Single indexed JOIN avoids parameter-batched IN (...) queries under Durable Object's 100-param cap.
  const events = yield* db
    .select({ data: EventTable.data })
    .from(SessionTable)
    .innerJoin(EventTable, and(eq(EventTable.aggregate_id, SessionTable.id), eq(EventTable.type, UsageEventType)))
    .where(
      and(
        input.projectID === undefined ? undefined : eq(SessionTable.project_id, input.projectID),
        sql`json_extract(${EventTable.data}, '$.source') = 'compaction'`,
        gte(EventTable.created, from),
        lt(EventTable.created, to),
      ),
    )
    .all()
    .pipe(Effect.orDie)

  for (let i = 0; i < events.length; i++) {
    const decoded = decodeUsage(events[i]!.data)
    if (Option.isNone(decoded)) continue
    addTokens(totals.tokens, decoded.value.tokens)
    totals.cost += decoded.value.cost
  }

  const days: Array<[string, number]> = dateKey
    ? [...activity.entries()].sort(([a], [b]) => a.localeCompare(b))
    : [...utcDayCounts.entries()].sort(([a], [b]) => a - b).map(([day, steps]) => [formatUtcDay(day), steps])

  return buildResult({
    from,
    to,
    sessions: counts.sessions,
    subagents: counts.subagents,
    prompts: counts.prompts,
    totals,
    toolMode,
    toolTotals,
    tools,
    days,
    models,
  })
})

function buildResult(input: {
  from: number
  to: number
  sessions: number
  subagents: number
  prompts: number
  totals: { steps: number; tokens: Tokens; cost: number }
  toolMode: ToolMode
  toolTotals: ToolTotals
  tools: Map<string, ToolAggregate>
  days: Array<[string, number]>
  models: ModelAggregate[]
}) {
  return {
    range: { from: DateTime.makeUnsafe(input.from), to: DateTime.makeUnsafe(input.to) },
    sessions: input.sessions,
    subagents: input.subagents,
    prompts: input.prompts,
    steps: input.totals.steps,
    tokens: input.totals.tokens,
    cost: Money.USD.make(input.totals.cost),
    tools:
      input.toolMode === "none"
        ? { mode: input.toolMode }
        : input.toolMode === "summary"
          ? { mode: input.toolMode, totals: input.toolTotals }
          : {
              mode: input.toolMode,
              totals: input.toolTotals,
              usage: [...input.tools.values()]
                .sort((a, b) => b.calls - a.calls)
                .map((tool) => ({
                  name: tool.name,
                  calls: tool.calls,
                  succeeded: tool.succeeded,
                  failed: tool.failed,
                  unfinished: tool.unfinished,
                  durationP50: median(tool.durations),
                })),
            },
    activeDays: input.days.length,
    streak: longestStreak(input.days.map(([date]) => date)),
    activity: input.days.map(([date, steps]) => ({ date, steps })),
    models: input.models
      .toSorted((a, b) => TokenUsage.total(b.tokens) - TokenUsage.total(a.tokens))
      .map((model) => ({ ...model, cost: Money.USD.make(model.cost) })),
  }
}

function yieldIfOverBudget(slice: { lastYield: number }) {
  if (performance.now() - slice.lastYield < YieldBudgetMs) return Effect.void
  return Effect.promise(
    () =>
      new Promise<void>((resolve) =>
        setTimeout(() => {
          slice.lastYield = performance.now()
          resolve()
        }, 0),
      ),
  )
}

function windows(from: number, to: number) {
  return Array.from({ length: Math.ceil((to - from) / Window) }, (_, index) => ({
    from: from + index * Window,
    to: Math.min(to, from + (index + 1) * Window),
  }))
}

function getOrCreateModel(
  index: Map<string, Map<string, Map<string, ModelAggregate>>>,
  list: ModelAggregate[],
  providerID: string,
  modelID: string,
  variant: string | null | undefined,
) {
  let byModel = index.get(providerID)
  if (!byModel) {
    byModel = new Map()
    index.set(providerID, byModel)
  }
  let byVariant = byModel.get(modelID)
  if (!byVariant) {
    byVariant = new Map()
    byModel.set(modelID, byVariant)
  }
  const variantKey = variant ?? ""
  const existing = byVariant.get(variantKey)
  if (existing) return existing
  const created: ModelAggregate = {
    model: {
      providerID: Provider.ID.make(providerID),
      id: Model.ID.make(modelID),
      variant: variant ? Model.VariantID.make(variant) : undefined,
    },
    steps: 0,
    tokens: emptyTokens(),
    cost: 0,
  }
  byVariant.set(variantKey, created)
  list.push(created)
  return created
}

function emptyTokens(): Tokens {
  return { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } }
}

function addTokens(target: Tokens, source: TokenUsage.Info) {
  target.input += source.input
  target.output += source.output
  target.reasoning += source.reasoning
  target.cache.read += source.cache.read
  target.cache.write += source.cache.write
}

function addToolStatus(target: ToolTotals, status: string | null | undefined) {
  target.calls++
  if (status === "completed") {
    target.succeeded++
    return
  }
  if (status === "error") {
    target.failed++
    return
  }
  target.unfinished++
}

function recordToolItem(
  item: ParsedContentItem,
  mode: Exclude<ToolMode, "none">,
  totals: ToolTotals,
  tools: Map<string, ToolAggregate>,
) {
  const status = item.state?.status
  addToolStatus(totals, status)
  if (mode !== "detail") return
  const name = item.name
  if (!name) return
  const existing = tools.get(name)
  const tool = existing ?? {
    name,
    calls: 0,
    succeeded: 0,
    failed: 0,
    unfinished: 0,
    durations: [],
  }
  if (!existing) tools.set(name, tool)
  addToolStatus(tool, status)
  const completed = item.time?.completed
  if (completed === undefined || completed === null) return
  const start = item.time?.ran ?? item.time?.created
  if (start === undefined || start === null) return
  tool.durations.push(completed - start)
}

function recordToolJson(
  raw: string,
  mode: Exclude<ToolMode, "none">,
  totals: ToolTotals,
  tools: Map<string, ToolAggregate>,
) {
  if (mode === "summary") {
    const status = readCompactToolStatus(raw)
    if (status !== undefined) {
      addToolStatus(totals, status)
      return
    }
  }
  recordToolItem(JSON.parse(raw) as ParsedContentItem, mode, totals, tools)
}

// Reads top-level $.state.status from compact encoded AssistantTool JSON before large input/content payloads.
// Returns undefined on any escape sequence, whitespace, or unexpected key so callers fall back to JSON.parse.
function readCompactToolStatus(raw: string): string | undefined {
  if (!raw.startsWith('{"type":"tool",')) return undefined
  let index = 15
  while (index < raw.length) {
    if (raw.charCodeAt(index) !== 34) return undefined
    const keyEnd = raw.indexOf('":', index + 1)
    if (keyEnd === -1) return undefined
    const key = raw.slice(index + 1, keyEnd)
    index = keyEnd + 2
    if (key === "state") {
      if (!raw.startsWith('{"status":"', index)) return undefined
      const valueStart = index + 11
      const valueEnd = raw.indexOf('"', valueStart)
      if (valueEnd === -1) return undefined
      const value = raw.slice(valueStart, valueEnd)
      if (value.includes("\\")) return undefined
      return value
    }
    if (key === "id" || key === "name") {
      if (raw.charCodeAt(index) !== 34) return undefined
      const valueEnd = raw.indexOf('"', index + 1)
      if (valueEnd === -1) return undefined
      const slash = raw.indexOf("\\", index + 1)
      if (slash !== -1 && slash < valueEnd) return undefined
      index = valueEnd + 1
    }
    if (key === "executed") {
      const length = raw.startsWith("true", index) ? 4 : raw.startsWith("false", index) ? 5 : 0
      if (length === 0) return undefined
      index += length
    }
    if (key !== "id" && key !== "name" && key !== "executed") return undefined
    if (raw.charCodeAt(index) !== 44) return undefined
    index++
  }
  return undefined
}

function formatUtcDay(day: number) {
  const date = new Date(day * DayMs)
  const year = String(date.getUTCFullYear()).padStart(4, "0")
  const month = String(date.getUTCMonth() + 1).padStart(2, "0")
  const dayOfMonth = String(date.getUTCDate()).padStart(2, "0")
  return `${year}-${month}-${dayOfMonth}`
}

function formatDateParts(formatter: Intl.DateTimeFormat, time: number) {
  let year = ""
  let month = ""
  let day = ""
  for (const part of formatter.formatToParts(time)) {
    if (part.type === "year") year = part.value
    if (part.type === "month") month = part.value
    if (part.type === "day") day = part.value
  }
  return `${year}-${month}-${day}`
}

function makeDateKey(timezone: string) {
  const formatter = new Intl.DateTimeFormat("en-US", {
    timeZone: timezone,
    year: "numeric",
    month: "2-digit",
    day: "2-digit",
  })
  // Cache whole UTC hours whose start and end map to the same local date; empty string marks a boundary hour.
  const hourCache = new Map<number, string>()
  return (time: number) => {
    const hour = Math.floor(time / HourMs)
    const cached = hourCache.get(hour)
    if (cached !== undefined) return cached || formatDateParts(formatter, time)
    const start = formatDateParts(formatter, hour * HourMs)
    const end = formatDateParts(formatter, (hour + 1) * HourMs - 1)
    const entry = start === end ? start : ""
    hourCache.set(hour, entry)
    return entry || formatDateParts(formatter, time)
  }
}

function longestStreak(days: string[]) {
  return days.reduce(
    (result, day, index) => {
      const previous = days[index - 1]
      const current = previous && dayOrdinal(day) - dayOrdinal(previous) === 1 ? result.current + 1 : 1
      return { current, longest: Math.max(result.longest, current) }
    },
    { current: 0, longest: 0 },
  ).longest
}

function dayOrdinal(value: string) {
  const [year, month, day] = value.split("-").map(Number)
  return Math.floor(Date.UTC(year, month - 1, day) / DayMs)
}

function median(values: number[]) {
  if (values.length === 0) return undefined
  const sorted = new Float64Array(values).sort()
  const middle = Math.floor(sorted.length / 2)
  return sorted.length % 2 === 0 ? (sorted[middle - 1]! + sorted[middle]!) / 2 : sorted[middle]!
}
