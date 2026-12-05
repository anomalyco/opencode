import { Database } from "bun:sqlite"
import type { DurableObjectStorage } from "@opencode/core/database/sqlite.workerd"

// Emulates the Durable Object storage API over bun:sqlite so the workerd
// adapter and the workerd server profile can be verified without workerd or
// Cloudflare runtime dependencies.
export const makeDurableObjectStorage = () => {
  const native = new Database(":memory:")
  // Durable Object SQLite compiles with SQLITE_DEFAULT_FOREIGN_KEYS=1 and rejects toggling it via PRAGMA.
  native.run("PRAGMA foreign_keys = ON")
  let alarmAt: number | null = null
  const toSqlStorageValue = (value: unknown) => {
    if (!(value instanceof Uint8Array)) return value as ArrayBuffer | string | number | null
    const buffer = new ArrayBuffer(value.byteLength)
    new Uint8Array(buffer).set(value)
    return buffer
  }
  return {
    sql: {
      exec(query: string, ...bindings: Array<unknown>) {
        // Durable Object SQLite rejects a statement with more than 100 bound parameters.
        if (bindings.length > 100) throw new Error(`too many SQL variables: ${bindings.length}`)
        if (/^\s*pragma\s+(?:\w+\.)?foreign_keys\b/i.test(query)) throw new Error("not authorized")
        const statement = native.query(query)
        const rows = (statement.values(...(bindings as never[])) ?? []).map((row) => row.map(toSqlStorageValue))
        const columnNames = statement.columnNames
        return {
          columnNames,
          raw: () => rows[Symbol.iterator](),
          toArray: () => rows.map((row) => Object.fromEntries(columnNames.map((name, i) => [name, row[i]]))),
        }
      },
    },
    transaction<T>(closure: (txn: { rollback(): void }) => Promise<T>): Promise<T> {
      // Durable Object SQLite commits any implicit turn transaction before opening storage.transaction(...),
      // which resets transaction-scoped PRAGMA defer_foreign_keys back to 0.
      native.run("PRAGMA defer_foreign_keys = OFF")
      native.run("BEGIN")
      let rolledBack = false
      return closure({ rollback: () => (rolledBack = true) }).then(
        (result) => {
          native.run(rolledBack ? "ROLLBACK" : "COMMIT")
          return result
        },
        (error) => {
          native.run("ROLLBACK")
          throw error
        },
      )
    },
    transactionSync<T>(closure: () => T): T {
      return native.transaction(closure)()
    },
    async setAlarm(scheduledTime: number | Date): Promise<void> {
      alarmAt = scheduledTime instanceof Date ? scheduledTime.getTime() : scheduledTime
    },
    async deleteAlarm(): Promise<void> {
      alarmAt = null
    },
    async getAlarm(): Promise<number | null> {
      return alarmAt
    },
  } satisfies DurableObjectStorage & { getAlarm(): Promise<number | null> }
}
