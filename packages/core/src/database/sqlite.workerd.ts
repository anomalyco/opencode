import { Context, Deferred, Effect, Exit, Layer, Semaphore, Stream } from "effect"
import { Reactivity } from "effect/reactivity"
import { SqlClient, Statement } from "effect/sql"
import type { Connection } from "effect/sql/SqlConnection"
import { classifySqliteError, SqlError, UnknownError } from "effect/sql/SqlError"
import type { NativeTransactionSqlClient } from "./drizzle/effect-sqlite/session.js"

const ATTR_DB_SYSTEM_NAME = "db.system.name"

// Minimal structural types for the Durable Object storage API so this adapter
// does not depend on @cloudflare/workers-types (whose ambient globals conflict
// with @types/bun). Shapes match the SqlStorage and DurableObjectStorage docs.
type SqlStorageValue = ArrayBuffer | string | number | null

interface SqlStorageCursor {
  readonly columnNames: Array<string>
  raw(): IterableIterator<Array<SqlStorageValue>>
  toArray(): Array<Record<string, SqlStorageValue>>
}

export interface SqlStorage {
  exec(query: string, ...bindings: Array<unknown>): SqlStorageCursor
}

export interface DurableObjectStorage {
  readonly sql: SqlStorage
  transaction<T>(closure: (txn: { rollback(): void }) => Promise<T>): Promise<T>
  transactionSync<T>(closure: () => T): T
  setAlarm(scheduledTime: number | Date): Promise<void>
  deleteAlarm?(): Promise<void>
}

interface Config {
  readonly storage: DurableObjectStorage
}

// sql.exec() rejects BEGIN/COMMIT/SAVEPOINT, so SqlClient.make's default
// transaction SQL can never run. withTransaction is replaced below with a
// DurableObjectStorage.transaction-backed implementation; this service only
// tracks the active transaction connection for statements and nesting checks.
const WorkerdTransaction = Context.Service<SqlClient.TransactionConnection, SqlClient.TransactionConnection.Service>(
  "@opencode/core/database/SqliteWorkerdTransaction",
)

const transactionError = (message: string) =>
  new SqlError({
    reason: new UnknownError({ cause: new Error(message), message, operation: "transaction" }),
  })

const toTransactionError = (cause: unknown) =>
  new SqlError({
    reason: classifySqliteError(cause, { message: "Failed transaction", operation: "transaction" }),
  })

interface TransactionHandle {
  readonly txn: { rollback(): void }
  readonly resolve: () => void
  readonly reject: (cause: unknown) => void
}

const rollbackHandle = (handle: TransactionHandle) => {
  try {
    handle.txn.rollback()
    handle.resolve()
  } catch (cause) {
    handle.reject(cause)
  }
}

const makeWithTransaction =
  (
    storage: DurableObjectStorage,
    connection: Connection,
    semaphore: Semaphore.Semaphore,
  ): SqlClient.SqlClient["withTransaction"] =>
  <A, E, R>(effect: Effect.Effect<A, E, R>): Effect.Effect<A, E | SqlError, R> =>
    Effect.withFiber((fiber) => {
      const services = fiber.context
      if (Context.getOption(services, WorkerdTransaction)._tag === "Some")
        return Effect.fail(
          transactionError("Nested transactions are not supported by Cloudflare Durable Object SQLite storage"),
        )
      const effectWithTxn = Effect.provideContext(
        effect,
        Context.add(services, WorkerdTransaction, [connection, 0] as const),
      )
      return semaphore.withPermits(1)(
        Effect.uninterruptibleMask((restore) =>
          Effect.gen(function* () {
            const started = yield* Deferred.make<TransactionHandle, SqlError>()
            const state: { cancelled: boolean; opened?: TransactionHandle } = { cancelled: false }
            const start = () => {
              try {
                return storage.transaction(
                  (txn) =>
                    new Promise<void>((resolve, reject) => {
                      if (state.cancelled) return resolve()
                      state.opened = { txn, resolve, reject }
                      Deferred.doneUnsafe(started, Exit.succeed(state.opened))
                    }),
                )
              } catch (cause) {
                return Promise.reject(cause)
              }
            }
            // Attach a single settlement handler so commit/rollback rejections never escape unhandled.
            const settled = start().then(
              () => undefined,
              (cause) => {
                const error = toTransactionError(cause)
                Deferred.doneUnsafe(started, Exit.fail(error))
                return error
              },
            )

            const handle = yield* restore(Deferred.await(started)).pipe(
              Effect.onInterrupt(() =>
                Effect.suspend(() => {
                  state.cancelled = true
                  if (state.opened) rollbackHandle(state.opened)
                  return Effect.promise(() => settled)
                }),
              ),
            )

            const exit = yield* Effect.exit(restore(effectWithTxn))
            if (Exit.isFailure(exit)) {
              rollbackHandle(handle)
              yield* Effect.promise(() => settled)
              return yield* exit
            }
            handle.resolve()
            const error = yield* Effect.promise(() => settled)
            if (error) return yield* Effect.fail(error)
            return exit.value
          }),
        ),
      )
    })

