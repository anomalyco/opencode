import { describe, expect, test } from "bun:test"
import { chmod, stat, writeFile } from "node:fs/promises"
import path from "path"
import { Effect, Layer } from "effect"
import { Database } from "@opencode/core/database/database"
import { Global } from "@opencode/util/global"
import { tmpdir } from "./fixture/tmpdir"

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

describe("Database bootstrap lock handling", () => {
  test("waits for a transient exclusive lock held by another process during bootstrap", async () => {
    await using tmp = await tmpdir()
    const filename = path.join(tmp.path, "opencode.db")
    const holder = Bun.spawn(
      [
        process.execPath,
        "-e",
        [
          'import { Database } from "bun:sqlite"',
          "const db = new Database(process.argv[1])",
          'db.run("PRAGMA locking_mode = EXCLUSIVE")',
          'db.run("PRAGMA journal_mode = WAL")',
          'db.run("CREATE TABLE IF NOT EXISTS _holder (id INTEGER)")',
          'db.run("BEGIN IMMEDIATE")',
          'db.run("INSERT INTO _holder VALUES (1)")',
          'db.run("COMMIT")',
          'console.log("LOCKED")',
          "await Bun.sleep(7500)",
          "db.close()",
        ].join("\n"),
        filename,
      ],
      { stdout: "pipe", stderr: "inherit" },
    )

    try {
      const reader = holder.stdout.getReader()
      const signal = await reader.read()
      expect(new TextDecoder().decode(signal.value)).toContain("LOCKED")
      reader.releaseLock()

      const timeout = await Effect.runPromise(
        Effect.gen(function* () {
          const { db } = yield* Database.Service
          const row = yield* db.get<{ timeout: number }>("PRAGMA busy_timeout")
          return row?.timeout
        }).pipe(
          Effect.provide(Database.layer({ path: filename })),
          Effect.scoped,
          Effect.provideService(Global.Service, Global.make({ data: tmp.path })),
        ),
      )
      expect(timeout).toBe(5000)
    } finally {
      await holder.exited
    }
  })
})
