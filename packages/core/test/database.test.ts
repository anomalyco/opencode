import { describe, expect, test } from "bun:test"
import { chmod, stat, writeFile } from "node:fs/promises"
import path from "path"
import { Clock, Context, Effect, Exit, Fiber, Layer, Ref } from "effect"
import { TestClock } from "effect/testing"
import { sql } from "drizzle-orm"
import { Database } from "@opencode/core/database/database"
import { Global } from "@opencode/util/global"
import { tmpdir, tmpdirScoped } from "./fixture/tmpdir"
import { it } from "./lib/effect"

// Read while the connection is open: SQLite may remove the sidecars on close.
const openModes = (filename: string) =>
  Effect.runPromise(
    Effect.gen(function* () {
      yield* Layer.build(Database.layer({ path: filename }))
      return yield* Effect.promise(() =>
        Promise.all(["", "-wal", "-shm"].map(async (suffix) => (await stat(filename + suffix)).mode & 0o777)),
      )
    }).pipe(Effect.scoped, Effect.provideService(Global.Service, Global.make({ data: path.dirname(filename) }))),
  )

describe.skipIf(process.platform === "win32")("Database file permissions", () => {
  test("creates the database and sidecars readable only by the owner", async () => {
    await using tmp = await tmpdir()

    expect(await openModes(path.join(tmp.path, "opencode.db"))).toEqual([0o600, 0o600, 0o600])
  })

  test("tightens an existing database and sidecars", async () => {
    await using tmp = await tmpdir()
    const filename = path.join(tmp.path, "opencode.db")
    await Promise.all(
      ["", "-wal", "-shm"].map(async (suffix) => {
        await writeFile(filename + suffix, "")
        await chmod(filename + suffix, 0o644)
      }),
    )

    expect(await openModes(filename)).toEqual([0o600, 0o600, 0o600])
  })
})

const openDatabase = (filename: string, data: string) =>
  Effect.gen(function* () {
    const ctx = yield* Layer.build(
      Database.layer({ path: filename }).pipe(Layer.provide(Layer.succeed(Global.Service, Global.make({ data })))),
    )
    const db = Context.get(ctx, Database.Service).db
    yield* db.run("PRAGMA busy_timeout = 0")
    return db
  })

const holdWriteLock = (filename: string) =>
  Effect.gen(function* () {
    const sqlite = yield* Effect.promise(() => import("bun:sqlite"))
    return yield* Effect.acquireRelease(
      Effect.sync(() => {
        const holder = new sqlite.Database(filename)
        holder.run("PRAGMA busy_timeout = 0")
        holder.run("BEGIN IMMEDIATE")
        return holder
      }),
      (holder) =>
        Effect.sync(() => {
          if (holder.inTransaction) holder.run("ROLLBACK")
          holder.close()
        }),
    )
  })

