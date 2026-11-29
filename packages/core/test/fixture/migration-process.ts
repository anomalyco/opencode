import path from "path"
import { SqliteClient } from "@effect/sql-sqlite-bun"
import { EffectDrizzleSqlite } from "@opencode/core/database/drizzle"
import { DatabaseMigration } from "@opencode/core/database/migration"
import { Global } from "@opencode/util/global"
import { Effect, Layer } from "effect"
import { Reactivity } from "effect/reactivity"
import { SqlClient, Statement } from "effect/sql"
import { sql } from "drizzle-orm"
import { waitForFile } from "./lock-worker"

type Input = {
  mode: "fresh" | "migrate" | "fail"
  filename: string
  ready?: string
  peer?: string
}

const input = JSON.parse(process.argv[2]!) as Input
const makeDb = EffectDrizzleSqlite.makeWithDefaults()

const client = Layer.effect(
  SqlClient.SqlClient,
  Effect.gen(function* () {
    const client = yield* SqlClient.SqlClient
    const connection = yield* client.reserve
    let synchronized = input.mode === "fail"
    const synchronize = <A, E>(query: string, effect: Effect.Effect<A, E>) => {
      const target = input.mode === "fresh" ? query.includes("sqlite_master") : query.includes('FROM "migration"')
      if (synchronized || !target) return effect
      synchronized = true
      return effect.pipe(
        Effect.tap(() =>
          Effect.promise(async () => {
            await Bun.write(input.ready!, "")
            await waitForFile(input.peer!, 20_000)
          }),
        ),
      )
    }
    return yield* SqlClient.make({
      acquirer: Effect.succeed({
        ...connection,
        execute: (query, params, transform) => synchronize(query, connection.execute(query, params, transform)),
        executeRaw: (query, params) => synchronize(query, connection.executeRaw(query, params)),
      }),
      compiler: Statement.makeCompilerSqlite(),
      beginTransaction: "BEGIN IMMEDIATE",
      driver: client.driver,
      spanAttributes: [],
    })
  }),
).pipe(
  Layer.provide(SqliteClient.layer({ filename: input.filename })),
  Layer.provide(Reactivity.layer),
)

await Effect.runPromise(
  Effect.gen(function* () {
    const db = yield* makeDb
    if (input.mode === "fresh") {
      yield* DatabaseMigration.apply(db)
      return
    }
    yield* DatabaseMigration.applyOnly(db, [
      { id: "first", up: () => Effect.void },
      {
        id: "current",
        up: (tx) =>
          Effect.gen(function* () {
            yield* tx.run(sql`CREATE TABLE migration_result (value TEXT)`)
            yield* tx.run(sql`INSERT INTO migration_result VALUES ('applied')`)
            if (input.mode === "fail") yield* Effect.fail(new Error("intentional migration failure"))
          }),
      },
    ])
  }).pipe(
    Effect.provide(client),
    Effect.provideService(Global.Service, Global.make({ data: path.dirname(input.filename) })),
    Effect.scoped,
  ),
)
