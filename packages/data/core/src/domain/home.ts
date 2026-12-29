import { Client } from "@planetscale/database"
import { Effect } from "effect"
import { Resource } from "../resource"
import type { ModelStatMetric } from "./model"
import { RETIRED_STAT_PROVIDERS, statProvider } from "./model-normalization"
import { isMissingRetentionTable } from "./retention"
import { DATA_SITE_TIERS, normalizeTier, startOfIsoWeek, type StatGrain } from "./stat"

export type UsageProduct = "All Users" | "Go + Free" | "Zen" | "Go" | "Enterprise"
export type UsageRange = "1D" | "1W" | "2W" | "1M" | "2M" | "3M" | "YTD" | "ALL"
export type UsagePoint = { date: string; start: string; end: string; segments: { model: string; value: number }[] }
export type MarketDay = {
  date: string
  start: string
  end: string
  total: number
  authors: { author: string; share: number; tokens: number }[]
}
export type LeaderboardEntry = {
  model: string
  provider: string
  author: string
  tokens: number
  change: number | null
  rank: number
}
export type TokenCostEntry = { model: string; total: number; input: number; output: number; cached: number }
export type CacheRatioEntry = { model: string; ratio: number; cached: number; uncached: number; total: number }
export type SessionCostEntry = { model: string; cost: number; tokens: number }
export type SpeedEntry = {
  model: string
  provider: string
  author: string
  tps: number
  ttfbMs: number
}
export type RetentionEntry = {
  model: string
  provider: string
  author: string
  rate: number
  eligibleUserWeeks: number
  retainedUserWeeks: number
  rank: number | null
}
export type CountryEntry = { country: string; continent: string; tokens: number; share: number; rank: number }
export type NewModelDay = {
  date: string
  tokens: number
  users: number
  sessions: number
  // Of all tokens that day, and among individual models.
  share: number
  rank: number
}
// A model used in the recent window, with the day it first had usage. The site decides which ones are new.
export type NewModelCandidate = {
  model: string
  provider: string
  author: string
  firstSeen: string
  tokens: number
  sessions: number
  peakUsers: number
  daily: NewModelDay[]
  // Distinct users per ISO week, keyed by the week's Monday. Weeks are the widest grain with distinct counts.
  weekly: { week: string; users: number }[]
}
export type ModelUsagePoint = {
  date: string
  start: string
  end: string
  tokens: number
  users: number
  sessions: number
  cost: number
}
export type ModelMixEntry = { label: string; tokens: number; share: number }
export type ModelPeerEntry = {
  model: string
  provider: string
  author: string
  rank: number
  tokens: number
  share: number
  slug: string
}
export type LabUsageModelEntry = {
  model: string
  provider: string
  author: string
  tokens: number
  share: number
  slug: string
}
export type StatsModelData = {
  updatedAt: string | null
  model: string
  slug: string
  provider: string
  author: string
  rank: number | null
  previousRank: number | null
  totalModels: number
  tokenShare: number
  tokenChange: number
  weeklyRetention: RetentionEntry | null
  totals: {
    sessions: number
    uniqueUsers: number
    tokens: number
    cost: number
    tokensPerSession: number
    costPerSession: number
    costPerMillion: number
    cacheRatio: number
  }
  usage: ModelUsagePoint[]
  weeklyUsage: ModelUsagePoint[]
  tokenMix: ModelMixEntry[]
  country: CountryEntry[]
  peers: ModelPeerEntry[]
}
export type StatsLabData = {
  updatedAt: string | null
  provider: string
  author: string
  tokenShare: number
  tokenChange: number
  totals: {
    sessions: number
    tokens: number
    models: number
  }
  usage: ModelUsagePoint[]
  weeklyUsage: ModelUsagePoint[]
  models: LabUsageModelEntry[]
}
export type StatsModelComparisonEntry = {
  updatedAt: string | null
  model: string
  slug: string
  provider: string
  author: string
  rank: number | null
  previousRank: number | null
  totalModels: number
  tokenShare: number
  tokenChange: number
  weeklyRetention: RetentionEntry | null
  totals: StatsModelData["totals"]
  usage: ModelUsagePoint[]
  weeklyUsage: ModelUsagePoint[]
}
export type StatsModelComparisonInput = {
  provider: string
  model: string
}
export type StatsModelComparisonData = {
  updatedAt: string | null
  models: (StatsModelComparisonEntry | null)[]
}
export type StatsHomeData = {
  updatedAt: string | null
  usage: Record<UsageProduct, Record<UsageRange, UsagePoint[]>>
  users: Record<UsageProduct, Record<UsageRange, UsagePoint[]>>
  leaderboard: Record<UsageProduct, Record<UsageRange, LeaderboardEntry[]>>
  market: Record<UsageRange, MarketDay[]>
  weekly: { usage: UsagePoint[]; users: UsagePoint[]; market: MarketDay[] }
  tokenCost: Record<UsageProduct, TokenCostEntry[]>
  cacheRatio: Record<UsageProduct, CacheRatioEntry[]>
  sessionCost: Record<UsageProduct, SessionCostEntry[]>
  speed: SpeedEntry[]
  retention: RetentionEntry[]
  country: CountryEntry[]
  newModels: NewModelCandidate[]
}

export class StatsDataError extends Error {
  override name = "StatsDataError"

  constructor(readonly cause: unknown) {
    super(`Failed to load stats data: ${cause instanceof Error ? cause.message : String(cause)}`)
  }
}

const DAY_MS = 86_400_000
const TOKEN_SCALE = 1_000_000
const DOLLARS_PER_MICROCENT = 1 / 100_000_000
const METRIC_MODEL_LIMIT = 10
const RETENTION_MODEL_LIMIT = 15
const RETENTION_MIN_ELIGIBLE_USER_WEEKS = 100
const RETENTION_COHORT_WEEKS = 7
const NEW_MODEL_WINDOW_DAYS = 30
const TOP_MODEL_SEGMENT_LIMIT = 9
// The weekly series also colors this many past leaders that fell out of the past 7 days' top models.
const WEEKLY_PAST_LEADER_LIMIT = 2
const WEEKLY_BUCKETS = 20
const QUERY_CACHE_TTL_MS = 5 * 60 * 1000
const QUERY_CACHE_MAX_ENTRIES = 256
const SITE_PRODUCT = "All Users"
// Keep Top Models, Leaderboard, New Models and Market Share on their original population.
export const RANKING_PRODUCT = "Go + Free"
// The Honeycomb backfill through June 20 (W25) used a broader Paid tier. Its Zen and
// all rows cannot distinguish paid inference from BYOK, so retain only Go and Free there.
const SITE_USAGE_SCOPE = `(tier in ('Go', 'go', 'Free', 'free') or
  (tier in ('Zen', 'zen', 'all') and ((grain = 'day' and period_key >= '2026-06-21')
    or (grain = 'week' and period_key >= '2026-W26'))))`
const SITE_TIER_PLACEHOLDERS = DATA_SITE_TIERS.map(() => "?").join(", ")
const LEADERBOARD_CHANGE_MIN_MULTIPLE = 10
const months = ["JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC"] as const

type StatMetricRow = Omit<ModelStatMetric, "updatedAt"> & {
  periodStart: number
  updatedAt: number
}
type ProviderUserRow = { grain: string; periodStart: number; tier: string; provider: string; uniqueUsers: number }
type CountryTotalRow = {
  country: string
  continent: string
  tokens: number
  updatedAt: number
}
export type RetentionMetricRow = {
  tier: string
  cohortDate: string
  updatedAt: number
  provider: string
  model: string
  eligibleUsers: number
  retainedUsers: number
}

