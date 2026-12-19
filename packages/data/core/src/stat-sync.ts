import { and, asc, eq, gt, inArray, sql } from "drizzle-orm"
import { DateTime, Effect } from "effect"
import { Resource } from "./resource"
import { DatabaseError, DrizzleClient, type Drizzle } from "./database"
import { geoStat, modelStat, providerStat } from "./database/schema"
import {
  fromCatalogSnapshot,
  loadCatalogIdentity,
  toCatalogSnapshot,
  type CatalogSnapshot,
} from "./domain/catalog-identity"
import { GeoStatRepo, rowsFromAggregates as geoRowsFromAggregates } from "./domain/geo"
import {
  buildPeriodRetentionQuery,
  buildPeriodStatsQueries,
  hiddenStatModels,
  retentionPeriods,
  statPeriods,
  toGeoAggregate,
  toModelAggregate,
  toProviderAggregate,
  toRetentionAggregate,
} from "./domain/inference"
import { ModelStatRepo, rowsFromAggregates as modelRowsFromAggregates } from "./domain/model"
import { statProvider } from "./domain/model-normalization"
import { ProviderStatRepo, rowsFromAggregates as providerRowsFromAggregates } from "./domain/provider"
import { RetentionStatRepo, rowsFromAggregates as retentionRowsFromAggregates } from "./domain/retention"
import { chunks, UPSERT_CHUNK_SIZE, type StatGrain, type StatPeriodScope } from "./domain/stat"
import { isDeterministicR2SqlError, R2Sql, R2SqlQueryError, type R2SqlData } from "./r2-sql"
import { syncRange } from "./sync-range"

// Plans cross a Workflow step boundary, so every value is plain JSON.
export type DataSyncPeriod = { grain: StatGrain; key: string; start: string; end: string }
export type DataSyncRetentionPeriod = { start: string; end: string; returnStart: string; returnEnd: string }
export type DataSyncPlan = {
  startedAt: string
  history: boolean
  periodStart: string
  periodEnd: string
  catalog: CatalogSnapshot
  periods: DataSyncPeriod[]
  retentionPeriods: DataSyncRetentionPeriod[]
}
export type DataSyncResult = { ok: true; rows: number; startedAt: string; periodStart: string; periodEnd: string }
export type DataSyncError = R2SqlQueryError | DatabaseError | CatalogUnavailableError

export class CatalogUnavailableError extends Error {
  readonly _tag = "CatalogUnavailableError"

  constructor() {
    super("Model catalog unavailable")
    this.name = "CatalogUnavailableError"
  }
}

const STATS_CURSOR = ["dimension", "tier", "provider", "model", "country"]

// Each stat period and retention cohort is independent: ranks, upserts and
// deletes stay inside one (grain, period_key) or one cohort. A run is one plan
// and one write per period and cohort, so each can be retried on its own.
export const syncData = Effect.fn("StatSync.sync")(function* (options?: { history?: boolean }) {
  const plan = yield* planDataSync(yield* DateTime.nowAsDate, { history: options?.history ?? false })
  const periods = yield* Effect.forEach(plan.periods, (period) => syncStatPeriod(period, plan.catalog), {
    concurrency: 2,
  })
  const cohorts = yield* Effect.forEach(plan.retentionPeriods, (period) => syncRetentionCohort(period, plan.catalog), {
    concurrency: 4,
  })
  yield* Effect.logInfo(
    `data sync complete ${JSON.stringify({
      history: plan.history,
      startedAt: plan.startedAt,
      periodStart: plan.periodStart,
      periodEnd: plan.periodEnd,
      rows: periods.reduce((sum, item) => sum + item.modelRows, 0),
      providerRows: periods.reduce((sum, item) => sum + item.providerRows, 0),
      geoRows: periods.reduce((sum, item) => sum + item.geoRows, 0),
      retentionRows: cohorts.reduce((sum, item) => sum + item.rows, 0),
      stage: Resource.App.stage,
    })}`,
  )
  return {
    ok: true,
    rows: periods.reduce((sum, item) => sum + item.modelRows, 0),
    startedAt: plan.startedAt,
    periodStart: plan.periodStart,
    periodEnd: plan.periodEnd,
  } satisfies DataSyncResult
})