describe("Database transaction lock retry", () => {
  it.effect("retries a transaction whose begin cannot take the write lock", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const filename = path.join(tmp.path, "locked.db")
      const db = yield* openDatabase(filename, tmp.path)
      yield* db.run(sql`CREATE TABLE probe (value TEXT)`)
      const holder = yield* holdWriteLock(filename)
      const bodyRuns = yield* Ref.make(0)
      const transaction = yield* db
        .transaction((tx) =>
          Effect.gen(function* () {
            yield* Ref.update(bodyRuns, (count) => count + 1)
            yield* tx.run(sql`INSERT INTO probe VALUES ('once')`)
          }),
        )
        .pipe(Effect.forkChild({ startImmediately: true }))
      yield* Effect.yieldNow
      expect(yield* Ref.get(bodyRuns)).toBe(0)
      expect(transaction.pollUnsafe()).toBeUndefined()

      holder.run("ROLLBACK")
      yield* TestClock.adjust("1 second")
      yield* Fiber.join(transaction)

      expect(yield* Ref.get(bodyRuns)).toBe(1)
      expect(yield* db.all(sql`SELECT value FROM probe`)).toEqual([{ value: "once" }])
    }),
  )

  it.effect("fails with the lock error after 10 seconds when the lock is never released", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const filename = path.join(tmp.path, "never.db")
      const db = yield* openDatabase(filename, tmp.path)
      yield* db.run(sql`CREATE TABLE probe (value TEXT)`)
      yield* holdWriteLock(filename)
      const bodyRuns = yield* Ref.make(0)
      const failedAt = yield* Ref.make(0)
      const started = yield* Clock.currentTimeMillis
      const transaction = yield* db
        .transaction(() => Ref.update(bodyRuns, (count) => count + 1))
        .pipe(
          Effect.flip,
          Effect.tap(() => Clock.currentTimeMillis.pipe(Effect.tap((now) => Ref.set(failedAt, now)))),
          Effect.forkChild({ startImmediately: true }),
        )
      yield* TestClock.adjust("9 seconds")
      expect(transaction.pollUnsafe()).toBeUndefined()
      yield* TestClock.adjust("2 seconds")
      expect(transaction.pollUnsafe()).toBeDefined()
      const error = yield* Fiber.join(transaction)
      expect(error.reason._tag).toBe("LockTimeoutError")
      expect(yield* Ref.get(bodyRuns)).toBe(0)
      const elapsed = (yield* Ref.get(failedAt)) - started
      expect(elapsed).toBeGreaterThanOrEqual(10_000)
      expect(elapsed).toBeLessThan(11_000)
    }),
  )

  it.effect("stops waiting for the write lock when interrupted", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const filename = path.join(tmp.path, "interrupted.db")
      const db = yield* openDatabase(filename, tmp.path)
      yield* db.run(sql`CREATE TABLE probe (value TEXT)`)
      const holder = yield* holdWriteLock(filename)
      const bodyRuns = yield* Ref.make(0)
      const transaction = yield* db
        .transaction(() => Ref.update(bodyRuns, (count) => count + 1))
        .pipe(Effect.forkChild({ startImmediately: true }))
      yield* Effect.yieldNow
      expect(transaction.pollUnsafe()).toBeUndefined()
      yield* Fiber.interrupt(transaction)
      holder.run("ROLLBACK")
      yield* TestClock.adjust("1 second")
      const exit = yield* Fiber.await(transaction)
      expect(Exit.hasInterrupts(exit)).toBe(true)
      expect(yield* Ref.get(bodyRuns)).toBe(0)
      yield* db.transaction((tx) => tx.run(sql`INSERT INTO probe VALUES ('next')`))
      expect(yield* db.all(sql`SELECT value FROM probe`)).toEqual([{ value: "next" }])
    }),
  )

  it.effect("serves a read while another transaction waits for the write lock", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const filename = path.join(tmp.path, "read.db")
      const db = yield* openDatabase(filename, tmp.path)
      yield* db.run(sql`CREATE TABLE probe (value TEXT)`)
      yield* db.run(sql`INSERT INTO probe VALUES ('existing')`)
      const holder = yield* holdWriteLock(filename)
      const waiting = yield* db
        .transaction((tx) => tx.run(sql`INSERT INTO probe VALUES ('waiting')`))
        .pipe(Effect.forkChild({ startImmediately: true }))
      yield* Effect.yieldNow
      expect(waiting.pollUnsafe()).toBeUndefined()

      const read = yield* db
        .all<{ value: string }>(sql`SELECT value FROM probe`)
        .pipe(Effect.forkChild({ startImmediately: true }))
      yield* Effect.yieldNow
      expect(read.pollUnsafe()).toBeDefined()
      expect(yield* Fiber.join(read)).toEqual([{ value: "existing" }])

      holder.run("ROLLBACK")
      yield* TestClock.adjust("1 second")
      yield* Fiber.join(waiting)
      expect(yield* db.all(sql`SELECT value FROM probe ORDER BY value`)).toEqual([
        { value: "existing" },
        { value: "waiting" },
      ])
    }),
  )
})
