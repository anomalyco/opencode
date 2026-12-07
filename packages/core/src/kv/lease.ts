export * as LeaderLease from "./lease.js"

import { and, eq, sql } from "drizzle-orm"
import { Effect } from "effect"
import { Database } from "../database/database.js"
import { KVTable } from "./sql.js"

export interface Options {
  /** The KV key the lease lives at. */
  readonly key: string
  /** Names this holder: only it may claim a lease it holds, and only it may give one up. */
  readonly owner: string
  /** How long a claim holds without a heartbeat, in milliseconds. */
  readonly ttl: number
}

export interface Interface {
  /** Takes the lease when it is free, expired or already ours. */
  readonly claim: (now: number) => Effect.Effect<boolean>
  /** Gives the lease up only while it is ours. */
  readonly release: Effect.Effect<void>
}

export const make = (options: Options): Effect.Effect<Interface, never, Database.Service> =>
  Effect.gen(function* () {
    const db = (yield* Database.Service).db
    return {
      claim: (now: number) => {
        const value = { owner: options.owner, until: now + options.ttl }
        return db
          .insert(KVTable)
          .values({ key: options.key, value, time_created: now, time_updated: now })
          .onConflictDoUpdate({
            target: KVTable.key,
            set: { value, time_updated: now },
            where: sql`json_extract(${KVTable.value}, '$.owner') = ${options.owner} or json_extract(${KVTable.value}, '$.until') <= ${now}`,
          })
          .returning({ key: KVTable.key })
          .get()
          .pipe(
            Effect.orDie,
            Effect.map((row) => row !== undefined),
          )
      },
      release: db
        .delete(KVTable)
        .where(and(eq(KVTable.key, options.key), sql`json_extract(${KVTable.value}, '$.owner') = ${options.owner}`))
        .run()
        .pipe(Effect.ignore),
    } satisfies Interface
  })