export const planDataSync = Effect.fn("StatSync.plan")(function* (
  startedAt: Date,
  options: { history: boolean; loadCatalog?: typeof loadCatalogIdentity },
) {
  const retentionStats = yield* RetentionStatRepo
  const modelStats = yield* ModelStatRepo
  const geoStats = yield* GeoStatRepo
  const range = syncRange(startedAt, options.history)
  const identity = yield* Effect.promise(options.loadCatalog ?? loadCatalogIdentity)
  // Without the catalog every period written would attribute models to
  // "unknown"; fail so the run retries instead.
  if (!identity.catalog) return yield* Effect.fail(new CatalogUnavailableError())
  if (identity.stale) yield* Effect.logWarning("model catalog unavailable; using cached identity")
  const retentionEnd = range.retentionEnd && (yield* retentionStats.available()) ? range.retentionEnd : undefined
  // Period steps only clean the periods they sync, and the site shows weeks older than any run recomputes.
  yield* Effect.all(
    [
      modelStats.deleteModels(Resource.DataSyncConfig.dataset, hiddenStatModels()),
      geoStats.deleteModels(Resource.DataSyncConfig.dataset, hiddenStatModels()),
    ],
    { concurrency: "unbounded", discard: true },
  )
  yield* logRuntimeCheck()

  const plan: DataSyncPlan = {
    startedAt: startedAt.toISOString(),
    history: options.history,
    periodStart: range.periodStart.toISOString(),
    periodEnd: range.periodEnd.toISOString(),
    catalog: toCatalogSnapshot(identity.catalog),
    periods: statPeriods(range.periodStart, range.periodEnd).map((period) => ({
      grain: period.grain,
      key: period.key,
      start: period.start.toISOString(),
      end: period.end.toISOString(),
    })),
    retentionPeriods: retentionEnd
      ? retentionPeriods(range.periodStart, retentionEnd).map((period) => ({
          start: period.start.toISOString(),
          end: period.end.toISOString(),
          returnStart: period.returnStart.toISOString(),
          returnEnd: period.returnEnd.toISOString(),
        }))
      : [],
  }
  yield* Effect.logInfo(
    `data sync planned ${JSON.stringify({
      history: plan.history,
      periodStart: plan.periodStart,
      periodEnd: plan.periodEnd,
      periods: plan.periods.length,
      retentionPeriods: plan.retentionPeriods.length,
      retentionAvailable: Boolean(retentionEnd),
    })}`,
  )
  return plan
})

