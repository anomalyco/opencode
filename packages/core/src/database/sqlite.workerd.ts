import { Context, Deferred, Effect, Exit, Layer, Semaphore, Stream } from "effect"
import { Reactivity } from "effect/reactivity"
import { SqlClient, Statement } from "effect/sql"
import type { Connection } from "effect/sql/SqlConnection"
import { classifySqliteError, SqlError, UnknownError } from "effect/sql/SqlError"
import type { NativeTransactionSqlClient } from "./drizzle/effect-sqlite/session.js"

const ATTR_DB_SYSTEM_NAME = "db.system.name"

const TypeId = "~@opencode/core/database/SqliteWorkerd" as const
type TypeId = typeof TypeId

// Durable Object SQLite only allowlists introspection pragmas; journal_mode,
// synchronous, busy_timeout and cache_size all throw, and foreign keys are
// already enforced by default (SQLITE_DEFAULT_FOREIGN_KEYS=1).
export const supportsTuningPragmas = false

// Durable Object SQLite rejects `PRAGMA foreign_keys`: enforcement is always
// on (SQLITE_DEFAULT_FOREIGN_KEYS=1) and only `defer_foreign_keys` is
// allowlisted for migrations that must relax checking inside a transaction.
export const supportsForeignKeyToggle = false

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

interface SqliteClient extends SqlClient.SqlClient {
  readonly [TypeId]: TypeId
  readonly config: Config
  readonly updateValues: never
}

interface Config {
  readonly storage: DurableObjectStorage
  readonly spanAttributes?: Record<string, unknown>
  readonly transformResultNames?: (str: string) => string
  readonly transformQueryNames?: (str: string) => string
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

    const compiler = Statement.makeCompilerSqlite(options.transformQueryNames)
    const transformRows = options.transformResultNames
      ? Statement.defaultTransforms(options.transformResultNames).array
      : undefined

    // SqlClient.SafeIntegers is ignored: Durable Object SQLite has no bigint
    // mode and always returns integers as numbers. Blobs come back as
    // ArrayBuffer and are normalized to Uint8Array to match the other adapters.
    function* runIterator(query: string, params: ReadonlyArray<unknown> = []) {
      const cursor = native.sql.exec(query, ...params)
      const columns = cursor.columnNames
      for (const row of cursor.raw()) {
        const record: Record<string, unknown> = {}
        for (let i = 0; i < columns.length; i++) {
          const value = row[i]
          record[columns[i]] = value instanceof ArrayBuffer ? new Uint8Array(value) : value
        }
        yield record
      }
    }

    const run = (query: string, params: ReadonlyArray<unknown> = []) =>
      Effect.try({
        try: () => Array.from(runIterator(query, params)),
        catch: (cause) =>
          new SqlError({
            reason: classifySqliteError(cause, { message: "Failed to execute statement", operation: "execute" }),
          }),
      })

    const runValues = (query: string, params: ReadonlyArray<unknown> = []) =>
      Effect.try({
        try: () =>
          Array.from(native.sql.exec(query, ...params).raw(), (row) =>
            row.map((value) => (value instanceof ArrayBuffer ? new Uint8Array(value) : value)),
          ),
        catch: (cause) =>
          new SqlError({
            reason: classifySqliteError(cause, { message: "Failed to execute statement", operation: "execute" }),
          }),
      })

    const connection: Connection = {
      execute: (query, params, transformRows) =>
        transformRows ? Effect.map(run(query, params), transformRows) : run(query, params),
      executeRaw: (query, params) => run(query, params),
      executeValues: (query, params) => runValues(query, params),
      executeValuesUnprepared: (query, params) => runValues(query, params),
      executeUnprepared: (query, params, transformRows) =>
        transformRows ? Effect.map(run(query, params), transformRows) : run(query, params),
      executeStream: () => Stream.die("executeStream not implemented"),
    }

    const semaphore = yield* Semaphore.make(1)
    const acquirer = semaphore.withPermits(1)(Effect.succeed(connection))
    const transactionAcquirer = Effect.uninterruptibleMask((restore) =>
      Effect.as(restore(semaphore.takeScoped(1)), connection),
    )

    const client = Object.assign(
      (yield* SqlClient.make({
        acquirer,
        compiler,
        transactionAcquirer,
        transactionService: WorkerdTransaction,
        driver: "sqlite-do",
        spanAttributes: [
          ...(options.spanAttributes ? Object.entries(options.spanAttributes) : []),
          [ATTR_DB_SYSTEM_NAME, "sqlite"],
        ],
        transformRows,
      })) as SqliteClient,
      {
        [TypeId]: TypeId,
        config: options,
        withTransaction: makeWithTransaction(native, connection, semaphore),
        // Durable Object SQLite rejects BEGIN/COMMIT/SAVEPOINT; consumers such
        // as the drizzle session detect this and route through withTransaction.
        transactionStatements: false,
      } as const,
    ) satisfies NativeTransactionSqlClient

    return client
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

// Durable Object SQLite throws a plain Error without SQLite result codes.
export const resultCode = (_cause: unknown): number | undefined => undefined
export const errorCode = (_cause: unknown): string | undefined => undefined