type DateWindow = { start: number; end: number; previousStart: number; previousEnd: number }
type Bucket = { start: number; end: number; label: string }
type ModelAggregate = {
  model: string
  provider: string
  sessions: number
  uniqueUsers: number
  inputTokens: number
  outputTokens: number
  reasoningTokens: number
  cacheReadTokens: number
  totalTokens: number
  inputCostMicrocents: number
  outputCostMicrocents: number
  totalCostMicrocents: number
  requests: number
  tpsWeightedSum: number
  tpsWeight: number
  ttfbWeightedSum: number
  ttfbWeight: number
}

type RawRow = Record<string, unknown>
type CachedQuery = { expiresAt: number; value: RawRow[] }

const queryCache = new Map<string, CachedQuery>()

export function getStatsHomeData(): Effect.Effect<StatsHomeData, StatsDataError> {
  return Effect.tryPromise({
    try: async () => {
      const [modelRows, weekRows, retentionRows] = await Promise.all([
        listModelStats("day"),
        listModelStats("week"),
        listRetentionWeekly(),
      ])
      const window = modelRowsWindow(modelRows, "2M")
      const geoRows = window ? await listCountryTotals(window) : []
      return buildStatsHomeData(modelRows, weekRows, geoRows, retentionRows)
    },
    catch: (cause) => new StatsDataError(cause),
  })
}

export function getStatsModelData(
  model: string,
  provider?: string,
): Effect.Effect<StatsModelData | null, StatsDataError> {
  return Effect.tryPromise({
    try: async () => {
      const [modelRows, weekRows, retentionRows] = await Promise.all([
        listModelStats("day"),
        listModelStats("week"),
        listRetentionWeekly(),
      ])
      const normalized = combinedRows(normalizeStatRows(modelRows))
      const resolvedModel = resolveModelName(model, normalized, provider)
      if (!resolvedModel) return null
      const window = modelRowsWindow(modelRows, "2M")
      const resolvedProvider = resolveModelProvider(resolvedModel, normalized, provider)
      const countryRows = window
        ? await listCountryTotals(window, { model: resolvedModel, provider: resolvedProvider })
        : []
      return buildStatsModelData(
        resolvedModel,
        modelRows,
        weekRows,
        countryRows.length === 0 && window && resolvedProvider && resolvedProvider !== "unknown"
          ? await listCountryTotals(window, { model: resolvedModel, provider: "unknown" })
          : countryRows,
        provider,
        retentionRows,
      )
    },
    catch: (cause) => new StatsDataError(cause),
  })
}

export function getStatsLabData(provider: string): Effect.Effect<StatsLabData | null, StatsDataError> {
  return Effect.tryPromise({
    try: async () => {
      const [modelRows, weekRows, userRows] = await Promise.all([
        listModelStats("day"),
        listModelStats("week"),
        listProviderUsers(),
      ])
      return buildStatsLabData(provider, modelRows, weekRows, userRows)
    },
    catch: (cause) => new StatsDataError(cause),
  })
}

// When each model's stats last changed, the same date its page reports as Last-Modified.
export function getStatsModelUpdates() {
  return Effect.tryPromise({
    try: async () =>
      Object.values(
        combinedRows(normalizeStatRows(await listModelStats("day"))).reduce<
          Record<string, { provider: string; model: string; updatedAt: number }>
        >((result, row) => {
          const key = modelKey(row.provider, row.model)
          result[key] = {
            provider: row.provider,
            model: row.model,
            updatedAt: Math.max(result[key]?.updatedAt ?? 0, row.updatedAt),
          }
          return result
        }, {}),
      ),
    catch: (cause) => new StatsDataError(cause),
  })
}

async function listModelStats(grain: StatGrain): Promise<ModelStatMetric[]> {
  return (
    await queryRows(
      `select period_key, updated_at, tier, provider, model, sessions, requests, unique_users, input_tokens,
    output_tokens, reasoning_tokens, cache_read_tokens, total_tokens, input_cost_microcents, output_cost_microcents,
    total_cost_microcents, avg_ttfb_ms, avg_output_tps from model_stat where grain = ? and dataset = 'zen' and client = 'all'
    and source = 'all' and ${SITE_USAGE_SCOPE} and total_tokens > 0 order by period_key`,
      [grain],
    )
  ).map((row) => ({
    periodKey: stringValue(row.period_key),
    updatedAt: dateValue(row.updated_at),
    tier: stringValue(row.tier),
    provider: stringValue(row.provider),
    model: stringValue(row.model),
    sessions: numberValue(row.sessions),
    requests: numberValue(row.requests),
    uniqueUsers: numberValue(row.unique_users),
    inputTokens: numberValue(row.input_tokens),
    outputTokens: numberValue(row.output_tokens),
    reasoningTokens: numberValue(row.reasoning_tokens),
    cacheReadTokens: numberValue(row.cache_read_tokens),
    totalTokens: numberValue(row.total_tokens),
    inputCostMicrocents: numberValue(row.input_cost_microcents),
    outputCostMicrocents: numberValue(row.output_cost_microcents),
    totalCostMicrocents: numberValue(row.total_cost_microcents),
    avgTtfbMs: nullableNumberValue(row.avg_ttfb_ms),
    avgOutputTps: nullableNumberValue(row.avg_output_tps),
  }))
}

// Distinct users per lab. Summing its models' rows would count people who used several models more than once.
async function listProviderUsers(): Promise<ProviderUserRow[]> {
  return (
    await queryRows(
      `select grain, period_key, tier, provider, unique_users from provider_stat where dataset = 'zen'
    and client = 'all' and source = 'all' and ${SITE_USAGE_SCOPE}`,
    )
  ).map((row) => ({
    grain: stringValue(row.grain),
    periodStart: periodKeyTime(stringValue(row.period_key)),
    tier: normalizeTier(stringValue(row.tier)),
    provider: stringValue(row.provider),
    uniqueUsers: numberValue(row.unique_users),
  }))
}

async function listCountryTotals(
  window: DateWindow,
  opts?: { provider?: string; model?: string },
): Promise<CountryTotalRow[]> {
  const scope =
    opts?.model && opts.provider
      ? "and provider = ? and model = ?"
      : opts?.model
        ? "and model = ?"
        : "and provider = 'all' and model = 'all'"
  const params = opts?.model && opts.provider ? [opts.provider, opts.model] : opts?.model ? [opts.model] : []
  return (
    await queryRows(
      `select country, max(continent) as continent, sum(total_tokens) as total_tokens, max(updated_at) as updated_at
    from geo_stat where grain = 'day' and dataset = 'zen' and client = 'all' and source = 'all'
    and tier in (${SITE_TIER_PLACEHOLDERS}) ${scope} and period_key >= ? and period_key < ? group by country`,
      [...DATA_SITE_TIERS, ...params, periodKey(window.start), periodKey(window.end)],
    )
  ).map((row) => ({
    updatedAt: dateValue(row.updated_at).getTime(),
    country: stringValue(row.country) || "ZZ",
    continent: stringValue(row.continent),
    tokens: numberValue(row.total_tokens),
  }))
}