export const syncStatPeriod = Effect.fn("StatSync.period")(function* (
  period: DataSyncPeriod,
  snapshot: CatalogSnapshot,
) {
  if (!snapshot.zen?.length) return yield* Effect.fail(new CatalogUnavailableError())
  const r2Sql = yield* R2Sql
  const modelStats = yield* ModelStatRepo
  const providerStats = yield* ProviderStatRepo
  const geoStats = yield* GeoStatRepo
  const catalog = fromCatalogSnapshot(snapshot)
  const queries = buildPeriodStatsQueries(
    { grain: period.grain, key: period.key, start: new Date(period.start), end: new Date(period.end) },
    undefined,
    catalog,
  )
  const rows = yield* Effect.forEach(
    queries,
    (query) =>
      r2Sql
        .query(query, STATS_CURSOR)
        .pipe(
          Effect.tapError((error) =>
            Effect.logError(
              `stats query failed ${JSON.stringify({ grain: period.grain, periodKey: period.key, error: error.message })}`,
            ),
          ),
        ),
    { concurrency: "unbounded" },
  ).pipe(Effect.map((batches) => batches.flat()))
  const scope = { grain: period.grain, periodKey: period.key, dataset: Resource.DataSyncConfig.dataset }
  // Match SITE_USAGE_SCOPE in domain/home.ts. The lake cannot invalidate
  // earlier Honeycomb rollups or keys outside a partial replay's interval.
  const reconcile =
    period.key >= (period.grain === "day" ? "2026-06-21" : "2026-W26") &&
    Date.parse(period.end) - Date.parse(period.start) === (period.grain === "day" ? 1 : 7) * 86_400_000
  if (reconcile && !completeStats(rows, scope))
    return yield* Effect.fail(new R2SqlQueryError({ message: `Incomplete stats for ${period.key}` }))
  const modelRows = modelRowsFromAggregates(
    rows.filter((row) => row.dimension === "model").flatMap((row) => toModelAggregate(row, catalog)),
  )
  const providerRows = providerRowsFromAggregates(
    rows.filter((row) => row.dimension === "provider").flatMap((row) => toProviderAggregate(row, catalog)),
  )
  const geoRows = geoRowsFromAggregates(
    rows
      .filter((row) => row.dimension === "geo" || row.dimension === "geo_model")
      .flatMap((row) => toGeoAggregate(row, catalog)),
  )

  yield* Effect.all([modelStats.upsert(modelRows), providerStats.upsert(providerRows), geoStats.upsert(geoRows)], {
    concurrency: "unbounded",
    discard: true,
  })
  // Scope by the period rather than the rows written, so a period whose only
  // rows were just hidden still drops them.
  yield* Effect.all(
    [
      modelStats.deleteRetiredDimensions(scope, hiddenStatModels()),
      providerStats.deleteRetiredDimensions(scope),
      geoStats.deleteRetiredDimensions(scope, hiddenStatModels()),
    ],
    { concurrency: "unbounded", discard: true },
  )
  yield* Effect.all(
    [
      modelStats.deleteUnknownDimensions(
        modelRows.filter(
          (row) =>
            row.provider !== "unknown" &&
            (catalog.models.get(row.model) ?? statProvider(row.model, "", "unknown")) === row.provider,
        ),
      ),
      geoStats.deleteUnknownDimensions(
        geoRows.filter(
          (row) =>
            row.model !== "all" &&
            row.provider !== "unknown" &&
            (catalog.models.get(row.model ?? "all") ?? statProvider(row.model ?? "all", "", "unknown")) ===
              row.provider,
        ),
      ),
    ],
    { concurrency: "unbounded", discard: true },
  )

  if (reconcile) {
    const db = yield* DrizzleClient
    yield* Effect.tryPromise({
      try: async () => {
        const stale = await Promise.all([
          staleKeys(db, modelStat, scope, modelRows),
          staleKeys(db, providerStat, scope, providerRows),
          staleKeys(db, geoStat, scope, geoRows),
        ])
        if (!stale.some((item) => item.ids.length)) return
        await db.transaction(async (tx) => {
          for (const { table, ids } of stale)
            for (const batch of chunks(ids, UPSERT_CHUNK_SIZE)) await tx.delete(table).where(inArray(table.id, batch))
        })
      },
      catch: (cause) => DatabaseError.make({ cause }),
    })
  }

  const result = {
    grain: period.grain,
    periodKey: period.key,
    modelRows: modelRows.length,
    providerRows: providerRows.length,
    geoRows: geoRows.length,
  }
  yield* Effect.logInfo(`stats period synced ${JSON.stringify(result)}`)
  return result
})

// Both grouping-set queries count the same requests. A missing dimension or
// incomplete page must not turn a partial response into a destructive refresh.
function completeStats(rows: R2SqlData[], scope: StatPeriodScope) {
  const counts: Record<string, number> = { model: 0, provider: 0, model_all: 0, provider_all: 0, geo: 0, geo_model: 0 }
  for (const row of rows) {
    const key = row.dimension + (row.tier === "all" ? "_all" : "")
    if (
      row.grain !== scope.grain ||
      row.period_key !== scope.periodKey ||
      row.dataset !== scope.dataset ||
      !row.provider ||
      !(Number(row.requests) > 0) ||
      !["Go", "Free", "Zen", "all"].includes(row.tier) ||
      !Object.hasOwn(counts, key) ||
      (row.dimension !== "provider" && !row.model) ||
      (row.dimension.startsWith("geo") && !row.country)
    )
      return false
    counts[key] += Number(row.requests)
  }
  return new Set(Object.values(counts)).size === 1
}

