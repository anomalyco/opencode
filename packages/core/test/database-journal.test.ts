import { expect, test } from "bun:test"
import { Database } from "bun:sqlite"
import path from "node:path"
import { tmpdir } from "./fixture/tmpdir"
import { journalMode } from "../src/database/journal"

test.each([
  { name: "NFS", type: 0x6969 },
  { name: "Lustre", type: 0x0bd00bd0 },
  { name: "GPFS", type: 0x47504653 },
])("switches an existing WAL database to rollback journaling on Linux $name", async ({ type }) => {
  await using tmp = await tmpdir()
  const filename = path.join(tmp.path, "journal.db")
  {
    using db = new Database(filename)
    db.exec("PRAGMA journal_mode = WAL")
    db.exec("CREATE TABLE probe (value INTEGER)")
    db.exec("INSERT INTO probe VALUES (42)")
  }

  const journal = journalMode(type)
  expect(journal.disableWAL).toBe(true)
  using db = new Database(filename)
  expect(db.query("PRAGMA journal_mode").get()).toEqual({ journal_mode: "wal" })
  db.exec(journal.mode)
  db.exec(journal.sync)
  expect(db.query("PRAGMA journal_mode").get()).toEqual({ journal_mode: "delete" })
  expect(db.query("PRAGMA synchronous").get()).toEqual({ synchronous: 2 })
  expect(db.query("SELECT value FROM probe").get()).toEqual({ value: 42 })
})

test.each([0xef53, 0x58465342, 0x65735546, 0])("keeps WAL for filesystem type %i", (type) => {
  expect(journalMode(type).disableWAL).toBe(false)
  expect(journalMode(type).mode).toBe("PRAGMA journal_mode = WAL")
})