async function listRetentionWeekly(): Promise<RetentionMetricRow[]> {
  try {
    return (
      await queryRows(
        `select cohort_date, tier, updated_at, provider, model, eligible_users, retained_users
      from model_retention where dataset = 'zen' and tier in ('all', 'Go') order by cohort_date`,
      )
    ).map((row) => ({
      cohortDate: stringValue(row.cohort_date),
      tier: stringValue(row.tier),
      updatedAt: dateValue(row.updated_at).getTime(),
      provider: stringValue(row.provider),
      model: stringValue(row.model),
      eligibleUsers: numberValue(row.eligible_users),
      retainedUsers: numberValue(row.retained_users),
    }))
  } catch (cause) {
    if (isMissingRetentionTable(cause)) return []
    throw cause
  }
}

// Only resolved rows are cached: a Worker request cannot await I/O started by another request that has ended.
async function queryRows(query: string, params: string[] = []) {
  const key = JSON.stringify([query, params])
  const cached = queryCache.get(key)
  if (cached && cached.expiresAt > Date.now()) return cached.value
  if (cached) queryCache.delete(key)

  const value = (await new Client({ url: databaseUrl() }).execute(query, params)).rows as RawRow[]
  queryCache.set(key, { expiresAt: Date.now() + QUERY_CACHE_TTL_MS, value })
  if (queryCache.size > QUERY_CACHE_MAX_ENTRIES) queryCache.delete(queryCache.keys().next().value!)
  return value
}

function databaseUrl() {
  return process.env.DATABASE_URL ?? Resource.DataDatabase.url
}

function stringValue(value: unknown) {
  return value == null ? "" : String(value)
}

function numberValue(value: unknown) {
  return Number(value ?? 0)
}

function nullableNumberValue(value: unknown) {
  if (value == null) return null
  const num = Number(value)
  return Number.isFinite(num) ? num : null
}

function dateValue(value: unknown) {
  return value instanceof Date ? value : new Date(stringValue(value))
}

export function getStatsModelsComparisonData(
  models: readonly StatsModelComparisonInput[],
): Effect.Effect<StatsModelComparisonData, StatsDataError> {
  return Effect.tryPromise({
    try: async () => {
      const [rows, weekRows, retentionRows] = await Promise.all([
        listModelStats("day"),
        listModelStats("week"),
        listRetentionWeekly(),
      ])
      const entries = models.map((model) =>
        toComparisonEntry(buildStatsModelData(model.model, rows, weekRows, [], model.provider, retentionRows)),
      )
      const latest = entries
        .map((model) => model?.updatedAt)
        .flatMap((value) => (value ? [dateTime(value)] : []))
        .toSorted((a, b) => b - a)[0]
      return {
        updatedAt: latest === undefined ? null : new Date(latest).toISOString(),
        models: entries,
      }
    },
    catch: (cause) => new StatsDataError(cause),
  })
}

export const getStatsModelComparisonData = (
  firstProvider: string,
  firstModel: string,
  secondProvider: string,
  secondModel: string,
) =>
  getStatsModelsComparisonData([
    { provider: firstProvider, model: firstModel },
    { provider: secondProvider, model: secondModel },
  ])

export function buildStatsHomeData(
  modelRows: ModelStatMetric[],
  weekRows: ModelStatMetric[],
  countryRows: CountryTotalRow[],
  retentionRows: RetentionMetricRow[],
): StatsHomeData {
  const normalized = normalizeStatRows(modelRows)
  if (normalized.length === 0) return emptyStatsHomeData()

  const earliest = Math.min(...normalized.map((row) => row.periodStart))
  const latest = Math.max(...normalized.map((row) => row.periodStart))
  const latestUpdate = Math.max(...normalized.map((row) => row.updatedAt), ...countryRows.map((row) => row.updatedAt))
  const rankWindow = getWindow("1W", earliest, latest)
  const weekly = normalizeStatRows(weekRows)
  const weeks = weekBuckets(latest)

  return {
    updatedAt: new Date(latestUpdate).toISOString(),
    usage: createUsageProductRecord((product) =>
      createRangeRecord((range) =>
        buildUsagePoints(
          normalized,
          product,
          createBuckets(getWindow(range, earliest, latest), range),
          topModels(normalized, product, rankWindow, "tokens"),
          "tokens",
        ),
      ),
    ),
    users: createUsageProductRecord((product) =>
      createRangeRecord((range) =>
        buildUsagePoints(
          normalized,
          product,
          createBuckets(getWindow(range, earliest, latest), range),
          topModels(normalized, product, rankWindow, "users"),
          "users",
        ),
      ),
    ),
    leaderboard: createUsageProductRecord((product) =>
      createRangeRecord((range) =>
        // Today is still partial, so the one-day leaderboard ranks yesterday.
        buildLeaderboard(
          normalized,
          product,
          range === "1D"
            ? getWindow("1D", earliest, Math.max(earliest, latest - DAY_MS))
            : getWindow("1W", earliest, latest),
        ),
      ),
    ),
    market: createRangeRecord((range) =>
      buildMarketShare(normalized, RANKING_PRODUCT, createBuckets(getWindow(range, earliest, latest), range)),
    ),
    weekly: {
      usage: buildWeeklyPoints(normalized, weekly, weeks, rankWindow, RANKING_PRODUCT, "tokens"),
      users: buildWeeklyPoints(normalized, weekly, weeks, rankWindow, SITE_PRODUCT, "users"),
      market: buildMarketShare(weekly, RANKING_PRODUCT, weeks),
    },
    tokenCost: createUsageProductRecord((product) =>
      buildTokenCost(normalized, product, getWindow("1W", earliest, latest)),
    ),
    cacheRatio: createUsageProductRecord((product) =>
      buildCacheRatio(normalized, product, getWindow("1W", earliest, latest)),
    ),
    sessionCost: createUsageProductRecord((product) =>
      buildSessionCost(normalized, product, getWindow("1W", earliest, latest)),
    ),
    speed: buildModelSpeed(normalized, rankWindow),
    retention: buildRetentionEntries(retentionRows)
      .filter((item) => item.rank !== null)
      .slice(0, RETENTION_MODEL_LIMIT),
    country: buildCountryStats(countryRows),
    newModels: buildNewModelCandidates(normalized, weekly, latest),
  }
}