const make = (options: Config) =>
  Effect.gen(function* () {
    const native = options.storage
    const compiler = Statement.makeCompilerSqlite()

    // SqlClient.SafeIntegers is ignored: Durable Object SQLite has no bigint
    // mode and always returns integers as numbers. Blobs come back as
    // ArrayBuffer and are normalized to Uint8Array to match the other adapters.
    const normalize = (value: SqlStorageValue) => (value instanceof ArrayBuffer ? new Uint8Array(value) : value)

    const exec = <A>(
      query: string,
      params: ReadonlyArray<unknown>,
      map: (cursor: SqlStorageCursor) => ReadonlyArray<A>,
    ) =>
      Effect.try({
        try: () => map(native.sql.exec(query, ...params)),
        catch: (cause) =>
          new SqlError({
            reason: classifySqliteError(cause, { message: "Failed to execute statement", operation: "execute" }),
          }),
      })

    const run = (query: string, params: ReadonlyArray<unknown>) =>
      exec(query, params, (cursor) => {
        const columns = cursor.columnNames
        return Array.from(cursor.raw(), (row) => {
          const record: Record<string, unknown> = {}
          for (let i = 0; i < columns.length; i++) record[columns[i]] = normalize(row[i])
          return record
        })
      })

    const execute: Connection["execute"] = (query, params, transformRows) =>
      transformRows ? Effect.map(run(query, params), transformRows) : run(query, params)

    const executeValues: Connection["executeValues"] = (query, params) =>
      exec(query, params, (cursor) => Array.from(cursor.raw(), (row) => row.map(normalize)))

    const connection: Connection = {
      execute,
      executeRaw: run,
      executeValues,
      executeValuesUnprepared: executeValues,
      executeUnprepared: execute,
      executeStream: () => Stream.die("executeStream not implemented"),
    }

    const semaphore = yield* Semaphore.make(1)
    const acquirer = semaphore.withPermits(1)(Effect.succeed(connection))
    const transactionAcquirer = Effect.uninterruptibleMask((restore) =>
      Effect.as(restore(semaphore.takeScoped(1)), connection),
    )

    return Object.assign(
      yield* SqlClient.make({
        acquirer,
        compiler,
        transactionAcquirer,
        transactionService: WorkerdTransaction,
        driver: "sqlite-do",
        spanAttributes: [[ATTR_DB_SYSTEM_NAME, "sqlite"]],
      }),
      {
        withTransaction: makeWithTransaction(native, connection, semaphore),
        // Durable Object SQLite rejects BEGIN/COMMIT/SAVEPOINT; consumers such
        // as the drizzle session detect this and route through withTransaction.
        transactionStatements: false,
      } as const,
    ) satisfies NativeTransactionSqlClient
  })

// Defends against the shared path-based Database.layer, which passes a
// filename instead of storage when resolved under the workerd condition.
export const sqliteLayer = (config: Config): Layer.Layer<SqlClient.SqlClient> =>
  config.storage
    ? Layer.effect(SqlClient.SqlClient, make(config)).pipe(Layer.provide(Reactivity.layer))
    : Layer.effect(
        SqlClient.SqlClient,
        Effect.die(
          new Error(
            "workerd sqlite cannot open a database from a path; use Database.layerFromClient.pipe(Layer.provide(sqliteLayer({ storage })))",
          ),
        ),
      )

// Durable Object SQLite throws a plain Error with no numeric code property;
// workerd only exposes the code in an undocumented message suffix. Return the
// primary code (not extended) for codes callers inspect, or undefined if the
// suffix is absent, unmapped, or changes format.
const resultCodes = new Map([
  ["SQLITE_ERROR", 1],
  ["SQLITE_BUSY", 5],
  ["SQLITE_LOCKED", 6],
  ["SQLITE_READONLY", 8],
  ["SQLITE_IOERR", 10],
  ["SQLITE_CORRUPT", 11],
  ["SQLITE_FULL", 13],
  ["SQLITE_CANTOPEN", 14],
  ["SQLITE_NOTADB", 26],
])

const resultCodeSuffix = /: (SQLITE_\w+)(?: \(extended: SQLITE_\w+\))?$/

export const resultCode = (cause: unknown): number | undefined => {
  if (!(cause instanceof Error)) return undefined
  const match = resultCodeSuffix.exec(cause.message)
  return match ? resultCodes.get(match[1]) : undefined
}