type StatKey = { tier?: string; provider?: string; model?: string; country?: string }

function statKey(row: StatKey) {
  return JSON.stringify([row.tier?.toLowerCase(), row.provider, row.model ?? "", row.country ?? ""])
}

async function staleKeys(
  db: Drizzle,
  table: typeof modelStat | typeof providerStat | typeof geoStat,
  scope: StatPeriodScope,
  rows: StatKey[],
) {
  // Only paid Zen and combined rollups depend on the listing. Match the
  // stored unique key after normalization, including country-only totals.
  const keep = new Set(rows.filter((row) => row.tier === "Zen" || row.tier === "all").map(statKey))
  const limit = 5000
  const ids: number[] = []
  let cursor = 0
  while (true) {
    const page = await db
      .select({
        id: table.id,
        tier: table.tier,
        provider: table.provider,
        model: "model" in table ? table.model : sql<string>`''`,
        country: "country" in table ? table.country : sql<string>`''`,
      })
      .from(table)
      .where(
        and(
          eq(table.grain, scope.grain),
          eq(table.period_key, scope.periodKey),
          eq(table.dataset, scope.dataset),
          eq(table.client, "all"),
          eq(table.source, "all"),
          inArray(table.tier, ["Zen", "zen", "all"]),
          gt(table.id, cursor),
        ),
      )
      .orderBy(asc(table.id))
      .limit(limit)
    for (const row of page) if (!keep.has(statKey(row))) ids.push(row.id)
    if (page.length < limit) return { table, ids }
    cursor = page[page.length - 1].id
  }
}

export const syncRetentionCohort = Effect.fn("StatSync.retentionCohort")(function* (
  period: DataSyncRetentionPeriod,
  snapshot: CatalogSnapshot,
) {
  const r2Sql = yield* R2Sql
  const retentionStats = yield* RetentionStatRepo
  const catalog = fromCatalogSnapshot(snapshot)
  const item = buildPeriodRetentionQuery(
    {
      start: new Date(period.start),
      end: new Date(period.end),
      returnStart: new Date(period.returnStart),
      returnEnd: new Date(period.returnEnd),
    },
    undefined,
    catalog,
  )
  const rows = retentionRowsFromAggregates(
    (yield* r2Sql
      .query(item.query)
      .pipe(
        Effect.tapError((error) =>
          Effect.logError(
            `retention query failed ${JSON.stringify({ cohortDates: item.cohortDates, error: error.message })}`,
          ),
        ),
      )).flatMap((row) => toRetentionAggregate(row, catalog)),
  )
  // Replace all three together after the query succeeds, including tiers with no eligible users.
  yield* retentionStats.replace(rows, {
    cohortDates: item.cohortDates,
    dataset: Resource.DataSyncConfig.dataset,
    tiers: ["Go", "Zen", "all"],
  })

  const result = { cohortDate: item.cohortDates[0]!, rows: rows.length }
  yield* Effect.logInfo(`retention cohort synced ${JSON.stringify(result)}`)
  return result
})

// A rejected R2 SQL query fails the same way on every attempt, and each attempt
// repeats its spend. Return the failure as a result so a Workflow step stores it
// instead of retrying, and a replay reads it instead of running the query again.
export function deterministicFailureAsResult<A, E, R>(effect: Effect.Effect<A, E, R>) {
  return effect.pipe(
    Effect.catchIf(
      (error): error is E & R2SqlQueryError => error instanceof R2SqlQueryError,
      (error) => (isDeterministicR2SqlError(error) ? Effect.succeed({ failed: error.message }) : Effect.fail(error)),
    ),
  )
}

function logRuntimeCheck() {
  return Effect.logInfo(
    `r2 sql stats runtime check ${JSON.stringify({
      accountId: Resource.R2Sql.accountId,
      bucket: Resource.R2Sql.bucket,
      dataset: Resource.DataSyncConfig.dataset,
      namespace: Resource.R2Sql.namespace,
      table: Resource.R2Sql.table,
      stage: Resource.App.stage,
    })}`,
  )
}