function buildNewModelCandidates(
  rows: StatMetricRow[],
  weekRows: StatMetricRow[],
  latest: number,
): NewModelCandidate[] {
  const productRows = rowsForProduct(rows, RANKING_PRODUCT, -Infinity, latest + DAY_MS).filter(
    (row) => row.totalTokens > 0,
  )
  const firstSeen = productRows.reduce<Map<string, number>>((result, row) => {
    result.set(row.model, Math.min(result.get(row.model) ?? row.periodStart, row.periodStart))
    return result
  }, new Map())
  const start = latest - (NEW_MODEL_WINDOW_DAYS - 1) * DAY_MS
  const days = Array.from({ length: NEW_MODEL_WINDOW_DAYS }, (_, index) => start + index * DAY_MS)
  const recentRows = productRows.filter((row) => row.periodStart >= start)
  const recentWeekRows = rowsForProduct(weekRows, RANKING_PRODUCT, start - 6 * DAY_MS, latest + DAY_MS)
  const tokensByDay = new Map(
    days.map((day) => [
      day,
      aggregateByModelName(recentRows.filter((row) => row.periodStart === day)).map((item) => item.totalTokens),
    ]),
  )
  return aggregateByModelName(recentRows)
    .map((item) => {
      const modelRows = productRows.filter((row) => row.model === item.model && row.periodStart >= start)
      const first = firstSeen.get(item.model) ?? start
      const daily = days
        .filter((day) => day >= first)
        .map((day) => {
          const aggregate = combineRowsForModel(
            item.model,
            modelRows.filter((row) => row.periodStart === day),
          )
          const dayTokens = tokensByDay.get(day) ?? []
          const dayTotal = dayTokens.reduce((sum, tokens) => sum + tokens, 0)
          return {
            date: periodKey(day),
            tokens: aggregate.totalTokens,
            users: aggregate.uniqueUsers,
            sessions: aggregate.sessions,
            share: dayTotal > 0 ? aggregate.totalTokens / dayTotal : 0,
            rank: dayTokens.filter((tokens) => tokens > aggregate.totalTokens).length + 1,
          }
        })
      return {
        model: item.model,
        provider: item.provider,
        author: formatProvider(item.provider),
        firstSeen: periodKey(first),
        tokens: item.totalTokens,
        sessions: item.sessions,
        peakUsers: Math.max(0, ...daily.map((day) => day.users)),
        daily,
        weekly: [...new Set(recentWeekRows.map((row) => row.periodStart))]
          .toSorted((a, b) => a - b)
          .map((week) => ({
            week: periodKey(week),
            users: combineRowsForModel(
              item.model,
              recentWeekRows.filter((row) => row.model === item.model && row.periodStart === week),
            ).uniqueUsers,
          }))
          .filter((week) => week.users > 0),
      }
    })
    .toSorted((a, b) => b.tokens - a.tokens || a.model.localeCompare(b.model))
}

export function buildStatsModelData(
  modelParam: string,
  modelRows: ModelStatMetric[],
  weekRows: ModelStatMetric[],
  countryRows: CountryTotalRow[],
  providerParam?: string,
  retentionRows: RetentionMetricRow[] = [],
): StatsModelData | null {
  const normalized = combinedRows(normalizeStatRows(modelRows))
  if (normalized.length === 0) return null

  const model = resolveModelName(modelParam, normalized, providerParam)
  if (!model) return null

  const modelScopedRows = normalized.filter((row) => row.model === model)
  const earliest = Math.min(...normalized.map((row) => row.periodStart))
  const latest = Math.max(...normalized.map((row) => row.periodStart))
  const latestUpdate = Math.max(...modelScopedRows.map((row) => row.updatedAt))
  const window = getWindow("2M", earliest, latest)
  const rankWindow = getWindow("1W", earliest, latest)
  const currentRows = rowsForProduct(modelScopedRows, SITE_PRODUCT, window.start, window.end)
  const previousRows = rowsForProduct(modelScopedRows, SITE_PRODUCT, window.previousStart, window.previousEnd)
  const current = combineRowsForModel(model, currentRows)
  const previous = combineRowsForModel(model, previousRows)
  const rankPeers = aggregateByModelName(rowsForProduct(normalized, SITE_PRODUCT, rankWindow.start, rankWindow.end))
    .filter((item) => item.totalTokens > 0)
    .toSorted((a, b) => b.totalTokens - a.totalTokens || a.model.localeCompare(b.model))
  const previousRankPeers = aggregateByModelName(
    rowsForProduct(normalized, SITE_PRODUCT, rankWindow.previousStart, rankWindow.previousEnd),
  )
    .filter((item) => item.totalTokens > 0)
    .toSorted((a, b) => b.totalTokens - a.totalTokens || a.model.localeCompare(b.model))
  const windowPeers = aggregateByModelName(rowsForProduct(normalized, SITE_PRODUCT, window.start, window.end))
    .filter((item) => item.totalTokens > 0)
    .toSorted((a, b) => b.totalTokens - a.totalTokens || a.model.localeCompare(b.model))
  const rankIndex = rankPeers.findIndex((item) => item.model === model)
  const rank = rankIndex >= 0 ? rankIndex + 1 : null
  const previousRankIndex = previousRankPeers.findIndex((item) => item.model === model)
  const peerRank = rankIndex >= 0 ? rankIndex + 1 : 1
  const totalTokens = windowPeers.reduce((sum, item) => sum + item.totalTokens, 0)
  const peerTokens = rankPeers.reduce((sum, item) => sum + item.totalTokens, 0)
  const weeklyRetention = buildRetentionEntries(retentionRows).find((item) => item.model === model) ?? null

  return {
    updatedAt: Number.isFinite(latestUpdate) ? new Date(latestUpdate).toISOString() : null,
    model,
    slug: modelSlug(model),
    provider: current.provider,
    author: formatProvider(current.provider),
    rank,
    previousRank: previousRankIndex >= 0 ? previousRankIndex + 1 : null,
    totalModels: windowPeers.length,
    tokenShare: totalTokens > 0 ? round((current.totalTokens / totalTokens) * 100, 2) : 0,
    tokenChange: percentChange(current.totalTokens, previous.totalTokens),
    weeklyRetention,
    totals: {
      sessions: current.sessions,
      uniqueUsers: current.uniqueUsers,
      tokens: current.totalTokens,
      cost: round(microcentsToDollars(current.totalCostMicrocents), 2),
      tokensPerSession: current.sessions > 0 ? Math.round(current.totalTokens / current.sessions) : 0,
      costPerSession:
        current.sessions > 0 ? round(microcentsToDollars(current.totalCostMicrocents) / current.sessions, 4) : 0,
      costPerMillion: costPerMillion(current.totalCostMicrocents, current.totalTokens),
      cacheRatio:
        current.inputTokens + current.cacheReadTokens > 0
          ? round((current.cacheReadTokens / (current.inputTokens + current.cacheReadTokens)) * 100, 1)
          : 0,
    },
    usage: buildModelUsage(currentRows, createBuckets(window, "2M")),
    weeklyUsage: buildModelUsage(
      normalizeStatRows(weekRows).filter((row) => row.model === model),
      weekBuckets(latest),
    ),
    tokenMix: buildModelTokenMix(current),
    country: buildCountryStats(countryRows),
    peers: buildModelPeers(rankPeers, peerRank, peerTokens),
  }
}

export function buildStatsLabData(
  providerParam: string,
  modelRows: ModelStatMetric[],
  weekRows: ModelStatMetric[],
  userRows: ProviderUserRow[],
): StatsLabData | null {
  const normalized = combinedRows(normalizeStatRows(modelRows))
  if (normalized.length === 0) return null

  const provider = resolveProviderName(providerParam, normalized)
  if (!provider) return null

  const providerRows = normalized.filter((row) => providerMatches(row.provider, provider))
  if (providerRows.length === 0) return null
  const providerUsers = userRows.filter((row) => providerMatches(row.provider, provider))

  const earliest = Math.min(...normalized.map((row) => row.periodStart))
  const latest = Math.max(...normalized.map((row) => row.periodStart))
  const latestUpdate = Math.max(...providerRows.map((row) => row.updatedAt))
  const window = getWindow("2M", earliest, latest)
  const currentRows = rowsForProduct(providerRows, SITE_PRODUCT, window.start, window.end)
  const previousRows = rowsForProduct(providerRows, SITE_PRODUCT, window.previousStart, window.previousEnd)
  const current = combineRowsForModel("", currentRows)
  const previous = combineRowsForModel("", previousRows)
  const allCurrent = aggregateByModel(rowsForProduct(normalized, SITE_PRODUCT, window.start, window.end))
  const totalTokens = allCurrent.reduce((sum, item) => sum + item.totalTokens, 0)
  const models = aggregateByModel(currentRows)
    .filter((item) => item.totalTokens > 0)
    .toSorted((a, b) => b.totalTokens - a.totalTokens || a.model.localeCompare(b.model))

  return {
    updatedAt: Number.isFinite(latestUpdate) ? new Date(latestUpdate).toISOString() : null,
    provider,
    author: formatProvider(provider),
    tokenShare: totalTokens > 0 ? round((current.totalTokens / totalTokens) * 100, 2) : 0,
    tokenChange: percentChange(current.totalTokens, previous.totalTokens),
    totals: {
      sessions: current.sessions,
      tokens: current.totalTokens,
      models: models.length,
    },
    usage: buildModelUsage(
      currentRows,
      createBuckets(window, "2M"),
      providerUsers.filter((row) => row.grain === "day"),
    ),
    weeklyUsage: buildModelUsage(
      normalizeStatRows(weekRows).filter((row) => providerMatches(row.provider, provider)),
      weekBuckets(latest),
      providerUsers.filter((row) => row.grain === "week"),
    ),
    models: models.map((item) => ({
      model: item.model,
      provider: item.provider,
      author: formatProvider(item.provider),
      tokens: item.totalTokens,
      share: current.totalTokens > 0 ? round((item.totalTokens / current.totalTokens) * 100, 2) : 0,
      slug: modelSlug(item.model),
    })),
  }
}

