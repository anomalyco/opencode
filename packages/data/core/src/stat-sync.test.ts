import { Database } from "bun:sqlite"
import { describe, expect, test } from "bun:test"
import { Client } from "@planetscale/database"
import { getTableColumns } from "drizzle-orm"
import { drizzle } from "drizzle-orm/planetscale-serverless"
import { Effect, Layer } from "effect"
import { geoStat, modelStat, providerStat } from "./database/schema"
import { catalogIdentity, type CatalogSnapshot } from "./domain/catalog-identity"
import type { StatPeriodScope } from "./domain/stat"
import type { R2SqlData } from "./r2-sql"

process.env.DATA_HIDDEN_MODELS = "secret-model"

const { GeoStatRepo } = await import("./domain/geo")
const { ModelStatRepo } = await import("./domain/model")
const { ProviderStatRepo } = await import("./domain/provider")
const { RetentionStatRepo } = await import("./domain/retention")
const { R2Sql, R2SqlQueryError } = await import("./r2-sql")
const { CatalogUnavailableError, deterministicFailureAsResult, planDataSync, syncRetentionCohort, syncStatPeriod } =
  await import("./stat-sync")
const { DatabaseError, DrizzleClient } = await import("./database")

const catalog: CatalogSnapshot = {
  offerings: [["opencode/model-a", "lab"]],
  models: [["model-a", "lab"]],
  zen: ["model-b"],
}
const loadCatalog = () =>
  Promise.resolve({
    catalog: {
      ...catalogIdentity({
        models: { "lab/model-a": {} },
        providers: { opencode: { models: { "model-a": { canonical_model_id: "lab/model-a" } } } },
      }),
      zen: ["model-b"],
    },
    stale: false,
  })

describe("data sync plan", () => {
  test("fails instead of planning a run without the model catalog", async () => {
    const error = await Effect.runPromise(
      planDataSync(new Date("2026-10-23T19:05:00.000Z"), {
        history: false,
        loadCatalog: () => Promise.resolve({ catalog: undefined, stale: true }),
      }).pipe(Effect.flip, Effect.provide(services({ events: [] }))),
    )

    expect(error).toBeInstanceOf(CatalogUnavailableError)
  })

  test("drops hidden models from every period, including weeks no run recomputes", async () => {
    const events: string[] = []

    await Effect.runPromise(
      planDataSync(new Date("2026-10-23T19:05:00.000Z"), { history: false, loadCatalog }).pipe(
        Effect.provide(services({ events })),
      ),
    )

    expect(events.toSorted()).toEqual(["deleteModels geo zen secret-model", "deleteModels model zen secret-model"])
  })

  test("plans the current week for hourly runs and the rest of the window for history runs", async () => {
    const startedAt = new Date("2026-10-23T19:05:00.000Z")
    const plan = (history: boolean) =>
      Effect.runPromise(
        planDataSync(startedAt, { history, loadCatalog }).pipe(Effect.provide(services({ events: [] }))),
      )

    const hourly = await plan(false)
    expect(hourly.catalog).toEqual(catalog)
    expect(hourly.periods.map((period) => `${period.grain} ${period.key}`)).toEqual([
      "week 2026-W43",
      "day 2026-10-19",
      "day 2026-10-20",
      "day 2026-10-21",
      "day 2026-10-22",
      "day 2026-10-23",
    ])
    expect(hourly.periods.at(-1)).toEqual({
      grain: "day",
      key: "2026-10-23",
      start: "2026-10-23T00:00:00.000Z",
      end: "2026-10-23T19:00:00.000Z",
    })
    expect(hourly.retentionPeriods).toEqual([])

    const history = await plan(true)
    expect(history.periods.filter((period) => period.grain === "week").map((period) => period.key)).toEqual([
      "2026-W35",
      "2026-W36",
      "2026-W37",
      "2026-W38",
      "2026-W39",
      "2026-W40",
      "2026-W41",
      "2026-W42",
    ])
    expect(history.periods.filter((period) => period.grain === "day")).toHaveLength(52)
    expect(history.periods.at(-1)?.key).toBe("2026-10-18")
    expect(history.retentionPeriods.map((period) => period.start.slice(0, 10))).toEqual([
      "2026-08-24",
      "2026-08-31",
      "2026-09-07",
      "2026-09-14",
      "2026-09-21",
      "2026-09-28",
      "2026-10-05",
    ])
  })
})

