export * as ExecutionLease from "./lease.js"

import { and, eq, gt, isNull, lte, sql } from "drizzle-orm"
import { Cause, Context, Deferred, Effect, Exit, Scope } from "effect"
import type { SqlClient } from "effect/sql/SqlClient"
import type { Database } from "../../database/database.js"
import { OwnershipLost, WriteFence } from "../../database/write-fence.js"
import type { SessionSchema } from "../schema.js"
import { SessionTable } from "../sql.js"
import { ExecutionLeaseTable } from "./lease.sql.js"

const duration = 30_000
const renewal = 10_000
const now = sql`unixepoch('subsec') * 1000`
const deadline = sql`${now} + ${duration}`

export type Token = Readonly<{ key: string; generation: string }>

export type Lease = Token & {
  readonly scope: Scope.Closeable
  readonly lost: Deferred.Deferred<void>
  holders: number
}
export const Current = Context.Reference<ReadonlyMap<string, Lease>>("@opencode/ExecutionLease/Current", {
  defaultValue: () => new Map(),
})

export const RecoveredChild = Context.Reference<
  { readonly lease: Lease; readonly release: Effect.Effect<void> } | undefined
>("@opencode/ExecutionLease/RecoveredChild", {
  defaultValue: () => undefined,
})

export const sessionKey = (id: SessionSchema.ID) => `session:${id}`
const workerPrefix = "worker:"
export const workerKey = (id: SessionSchema.ID) => `${workerPrefix}${id}`
export const liveWorkerTree = (db: Database.Interface["db"]) =>
  db
    .all<{ id: SessionSchema.ID }>(
      sql`
      WITH RECURSIVE live_worker(id) AS (
        SELECT s.id FROM ${ExecutionLeaseTable} AS lease
        JOIN ${SessionTable} AS s ON s.id = substr(lease.key, ${workerPrefix.length + 1})
        WHERE lease.key GLOB ${workerPrefix + "*"} AND lease.expires_at > ${now}
        UNION
        SELECT child.id FROM ${SessionTable} AS child JOIN live_worker ON child.parent_id = live_worker.id
      )
      SELECT id FROM live_worker
    `,
    )
    .pipe(
      Effect.orDie,
      Effect.map((rows) => new Set(rows.map((row) => row.id))),
    )

export const jobKey = (id: string) => `job:${id}`

export const check = (client: SqlClient, leases: ReadonlyMap<string, Token>) =>
  Effect.gen(function* () {
    if (leases.size === 0) return
    const values = [...leases.values()].map((lease) => [lease.key, lease.generation])
    const owned = yield* client
      .unsafe<{ count: number }>(
        `SELECT count(*) AS count FROM execution_lease
         WHERE expires_at > unixepoch('subsec') * 1000
           AND (key, generation) IN (SELECT value ->> 0, value ->> 1 FROM json_each(?))`,
        [JSON.stringify(values)],
      )
      .pipe(Effect.orDie)
    if (owned[0]?.count !== leases.size) return yield* Effect.die(new OwnershipLost())
  })

export const under = <A, E, R>(leases: ReadonlyMap<string, Lease>, effect: Effect.Effect<A, E, R>) =>
  effect.pipe(
    Effect.provideService(Current, leases),
    Effect.provideService(WriteFence, leases.size ? (client) => check(client, leases) : undefined),
  )

export const checkCurrent = Effect.fnUntraced(function* (db: Database.Interface["db"]) {
  yield* check(db.$client, yield* Current)
})

const byGeneration = (lease: Token) =>
  and(eq(ExecutionLeaseTable.key, lease.key), eq(ExecutionLeaseTable.generation, lease.generation))