function toComparisonEntry(data: StatsModelData | null): StatsModelComparisonEntry | null {
  if (!data) return null
  return {
    updatedAt: data.updatedAt,
    model: data.model,
    slug: data.slug,
    provider: data.provider,
    author: data.author,
    rank: data.rank,
    previousRank: data.previousRank,
    totalModels: data.totalModels,
    tokenShare: data.tokenShare,
    tokenChange: data.tokenChange,
    weeklyRetention: data.weeklyRetention,
    totals: data.totals,
    usage: data.usage,
    weeklyUsage: data.weeklyUsage,
  }
}

function emptyStatsHomeData(): StatsHomeData {
  return {
    updatedAt: null,
    usage: createUsageProductRecord(() => createRangeRecord(() => [])),
    users: createUsageProductRecord(() => createRangeRecord(() => [])),
    leaderboard: createUsageProductRecord(() => createRangeRecord(() => [])),
    market: createRangeRecord(() => []),
    weekly: { usage: [], users: [], market: [] },
    tokenCost: createUsageProductRecord(() => []),
    cacheRatio: createUsageProductRecord(() => []),
    sessionCost: createUsageProductRecord(() => []),
    speed: [],
    retention: [],
    country: [],
    newModels: [],
  }
}

export function buildRetentionEntries(rows: RetentionMetricRow[]): RetentionEntry[] {
  const cohortDates = [...new Set(rows.map((row) => row.cohortDate))].toSorted().slice(-RETENTION_COHORT_WEEKS)
  // A cohort is replaced atomically. Until its first combined sync, keep its old Go result.
  const combined = new Set(rows.filter((row) => row.tier === "all").map((row) => row.cohortDate))
  const aggregate = rows
    .filter((row) => cohortDates.includes(row.cohortDate) && row.tier === (combined.has(row.cohortDate) ? "all" : "Go"))
    .reduce<Map<string, Omit<RetentionEntry, "author" | "rate" | "rank">>>((result, row) => {
      const current = result.get(row.model)
      result.set(row.model, {
        model: row.model,
        provider: current?.provider ?? row.provider,
        eligibleUserWeeks: (current?.eligibleUserWeeks ?? 0) + row.eligibleUsers,
        retainedUserWeeks: (current?.retainedUserWeeks ?? 0) + row.retainedUsers,
      })
      return result
    }, new Map())
  const entries = [...aggregate.values()].map((item) => ({
    ...item,
    author: formatProvider(item.provider),
    rate: item.eligibleUserWeeks > 0 ? round((item.retainedUserWeeks / item.eligibleUserWeeks) * 100, 1) : 0,
  }))
  const ranks = new Map(
    entries
      .filter((item) => item.eligibleUserWeeks >= RETENTION_MIN_ELIGIBLE_USER_WEEKS)
      .toSorted(
        (a, b) => b.rate - a.rate || b.eligibleUserWeeks - a.eligibleUserWeeks || a.model.localeCompare(b.model),
      )
      .map((item, index) => [item.model, index + 1]),
  )
  return entries
    .map((item) => ({ ...item, rank: ranks.get(item.model) ?? null }))
    .toSorted((a, b) => (a.rank ?? Number.MAX_SAFE_INTEGER) - (b.rank ?? Number.MAX_SAFE_INTEGER))
}

// Daily and weekly series stack the same models in the same order, ranked by the past 7 days.
function topModels(rows: StatMetricRow[], product: UsageProduct, rankWindow: DateWindow, metric: "tokens" | "users") {
  return aggregateByModelName(rowsForProduct(rows, product, rankWindow.start, rankWindow.end))
    .toSorted((a, b) => modelUsageValue(b, metric) - modelUsageValue(a, metric))
    .slice(0, TOP_MODEL_SEGMENT_LIMIT)
    .map((item) => item.model)
}

// The weekly series reaches back 20 weeks, so the biggest models over that span keep their own color too.
function buildWeeklyPoints(
  daily: StatMetricRow[],
  weekly: StatMetricRow[],
  weeks: Bucket[],
  rankWindow: DateWindow,
  product: UsageProduct,
  metric: "tokens" | "users",
) {
  const current = topModels(daily, product, rankWindow, metric)
  const leaders = aggregateByModelName(rowsForProduct(weekly, product, weeks[0]!.start, weeks.at(-1)!.end))
    .toSorted((a, b) => modelUsageValue(b, metric) - modelUsageValue(a, metric))
    .map((item) => item.model)
    .filter((model) => !current.includes(model))
  return buildUsagePoints(weekly, product, weeks, [...current, ...leaders.slice(0, WEEKLY_PAST_LEADER_LIMIT)], metric)
}

function buildUsagePoints(
  rows: StatMetricRow[],
  product: UsageProduct,
  buckets: Bucket[],
  modelOrder: string[],
  metric: "tokens" | "users",
) {
  return buckets.map((bucket) => {
    const bucketRows = aggregateByModelName(rowsForProduct(rows, product, bucket.start, bucket.end))
    const byModel = new Map(bucketRows.map((item) => [item.model, modelUsageValue(item, metric)]))
    const segments = modelOrder.map((model) => ({ model, value: byModel.get(model) ?? 0 }))
    const knownValue = segments.reduce((sum, item) => sum + item.value, 0)
    const totalValue = bucketRows.reduce((sum, item) => sum + modelUsageValue(item, metric), 0)
    return {
      date: bucket.label,
      ...bucketDates(bucket),
      segments: [
        ...segments.map((item) => ({ model: item.model, value: usagePointValue(item.value, metric) })),
        { model: "Other", value: usagePointValue(Math.max(totalValue - knownValue, 0), metric) },
      ],
    }
  })
}

function modelUsageValue(item: ModelAggregate, metric: "tokens" | "users") {
  if (metric === "users") return item.uniqueUsers
  return item.totalTokens
}

function usagePointValue(value: number, metric: "tokens" | "users") {
  if (metric === "users") return value
  return round(value / 1_000_000_000_000, 4)
}