describe("data sync steps", () => {
  const period = {
    grain: "day",
    key: "2026-10-22",
    start: "2026-10-22T00:00:00Z",
    end: "2026-10-23T00:00:00Z",
  } as const

  test("reconciles paid Zen and combined keys when the public list changes", async () => {
    using db = new Database(":memory:")
    const store = statStore(db)
    db.run(`INSERT INTO requests VALUES
        ('standard', 'balance', 'model-b', 'zen', 'other', 'ES'),
        ('standard', 'balance', 'model-a:global', 'zen', 'lab', 'FR'),
        ('standard', 'balance', 'model-a', 'zen', 'lab', 'US'),
        ('go', 'balance', 'model-a:global', 'go', 'lab', 'FR')`)
    const refresh = (zen: string[]) =>
      Effect.runPromise(syncStatPeriod(period, { ...catalog, zen }).pipe(Effect.provide(store)))
    const usage = () => db.query("SELECT tier, model, requests FROM model_stat ORDER BY tier, model").values()
    await refresh(["model-b", "model-a:global", "model-a"])
    expect(usage()).toContainEqual(["all", "model-b", 1])
    db.run("CREATE TRIGGER fail BEFORE INSERT ON geo_stat BEGIN SELECT RAISE(ABORT, 'failed'); END")
    await expect(refresh(["model-a"])).rejects.toBeInstanceOf(DatabaseError)
    expect(usage()).toContainEqual(["all", "model-b", 1])
    db.run("DROP TRIGGER fail")
    await refresh(["model-a"])
    expect(usage()).toEqual([
      ["Go", "model-a", 1],
      ["Zen", "model-a", 1],
      ["all", "model-a", 2],
    ])
    expect(db.query("SELECT provider, requests FROM provider_stat ORDER BY tier").values()).toEqual([
      ["lab", 1],
      ["lab", 1],
      ["lab", 2],
    ])
    expect(db.query("SELECT tier, model, country FROM geo_stat ORDER BY tier, model, country").values()).toEqual([
      ["Go", "all", "FR"],
      ["Go", "model-a", "FR"],
      ["Zen", "all", "US"],
      ["Zen", "model-a", "US"],
      ["all", "all", "FR"],
      ["all", "all", "US"],
      ["all", "model-a", "FR"],
      ["all", "model-a", "US"],
    ])
  })

  test("prunes an empty period only after a complete refresh and only within its scope", async () => {
    using db = new Database(":memory:")
    const store = statStore(db)
    db.run("INSERT INTO requests VALUES ('standard', 'balance', 'model-b', 'zen', 'lab', 'ES')")
    await Effect.runPromise(syncStatPeriod(period, catalog).pipe(Effect.provide(store)))
    db.run(`INSERT INTO model_stat (grain, period_key, dataset, tier, client, source, provider, model) VALUES
      ('day', '2026-10-21', 'zen', 'Zen', 'all', 'all', 'lab', 'model-b'),
      ('day', '2026-10-22', 'zen', 'Zen', 'cli', 'all', 'lab', 'model-b'),
      ('day', '2026-10-22', 'zen', 'Zen', 'all', 'other', 'lab', 'model-b'),
      ('day', '2026-10-22', 'other', 'Zen', 'all', 'all', 'lab', 'model-b')`)
    const counts = () =>
      ["model_stat", "provider_stat", "geo_stat"].map((table) => db.query(`SELECT id FROM ${table}`).all().length)
    const delisted = { ...catalog, zen: ["model-a"] }
    const refresh = syncStatPeriod(period, delisted)
    await Effect.runPromise(
      syncStatPeriod({ ...period, end: "2026-10-22T01:00:00Z" }, delisted).pipe(Effect.provide(store)),
    )
    expect(counts()).toEqual([6, 2, 4])
    expect(
      await Effect.runPromise(syncStatPeriod(period, { ...catalog, zen: [] }).pipe(Effect.flip, Effect.provide(store))),
    ).toBeInstanceOf(CatalogUnavailableError)
    for (const query of [
      Effect.fail(new R2SqlQueryError({ message: "query failed" })),
      Effect.succeed([
        {
          grain: "day",
          period_key: period.key,
          dataset: "zen",
          dimension: "model",
          provider: "lab",
          model: "model-a",
          tier: "Zen",
          requests: "1",
        },
      ]),
    ]) {
      expect(
        await Effect.runPromise(
          refresh.pipe(Effect.provideService(R2Sql, { query: () => query }), Effect.flip, Effect.provide(store)),
        ),
      ).toBeInstanceOf(R2SqlQueryError)
    }
    db.run("CREATE TRIGGER fail BEFORE DELETE ON geo_stat BEGIN SELECT RAISE(ABORT, 'failed'); END")
    expect(await Effect.runPromise(refresh.pipe(Effect.flip, Effect.provide(store)))).toBeInstanceOf(DatabaseError)
    expect(counts()).toEqual([6, 2, 4])
    db.run("DROP TRIGGER fail")
    await Effect.runPromise(refresh.pipe(Effect.provide(store)))
    expect(counts()).toEqual([4, 0, 0])
  })

  test("an empty history refresh preserves Honeycomb days and weeks before lake coverage", async () => {
    using db = new Database(":memory:")
    const store = statStore(db)
    const plan = await Effect.runPromise(
      planDataSync(new Date("2026-07-06T03:20:00Z"), { history: true, loadCatalog }).pipe(
        Effect.provide(services({ events: [] })),
      ),
    )
    const keys = ["2026-06-20", "2026-06-21", "2026-W25", "2026-W26"]
    const periods = plan.periods.filter((item) => keys.includes(item.key))
    expect(periods).toHaveLength(4)
    for (const item of periods) {
      for (const tier of ["Zen", "all"]) {
        db.run(
          `INSERT INTO geo_stat (grain, period_key, dataset, tier, client, source, provider, model, country)
          VALUES (?, ?, 'zen', ?, 'all', 'all', 'all', 'all', 'ES')`,
          [item.grain, item.key, tier],
        )
      }
      await Effect.runPromise(syncStatPeriod(item, plan.catalog).pipe(Effect.provide(store)))
    }
    expect(db.query("SELECT period_key, tier FROM geo_stat ORDER BY period_key, tier").values()).toEqual([
      ["2026-06-20", "Zen"],
      ["2026-06-20", "all"],
      ["2026-W25", "Zen"],
      ["2026-W25", "all"],
    ])
  })

  test("drops retired and hidden dimensions from a period with no remaining rows", async () => {
    const events: string[] = []
    using db = new Database(":memory:")
    const result = await Effect.runPromise(
      syncStatPeriod(period, catalog).pipe(Effect.provide(services({ events })), Effect.provide(statStore(db))),
    )

    expect(result).toEqual({ grain: "day", periodKey: "2026-10-22", modelRows: 0, providerRows: 0, geoRows: 0 })
    expect(events.filter((event) => event.startsWith("deleteRetired")).toSorted()).toEqual([
      'deleteRetired geo {"grain":"day","periodKey":"2026-10-22","dataset":"zen"} secret-model',
      'deleteRetired model {"grain":"day","periodKey":"2026-10-22","dataset":"zen"} secret-model',
      'deleteRetired provider {"grain":"day","periodKey":"2026-10-22","dataset":"zen"}',
    ])
  })

  test("replaces all retention tiers together after the query returns, even when a tier has no rows", async () => {
    const events: string[] = []
    const row = {
      cohort_date: "2026-10-05",
      dataset: "zen",
      provider: "lab",
      model: "model-a",
      eligible_users: "10",
      retained_users: "4",
    }
    const result = await Effect.runPromise(
      syncRetentionCohort(retentionPeriod, catalog).pipe(
        Effect.provide(
          services({
            events,
            rows: [
              { ...row, tier: "Go" },
              { ...row, tier: "all", retained_users: "7" },
            ],
          }),
        ),
      ),
    )

    expect(result).toEqual({ cohortDate: "2026-10-05", rows: 2 })
    expect(events).toEqual(["query", 'replace ["2026-10-05"] zen Go,Zen,all Go:model-a:10:4,all:model-a:10:7'])
  })

  test("keeps the existing cohort when its query fails", async () => {
    const events: string[] = []
    const failure = new R2SqlQueryError({ message: "unavailable", status: 400 })

    const error = await Effect.runPromise(
      syncRetentionCohort(retentionPeriod, catalog).pipe(Effect.flip, Effect.provide(services({ events, failure }))),
    )

    expect(error).toBe(failure)
    expect(events).toEqual(["query"])
  })
})

