export * as KV from "./kv.js"

import { and, asc, eq, gt, gte, lt, sql } from "drizzle-orm"
import { Context, Effect, Layer, Option, Schema } from "effect"
import { Database } from "./database/database.js"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { KVTable } from "./kv/sql.js"
import { ExecutionProcessTable } from "./session/sql.js"

export type Value = Schema.Json

export interface Entry {
  readonly key: string
  readonly value: Value
}

export interface ScanOptions {
  readonly prefix: string
  readonly after?: string
  readonly limit?: number
}

export interface ScanResult {
  readonly entries: readonly Entry[]
  readonly next?: string
}

export interface Interface {
  readonly get: (key: string, options?: { onInvalid: Value }) => Effect.Effect<Value | undefined>
  readonly set: (key: string, value: Value) => Effect.Effect<void>
  readonly compareAndSet: (
    key: string,
    expected: Value,
    next: Value | undefined,
    options?: { readonly ownerID?: string; readonly ownerGeneration?: number },
  ) => Effect.Effect<boolean>
  readonly remove: (key: string) => Effect.Effect<void>
  readonly scan: (options: ScanOptions) => Effect.Effect<ScanResult>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/KV") {}

/** Every entry under `prefix`, following `scan`'s pages in key order. */
export const scanAll = Effect.fn("KV.scanAll")(function* (kv: Interface, prefix: string, limit?: number) {
  const entries: Entry[] = []
  let after: string | undefined
  while (true) {
    const page = yield* kv.scan({ prefix, after, limit })
    entries.push(...page.entries)
    if (page.next === undefined) return entries
    after = page.next
  }
})

// Keep Drizzle's single JSON.parse, but isolate parse failures to the row being decoded.
const decoded = sql<string>`${KVTable.value}`.mapWith(Option.liftThrowable(KVTable.value.mapFromDriverValue))

const readValue = Effect.fnUntraced(function* (key: string, value: Option.Option<Value>) {
  if (Option.isSome(value)) return Option.some(value.value)
  yield* Effect.logWarning("Invalid JSON in KV entry", { key })
  return Option.none<Value>()
})

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const db = (yield* Database.Service).db
    return Service.of({
      get: Effect.fn("KV.get")(function* (key, options) {
        const row = yield* db
          .select({ value: decoded })
          .from(KVTable)
          .where(eq(KVTable.key, key))
          .get()
          .pipe(Effect.orDie)
        if (!row) return
        const value = yield* readValue(key, row.value)
        return Option.isSome(value) ? value.value : options?.onInvalid
      }),
      set: Effect.fn("KV.set")(function* (key, value) {
        yield* db
          .insert(KVTable)
          .values({ key, value })
          .onConflictDoUpdate({ target: KVTable.key, set: { value, time_updated: Date.now() } })
          .run()
          .pipe(Effect.orDie)
      }),
      compareAndSet: Effect.fn("KV.compareAndSet")(function* (key, expected, next, options) {
        return yield* db
          .transaction((tx) =>
            Effect.gen(function* () {
              if (options?.ownerID !== undefined) {
                const owner = yield* tx
                  .select()
                  .from(ExecutionProcessTable)
                  .where(eq(ExecutionProcessTable.id, options.ownerID))
                  .get()
                  .pipe(Effect.orDie)
                if (
                  owner &&
                  (options.ownerGeneration === undefined ||
                    options.ownerGeneration === 0 ||
                    owner.generation === options.ownerGeneration) &&
                  owner.retired_at === null &&
                  owner.heartbeat_expires_at > Date.now()
                ) {
                  return false
                }
              }
              const current = yield* tx
                .select({ value: KVTable.value })
                .from(KVTable)
                .where(eq(KVTable.key, key))
                .get()
                .pipe(Effect.orDie)
              if (canonicalJson(current?.value) !== canonicalJson(expected)) return false
              if (next === undefined) {
                yield* tx.delete(KVTable).where(eq(KVTable.key, key)).run().pipe(Effect.orDie)
              } else {
                yield* tx
                  .insert(KVTable)
                  .values({ key, value: next })
                  .onConflictDoUpdate({ target: KVTable.key, set: { value: next, time_updated: Date.now() } })
                  .run()
                  .pipe(Effect.orDie)
              }
              return true
            }),
          )
          .pipe(Effect.orDie)
      }),
      remove: Effect.fn("KV.remove")(function* (key) {
        yield* db.delete(KVTable).where(eq(KVTable.key, key)).run().pipe(Effect.orDie)
      }),
      scan: Effect.fn("KV.scan")(function* (options) {
        const limit = Number.isNaN(options.limit) ? 100 : Math.min(Math.max(Math.floor(options.limit ?? 100), 1), 1000)
        const end = prefixEnd(options.prefix)
        const rows = yield* db
          .select({ key: KVTable.key, value: decoded })
          .from(KVTable)
          .where(
            and(
              options.prefix === "" ? undefined : gte(KVTable.key, options.prefix),
              end === undefined ? undefined : lt(KVTable.key, end),
              options.after === undefined ? undefined : gt(KVTable.key, options.after),
            ),
          )
          .orderBy(asc(KVTable.key))
          .limit(limit + 1)
          .all()
          .pipe(Effect.orDie)
        const entries: Entry[] = []
        for (const row of rows.slice(0, limit)) {
          const value = yield* readValue(row.key, row.value)
          if (Option.isSome(value)) entries.push({ key: row.key, value: value.value })
        }
        if (rows.length <= limit) return { entries }
        return { entries, next: rows[limit - 1].key }
      }),
    })
  }),
)

function canonicalJson(value: Value | undefined): string {
  if (Array.isArray(value)) return `[${value.map(canonicalJson).join(",")}]`
  if (value !== null && typeof value === "object") {
    return `{${Object.keys(value)
      .sort()
      .map((key) => `${JSON.stringify(key)}:${canonicalJson((value as Record<string, Value>)[key])}`)
      .join(",")}}`
  }
  return JSON.stringify(value)
}

export function prefixEnd(prefix: string) {
  const points = Array.from(prefix)
  const index = points.findLastIndex((value) => value.codePointAt(0)! < 0x10ffff)
  if (index < 0) return undefined
  return `${points.slice(0, index).join("")}${String.fromCodePoint(points[index].codePointAt(0)! + 1)}`
}

export const node = makeGlobalNode({ service: Service, layer, deps: [Database.node] })