function buildLeaderboard(rows: StatMetricRow[], product: UsageProduct, rankWindow: DateWindow) {
  const previous = new Map(
    aggregateByModelName(rowsForProduct(rows, product, rankWindow.previousStart, rankWindow.previousEnd)).map(
      (item) => [item.model, item.totalTokens],
    ),
  )

  return aggregateByModelName(rowsForProduct(rows, product, rankWindow.start, rankWindow.end))
    .toSorted((a, b) => b.totalTokens - a.totalTokens || a.model.localeCompare(b.model))
    .slice(0, 18)
    .map((item, index) => ({
      model: item.model,
      provider: item.provider,
      author: formatProvider(item.provider),
      tokens: Math.round(item.totalTokens / 1_000_000_000),
      change: leaderboardChange(item.totalTokens, previous.get(item.model) ?? 0),
      rank: index + 1,
    }))
}

function buildMarketShare(rows: StatMetricRow[], product: UsageProduct, buckets: Bucket[]) {
  const providerOrder = aggregateByProvider(rowsForProduct(rows, product, buckets[0].start, buckets.at(-1)!.end))
    .filter((item) => item.provider !== "unknown")
    .toSorted((a, b) => b.tokens - a.tokens || a.provider.localeCompare(b.provider))
    .slice(0, 8)
    .map((item) => item.provider)

  return buckets.flatMap((bucket) => {
    const total = aggregateByProvider(rowsForProduct(rows, product, bucket.start, bucket.end))
    const totalTokens = total.reduce((sum, item) => sum + item.tokens, 0)
    if (totalTokens === 0) return []

    const byProvider = new Map(total.map((item) => [item.provider, item.tokens]))
    const authors = providerOrder.map((provider) => ({ provider, tokens: byProvider.get(provider) ?? 0 }))
    const knownTokens = authors.reduce((sum, item) => sum + item.tokens, 0)
    const withOther = [...authors, { provider: "Other", tokens: Math.max(totalTokens - knownTokens, 0) }].filter(
      (item) => item.tokens > 0,
    )

    return [
      {
        date: bucket.label,
        ...bucketDates(bucket),
        total: round(totalTokens / 1_000_000_000_000, 6),
        authors: withOther.map((item) => ({
          author: item.provider === "Other" ? "Other" : formatProvider(item.provider),
          share: round((item.tokens / totalTokens) * 100, 1),
          tokens: round(item.tokens / 1_000_000_000_000, 6),
        })),
      },
    ]
  })
}

function buildCountryStats(rows: CountryTotalRow[]) {
  const countries = rows
    .filter((item) => item.tokens > 0 && item.country !== "AQ")
    .toSorted((a, b) => b.tokens - a.tokens)
  const totalTokens = countries.reduce((sum, item) => sum + item.tokens, 0)
  if (totalTokens === 0) return []

  return countries.map((item, index) => ({
    country: item.country,
    continent: item.continent,
    tokens: round(item.tokens / 1_000_000_000_000, 4),
    share: round((item.tokens / totalTokens) * 100, 1),
    rank: index + 1,
  }))
}

function buildTokenCost(rows: StatMetricRow[], product: UsageProduct, window: DateWindow) {
  return topModelsByUsage(rows, product, window)
    .flatMap((item) => {
      const total = costPerMillion(item.totalCostMicrocents, item.totalTokens)
      return [
        {
          model: item.model,
          total,
          input: costPerMillion(item.inputCostMicrocents, item.inputTokens),
          output: costPerMillion(item.outputCostMicrocents, item.outputTokens + item.reasoningTokens),
          cached: costPerMillion(item.inputCostMicrocents, item.inputTokens + item.cacheReadTokens),
        },
      ]
    })
    .toSorted((a, b) => a.total - b.total)
}

function buildCacheRatio(rows: StatMetricRow[], product: UsageProduct, window: DateWindow) {
  return topModelsByUsage(rows, product, window)
    .flatMap((item) => {
      const total = item.inputTokens + item.cacheReadTokens
      if (total === 0) return []
      return [
        {
          model: item.model,
          ratio: round((item.cacheReadTokens / total) * 100, 1),
          cached: round(item.cacheReadTokens / 1_000_000_000, 1),
          uncached: round(item.inputTokens / 1_000_000_000, 1),
          total: round(total / 1_000_000_000, 1),
        },
      ]
    })
    .toSorted((a, b) => b.ratio - a.ratio || b.cached - a.cached)
}

function buildSessionCost(rows: StatMetricRow[], product: UsageProduct, window: DateWindow) {
  return topModelsByUsage(rows, product, window)
    .flatMap((item) => {
      if (item.sessions === 0) return []
      const cost = round(microcentsToDollars(item.totalCostMicrocents) / item.sessions, 4)
      if (cost === 0) return []
      return [{ model: item.model, cost, tokens: Math.round(item.totalTokens / item.sessions) }]
    })
    .toSorted((a, b) => a.cost - b.cost)
}

const SPEED_MIN_REQUESTS = 1_000

// Rank only after choosing a metric and weights filter. A low-volume model can lead either chart.
function buildModelSpeed(rows: StatMetricRow[], window: DateWindow): SpeedEntry[] {
  const recent = rowsForProduct(rows, SITE_PRODUCT, window.start, window.end)
  return aggregateByModel(recent).flatMap((item) => {
    if (item.requests < SPEED_MIN_REQUESTS || item.tpsWeight <= 0 || item.ttfbWeight <= 0) return []
    const tps = round(item.tpsWeightedSum / item.tpsWeight, 1)
    const ttfbMs = Math.round(item.ttfbWeightedSum / item.ttfbWeight)
    if (tps <= 0 || ttfbMs <= 0) return []
    return [{ model: item.model, provider: item.provider, author: formatProvider(item.provider), tps, ttfbMs }]
  })
}

function topModelsByUsage(rows: StatMetricRow[], product: UsageProduct, window: DateWindow) {
  return aggregateByModel(rowsForProduct(rows, product, window.start, window.end))
    .toSorted((a, b) => b.totalTokens - a.totalTokens)
    .slice(0, METRIC_MODEL_LIMIT)
}

function buildModelUsage(
  rows: StatMetricRow[],
  buckets: Bucket[],
  userRows: { periodStart: number; tier: string; uniqueUsers: number }[] = rows,
) {
  return buckets.map((bucket) => {
    const aggregate = combineRowsForModel("", rowsForProduct(rows, SITE_PRODUCT, bucket.start, bucket.end))
    return {
      date: bucket.label,
      ...bucketDates(bucket),
      tokens: aggregate.totalTokens,
      users: rowsForProduct(userRows, SITE_PRODUCT, bucket.start, bucket.end).reduce(
        (sum, row) => sum + row.uniqueUsers,
        0,
      ),
      sessions: aggregate.sessions,
      cost: round(microcentsToDollars(aggregate.totalCostMicrocents), 2),
    }
  })
}

function buildModelTokenMix(aggregate: ModelAggregate): ModelMixEntry[] {
  const items = [
    { label: "Input", tokens: aggregate.inputTokens },
    { label: "Output", tokens: aggregate.outputTokens },
    { label: "Reasoning", tokens: aggregate.reasoningTokens },
    { label: "Cached", tokens: aggregate.cacheReadTokens },
  ].filter((item) => item.tokens > 0)
  const total = items.reduce((sum, item) => sum + item.tokens, 0)
  if (total === 0) return []
  return items.map((item) => ({ ...item, share: round((item.tokens / total) * 100, 1) }))
}