describe("data sync failures", () => {
  test("returns a deterministic R2 SQL failure as the result", async () => {
    const result = await Effect.runPromise(
      deterministicFailureAsResult(
        Effect.fail(new R2SqlQueryError({ message: "R2 SQL stats query failed: syntax error", status: 400 })),
      ),
    )

    expect(result).toEqual({ failed: "R2 SQL stats query failed: syntax error" })
  })

  test("keeps transient R2 SQL and database failures as failures so the step retries", async () => {
    const transient = new R2SqlQueryError({ message: "query timeout", status: 400, code: 40005 })
    const database = new DatabaseError({ cause: new Error("connection reset") })

    expect(await Effect.runPromise(deterministicFailureAsResult(Effect.fail(transient)).pipe(Effect.flip))).toBe(
      transient,
    )
    expect(await Effect.runPromise(deterministicFailureAsResult(Effect.fail(database)).pipe(Effect.flip))).toBe(
      database,
    )
  })

  test("names the driver's error in a database failure without the wrapped query", () => {
    const driver = new Error("target: stats.-.primary: vttablet: rpc error: code = Unavailable")
    const wrapped = Object.assign(new Error("Failed query: insert into model_stat ...\nparams: 1,2,3"), {
      cause: driver,
    })

    expect(new DatabaseError({ cause: wrapped }).message).toBe(
      "Database operation failed: Error: target: stats.-.primary: vttablet: rpc error: code = Unavailable",
    )
    expect(new DatabaseError({ cause: "timeout" }).message).toBe("Database operation failed")
  })
})