const tryAcquire = Effect.fnUntraced(function* (
  db: Database.Interface["db"],
  key: string,
  freshSession?: SessionSchema.ID,
) {
  const generation = crypto.randomUUID()
  const insert = db.insert(ExecutionLeaseTable)
  // Fresh work must not consume a suspended claim ahead of the recovery sweep.
  const eligible = freshSession
    ? insert.select(
        db
          .select({
            key: sql<string>`${key}`.as("key"),
            generation: sql<string>`${generation}`.as("generation"),
            expires_at: deadline.as("expires_at"),
          })
          .from(SessionTable)
          .where(and(eq(SessionTable.id, freshSession), isNull(SessionTable.time_suspended))),
      )
    : insert.values({ key, generation, expires_at: deadline })
  const result = yield* eligible
    .onConflictDoUpdate({
      target: ExecutionLeaseTable.key,
      set: { generation, expires_at: deadline },
      setWhere: lte(ExecutionLeaseTable.expires_at, now),
    })
    .returning({ generation: ExecutionLeaseTable.generation })
    .get()
    .pipe(Effect.orDie)
  return result ? generation : undefined
})

export const isCurrent = (db: Database.Interface["db"], lease: Token) =>
  db
    .select({ generation: ExecutionLeaseTable.generation })
    .from(ExecutionLeaseTable)
    .where(and(byGeneration(lease), gt(ExecutionLeaseTable.expires_at, now)))
    .get()
    .pipe(Effect.orDie, Effect.map(Boolean))

export const release = (db: Database.Interface["db"], lease: Token) =>
  db.delete(ExecutionLeaseTable).where(byGeneration(lease)).run().pipe(Effect.orDie, Effect.asVoid)

export const renew = (db: Database.Interface["db"], lease: Token) =>
  db
    .update(ExecutionLeaseTable)
    .set({ expires_at: deadline })
    .where(and(byGeneration(lease), gt(ExecutionLeaseTable.expires_at, now)))
    .returning({ generation: ExecutionLeaseTable.generation })
    .get()
    .pipe(Effect.orDie, Effect.map(Boolean))

export const retain = Effect.fnUntraced(function* (lease: Lease, scope: Scope.Scope) {
  if (lease.scope.state._tag === "Closed") return yield* Effect.die(new OwnershipLost())
  lease.holders++
  yield* Scope.addFinalizer(
    scope,
    Effect.suspend(() => {
      lease.holders--
      return lease.holders === 0 ? Scope.close(lease.scope, Exit.void) : Effect.void
    }),
  )
})

export function reserve(db: Database.Interface["db"], key: string, freshSession?: SessionSchema.ID) {
  return Effect.uninterruptible(
    Effect.gen(function* () {
      const holder = yield* Effect.scope
      const generation = yield* tryAcquire(db, key, freshSession)
      if (!generation) return
      const lease = {
        key,
        generation,
        scope: yield* Scope.make(),
        lost: yield* Deferred.make<void>(),
        holders: 0,
      }
      yield* Scope.addFinalizer(lease.scope, under(new Map(), release(db, lease)))
      yield* retain(lease, holder)
      const heartbeat = Effect.gen(function* () {
        while (true) {
          yield* Effect.sleep(renewal)
          if (!(yield* renew(db, lease))) break
        }
      }).pipe(
        Effect.onExit((exit) =>
          Exit.isFailure(exit) && Cause.hasInterruptsOnly(exit.cause)
            ? Effect.void
            : Deferred.succeed(lease.lost, undefined),
        ),
      )
      yield* under(new Map(), heartbeat).pipe(Effect.interruptible, Effect.forkIn(lease.scope))
      return lease
    }),
  )
}

export function run<A, E, R>(leases: ReadonlyMap<string, Lease>, work: Effect.Effect<A, E, R>) {
  const loss = [...leases.values()].map((lease) => Deferred.await(lease.lost))
  return under(
    leases,
    loss.length === 0
      ? work
      : Effect.raceFirst(work, Effect.raceAll(loss).pipe(Effect.andThen(Effect.die(new OwnershipLost())))),
  )
}