function buildModelPeers(peers: ModelAggregate[], rank: number, totalTokens: number): ModelPeerEntry[] {
  const start = Math.max(0, Math.min(rank - 5, Math.max(peers.length - 10, 0)))
  return peers.slice(start, start + 10).map((item, index) => ({
    model: item.model,
    provider: item.provider,
    author: formatProvider(item.provider),
    rank: start + index + 1,
    tokens: item.totalTokens,
    share: totalTokens > 0 ? round((item.totalTokens / totalTokens) * 100, 2) : 0,
    slug: modelSlug(item.model),
  }))
}

function rowsForProduct<T extends { periodStart: number; tier: string }>(
  rows: T[],
  product: UsageProduct,
  start: number,
  end: number,
) {
  const windowRows = rows.filter((row) => row.periodStart >= start && row.periodStart < end)
  if (product === "Go + Free") return windowRows.filter((row) => row.tier === "Go" || row.tier === "Free")
  return product === "All Users" ? combinedRows(windowRows) : windowRows.filter((row) => row.tier === product)
}

// Prefer the cross-tier distinct counts, falling back per period for legacy rows.
function combinedRows<T extends { periodStart: number; tier: string }>(rows: T[]) {
  const combined = new Set(rows.filter((row) => row.tier === "all").map((row) => row.periodStart))
  return rows.filter((row) => (combined.has(row.periodStart) ? row.tier === "all" : DATA_SITE_TIERS.includes(row.tier)))
}

function aggregateByModel(rows: StatMetricRow[]) {
  return Object.values(
    rows.reduce<Record<string, ModelAggregate>>((result, row) => {
      const key = modelKey(row.provider, row.model)
      result[key] = combineModelAggregate(result[key], row)
      return result
    }, {}),
  )
}

function aggregateByModelName(rows: StatMetricRow[]) {
  return Object.values(
    rows.reduce<Record<string, ModelAggregate>>((result, row) => {
      result[row.model] = combineModelAggregate(result[row.model], row)
      return result
    }, {}),
  )
}

function aggregateByProvider(rows: { provider: string; totalTokens: number }[]) {
  return Object.values(
    rows.reduce<Record<string, { provider: string; tokens: number }>>((result, row) => {
      result[row.provider] = {
        provider: row.provider,
        tokens: (result[row.provider]?.tokens ?? 0) + row.totalTokens,
      }
      return result
    }, {}),
  )
}

function combineRowsForModel(model: string, rows: StatMetricRow[]): ModelAggregate {
  const aggregate = rows.reduce<ModelAggregate | undefined>(
    (result, row) => combineModelAggregate(result, row),
    undefined,
  )
  if (aggregate) return { ...aggregate, model: model || aggregate.model }
  return {
    model,
    provider: "unknown",
    sessions: 0,
    uniqueUsers: 0,
    inputTokens: 0,
    outputTokens: 0,
    reasoningTokens: 0,
    cacheReadTokens: 0,
    totalTokens: 0,
    inputCostMicrocents: 0,
    outputCostMicrocents: 0,
    totalCostMicrocents: 0,
    requests: 0,
    tpsWeightedSum: 0,
    tpsWeight: 0,
    ttfbWeightedSum: 0,
    ttfbWeight: 0,
  }
}

function combineModelAggregate(current: ModelAggregate | undefined, row: StatMetricRow): ModelAggregate {
  const rowRequests = row.requests ?? 0
  const weight = rowRequests > 0 ? rowRequests : Math.max(row.sessions, 1)
  const hasTps = row.avgOutputTps != null && row.avgOutputTps > 0
  const hasTtfb = row.avgTtfbMs != null && row.avgTtfbMs > 0
  return {
    model: row.model,
    provider: row.provider,
    sessions: (current?.sessions ?? 0) + row.sessions,
    uniqueUsers: (current?.uniqueUsers ?? 0) + row.uniqueUsers,
    inputTokens: (current?.inputTokens ?? 0) + row.inputTokens,
    outputTokens: (current?.outputTokens ?? 0) + row.outputTokens,
    reasoningTokens: (current?.reasoningTokens ?? 0) + row.reasoningTokens,
    cacheReadTokens: (current?.cacheReadTokens ?? 0) + row.cacheReadTokens,
    totalTokens: (current?.totalTokens ?? 0) + row.totalTokens,
    inputCostMicrocents: (current?.inputCostMicrocents ?? 0) + row.inputCostMicrocents,
    outputCostMicrocents: (current?.outputCostMicrocents ?? 0) + row.outputCostMicrocents,
    totalCostMicrocents: (current?.totalCostMicrocents ?? 0) + row.totalCostMicrocents,
    requests: (current?.requests ?? 0) + rowRequests,
    tpsWeightedSum: (current?.tpsWeightedSum ?? 0) + (hasTps ? row.avgOutputTps! * weight : 0),
    tpsWeight: (current?.tpsWeight ?? 0) + (hasTps ? weight : 0),
    ttfbWeightedSum: (current?.ttfbWeightedSum ?? 0) + (hasTtfb ? row.avgTtfbMs! * weight : 0),
    ttfbWeight: (current?.ttfbWeight ?? 0) + (hasTtfb ? weight : 0),
  }
}

function getWindow(range: UsageRange, earliest: number, latest: number): DateWindow {
  const end = latest + DAY_MS
  const start = Math.max(
    earliest,
    range === "1D"
      ? latest
      : range === "1W"
        ? latest - 6 * DAY_MS
        : range === "2W"
          ? latest - 13 * DAY_MS
          : range === "1M"
            ? latest - 27 * DAY_MS
            : range === "2M"
              ? latest - 55 * DAY_MS
              : range === "3M"
                ? latest - 89 * DAY_MS
                : range === "YTD"
                  ? Date.UTC(new Date(latest).getUTCFullYear(), 0, 1)
                  : earliest,
  )
  const duration = end - start
  return { start, end, previousStart: start - duration, previousEnd: start }
}

function createBuckets(window: DateWindow, range: UsageRange): Bucket[] {
  const span = Math.max(window.end - window.start, DAY_MS)
  const count =
    range === "1D"
      ? 1
      : range === "1W" || range === "2W" || range === "1M" || range === "2M" || range === "3M"
        ? Math.ceil(span / DAY_MS)
        : Math.max(1, Math.min(7, Math.ceil(span / DAY_MS)))
  const size = span / count
  return Array.from({ length: count }, (_, index) => {
    const start = window.start + index * size
    const end = index === count - 1 ? window.end : window.start + (index + 1) * size
    return { start, end, label: formatBucketLabel(start, end, range) }
  })
}

// The last 20 ISO weeks, the current one ending at the latest day.
function weekBuckets(latest: number): Bucket[] {
  const current = startOfIsoWeek(new Date(latest)).getTime()
  return Array.from({ length: WEEKLY_BUCKETS }, (_, index) => {
    const start = current - (WEEKLY_BUCKETS - 1 - index) * 7 * DAY_MS
    const end = Math.min(start + 7 * DAY_MS, latest + DAY_MS)
    return { start, end, label: `${formatDay(start)} - ${formatDay(end - DAY_MS)}` }
  })
}

// A bucket's first and last day, inclusive.
function bucketDates(bucket: Bucket) {
  return { start: periodKey(bucket.start), end: periodKey(bucket.end - DAY_MS) }
}

function createUsageProductRecord<T>(value: (product: UsageProduct) => T): Record<UsageProduct, T> {
  return {
    "All Users": value("All Users"),
    "Go + Free": value("Go + Free"),
    Zen: value("Zen"),
    Go: value("Go"),
    Enterprise: value("Enterprise"),
  }
}