const retentionPeriod = {
  start: "2026-10-05T00:00:00.000Z",
  end: "2026-10-12T00:00:00.000Z",
  returnStart: "2026-10-12T00:00:00.000Z",
  returnEnd: "2026-10-19T00:00:00.000Z",
}

function services(input: { events: string[]; rows?: R2SqlData[]; failure?: InstanceType<typeof R2SqlQueryError> }) {
  const unused = () => Effect.die("unused")
  const deleteModels = (table: string) => (dataset: string, models: readonly string[]) =>
    Effect.sync(() => {
      input.events.push(`deleteModels ${table} ${dataset} ${models.join(",")}`)
    })
  const retired = (table: string) => (scope: StatPeriodScope, hidden?: readonly string[]) =>
    Effect.sync(() => {
      input.events.push(`deleteRetired ${table} ${JSON.stringify(scope)}${hidden ? ` ${hidden.join(",")}` : ""}`)
    })
  return Layer.mergeAll(
    Layer.succeed(
      R2Sql,
      R2Sql.of({
        query: () =>
          Effect.suspend(() => {
            input.events.push("query")
            return input.failure ? Effect.fail(input.failure) : Effect.succeed(input.rows ?? [])
          }),
      }),
    ),
    Layer.succeed(
      ModelStatRepo,
      ModelStatRepo.of({
        listDaily: unused,
        upsert: () => Effect.void,
        deleteRetiredDimensions: retired("model"),
        deleteUnknownDimensions: () => Effect.void,
        deleteModels: deleteModels("model"),
      }),
    ),
    Layer.succeed(
      ProviderStatRepo,
      ProviderStatRepo.of({
        listDaily: unused,
        listByPeriod: unused,
        upsert: () => Effect.void,
        deleteRetiredDimensions: retired("provider"),
      }),
    ),
    Layer.succeed(
      GeoStatRepo,
      GeoStatRepo.of({
        listDaily: unused,
        listByPeriod: unused,
        upsert: () => Effect.void,
        deleteRetiredDimensions: retired("geo"),
        deleteUnknownDimensions: () => Effect.void,
        deleteModels: deleteModels("geo"),
      }),
    ),
    Layer.succeed(
      RetentionStatRepo,
      RetentionStatRepo.of({
        available: () => Effect.succeed(true),
        replace: (rows, scope) =>
          Effect.sync(() => {
            input.events.push(
              `replace ${JSON.stringify(scope.cohortDates)} ${scope.dataset} ${scope.tiers.join(",")} ${rows
                .map((row) => `${row.tier}:${row.model}:${row.eligible_users}:${row.retained_users}`)
                .join(",")}`,
            )
          }),
      }),
    ),
  )
}