function createRangeRecord<T>(value: (range: UsageRange) => T): Record<UsageRange, T> {
  return {
    "1D": value("1D"),
    "1W": value("1W"),
    "2W": value("2W"),
    "1M": value("1M"),
    "2M": value("2M"),
    "3M": value("3M"),
    YTD: value("YTD"),
    ALL: value("ALL"),
  }
}

export function normalizeStatRows(rows: ModelStatMetric[]) {
  const current = new Set(
    rows
      .filter((row) => row.provider !== "unknown" && !RETIRED_STAT_PROVIDERS.includes(row.provider.toLowerCase()))
      .map((row) => [row.periodKey, normalizeTier(row.tier), row.model.toLowerCase(), row.provider].join("\u0000")),
  )
  // Before cleanup finishes, an old unknown row may coexist with the lab row.
  // Only suppress it when the known fallback identifies that same lab.
  return rows
    .filter(
      (row) =>
        row.provider !== "unknown" ||
        !current.has(
          [
            row.periodKey,
            normalizeTier(row.tier),
            row.model.toLowerCase(),
            statProvider(row.model, "", "unknown"),
          ].join("\u0000"),
        ),
    )
    .flatMap(normalizeStatRow)
}

function normalizeStatRow(row: ModelStatMetric): StatMetricRow[] {
  // Ignore stale zero-token rows (e.g. pre-routing rejections) so they never resolve to empty pages.
  if (row.totalTokens <= 0) return []
  const periodStart = periodKeyTime(row.periodKey)
  const updatedAt = dateTime(row.updatedAt)
  if (!Number.isFinite(periodStart) || !Number.isFinite(updatedAt)) return []
  return [
    {
      ...row,
      periodStart,
      updatedAt,
      tier: normalizeTier(row.tier),
      provider:
        row.provider === "unknown" || RETIRED_STAT_PROVIDERS.includes(row.provider.toLowerCase())
          ? statProvider(row.model, undefined, row.provider) || "unknown"
          : row.provider,
      model: row.model || "unknown",
    },
  ]
}

function modelRowsWindow(rows: ModelStatMetric[], range: UsageRange): DateWindow | undefined {
  const periods = rows.map((row) => periodKeyTime(row.periodKey)).filter(Number.isFinite)
  if (periods.length === 0) return undefined
  return getWindow(range, Math.min(...periods), Math.max(...periods))
}

function dateTime(value: Date | string) {
  return (value instanceof Date ? value : new Date(value)).getTime()
}

function periodKey(value: number) {
  return new Date(value).toISOString().slice(0, 10)
}

function periodKeyTime(value: string) {
  const week = /^(\d{4})-W(\d{2})$/.exec(value)
  // ISO week 1 is the week with January 4 in it.
  if (week)
    return startOfIsoWeek(new Date(Date.UTC(Number(week[1]), 0, 4))).getTime() + (Number(week[2]) - 1) * 7 * DAY_MS
  const match = /^(\d{4})-(\d{2})-(\d{2})$/.exec(value)
  if (!match) return Number.NaN
  return Date.UTC(Number(match[1]), Number(match[2]) - 1, Number(match[3]))
}

function formatBucketLabel(start: number, _end: number, range: UsageRange) {
  const date = new Date(start)
  if (range === "YTD") return months[date.getUTCMonth()]
  if (range === "ALL")
    return date.getUTCFullYear() === new Date().getUTCFullYear()
      ? months[date.getUTCMonth()]
      : String(date.getUTCFullYear())
  return formatDay(start)
}

function formatDay(value: number) {
  const date = new Date(value)
  return `${months[date.getUTCMonth()]} ${date.getUTCDate()}`
}

const knownProviders = new Map([
  ["anthropic", "Anthropic"],
  ["deepseek", "DeepSeek"],
  ["google", "Google"],
  ["minimax", "MiniMax"],
  ["meta", "Meta"],
  ["moonshot", "Moonshot"],
  ["moonshotai", "Moonshot"],
  ["nvidia", "NVIDIA"],
  ["opencode", "opencode"],
  ["openai", "OpenAI"],
  ["qwen", "Qwen"],
  ["tencent", "Tencent"],
  ["thinkingmachines", "Thinking Machines"],
  ["xai", "xAI"],
  ["xiaomi", "Xiaomi"],
  ["zhipu", "Zhipu"],
  ["zhipuai", "Zhipu"],
])

function formatProvider(provider: string) {
  const normalized = provider.toLowerCase().replace(/[^a-z0-9]/g, "")
  return (
    knownProviders.get(normalized) ?? provider.replace(/[-_]/g, " ").replace(/\b\w/g, (letter) => letter.toUpperCase())
  )
}

function resolveModelName(modelParam: string, rows: StatMetricRow[], providerParam?: string) {
  const input = modelParam.trim()
  if (!input) return undefined
  const normalizedInput = input.toLowerCase()
  const inputSlug = modelSlug(input)
  const candidates = providerParam
    ? aggregateByModel(rows).filter((item) => providerMatches(item.provider, providerParam))
    : aggregateByModelName(rows)
  return candidates
    .filter((item) => item.model.toLowerCase() === normalizedInput || modelSlug(item.model) === inputSlug)
    .toSorted((a, b) => b.totalTokens - a.totalTokens || a.model.localeCompare(b.model))[0]?.model
}

function resolveModelProvider(model: string, rows: StatMetricRow[], providerParam?: string) {
  return aggregateByModel(rows)
    .filter((item) => item.model === model && (!providerParam || providerMatches(item.provider, providerParam)))
    .toSorted((a, b) => b.totalTokens - a.totalTokens || a.provider.localeCompare(b.provider))[0]?.provider
}

function providerMatches(provider: string, providerParam: string) {
  return providerSlug(provider) === providerSlug(providerParam)
}

function resolveProviderName(providerParam: string, rows: StatMetricRow[]) {
  const input = providerParam.trim()
  if (!input) return undefined
  return aggregateByModel(rows)
    .filter((item) => providerMatches(item.provider, input))
    .toSorted((a, b) => b.totalTokens - a.totalTokens || a.provider.localeCompare(b.provider))[0]?.provider
}

export function modelSlug(value: string) {
  return value
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .replace(/-{2,}/g, "-")
}

function modelKey(provider: string, model: string) {
  return `${provider}\u0000${model}`
}

const providerSlugAliases = new Map([
  ["alibaba", "qwen"],
  ["moonshotai", "moonshot"],
  ["qwen", "qwen"],
  ["zhipuai", "zhipu"],
])

function providerSlug(value: string) {
  const slug = modelSlug(value)
  return providerSlugAliases.get(slug) ?? slug
}

function costPerMillion(costMicrocents: number, tokens: number) {
  if (tokens <= 0 || costMicrocents <= 0) return 0
  return round((microcentsToDollars(costMicrocents) / tokens) * TOKEN_SCALE, 2)
}

function microcentsToDollars(value: number) {
  return value * DOLLARS_PER_MICROCENT
}

function percentChange(current: number, previous: number) {
  if (previous <= 0) return current > 0 ? 100 : 0
  return Math.round(((current - previous) / previous) * 100)
}

function leaderboardChange(current: number, previous: number) {
  if (current <= 0) return 0
  if (previous <= 0 || current >= previous * LEADERBOARD_CHANGE_MIN_MULTIPLE) return null
  return percentChange(current, previous)
}

function round(value: number, digits: number) {
  return Number(value.toFixed(digits))
}