// Run the repositories against SQLite, adapting only MySQL's upsert syntax.
function statStore(db: Database) {
  db.run(`CREATE TABLE requests(product, payment_source, model_requested, model_tier, provider, country);
    CREATE VIEW source_rows AS SELECT *, 'generation.completed' AS event_type, 'inference' AS source,
      '2026-10-22' AS started_at, 1 AS attempts FROM requests`)
  for (const [name, table, key] of [
    ["model_stat", modelStat, "provider, model"],
    ["provider_stat", providerStat, "provider"],
    ["geo_stat", geoStat, "provider, model, country"],
  ] as const) {
    const columns = Object.keys(getTableColumns(table)).filter((column) => column !== "id")
    db.run(`CREATE TABLE ${name} (id INTEGER PRIMARY KEY, ${columns.join(", ")},
      UNIQUE (grain, period_key, dataset, tier, client, source, ${key}))`)
  }
  const client = Object.assign(new Client({}), {
    async execute(sql: string, params: (string | number | null)[]) {
      const query = sql
        .replace(/on duplicate key update/i, "on conflict do update set")
        .replaceAll(/values\((`\w+`)\)/gi, "excluded.$1")
        .replaceAll(/\bdefault\b/gi, "NULL")
      return { rows: db.query(query).values(...params) }
    },
    async transaction<T>(fn: (tx: Client) => Promise<T>) {
      db.run("BEGIN")
      try {
        const result = await fn(client)
        db.run("COMMIT")
        return result
      } catch (error) {
        db.run("ROLLBACK")
        throw error
      }
    },
  })
  const database = Layer.succeed(DrizzleClient, drizzle({ client }))
  return Layer.mergeAll(
    database,
    Layer.mergeAll(ModelStatRepo.layer, ProviderStatRepo.layer, GeoStatRepo.layer).pipe(Layer.provide(database)),
    Layer.succeed(
      R2Sql,
      R2Sql.of({
        query: (sql) =>
          Effect.sync(() => {
            // Exercise the generated source predicate, standing in for R2's grouping sets.
            const filter = sql.slice(sql.indexOf("WHERE event_type"), sql.indexOf("AND __ingest_ts"))
            const admitted = db.query<R2SqlData, []>(`SELECT * FROM source_rows ${filter}`).all()
            return admitted.flatMap<R2SqlData>((row) => {
              const base = {
                grain: "day",
                period_key: "2026-10-22",
                dataset: "zen",
                requests: "1",
                total_tokens: "115",
              }
              const tier = row.product === "go" ? "Go" : "Zen"
              const key = { provider: row.provider, model: row.model_requested }
              if (sql.includes("'geo_model'"))
                return [
                  { ...base, tier, country: row.country, dimension: "geo", provider: "all", model: "all" },
                  { ...base, tier, country: row.country, dimension: "geo_model", ...key },
                ]
              return [tier, "all"].flatMap((tier) => [
                { ...base, tier, dimension: "model", ...key },
                { ...base, tier, dimension: "provider", provider: row.provider },
              ])
            })
          }),
      }),
    ),
  )
}
