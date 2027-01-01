import { Database } from "bun:sqlite"
import { expect, test } from "bun:test"
import "#sqlite"

test("keeps more statements prepared than one agent step runs", () => {
  using db = new Database(":memory:")
  const sql = Array.from({ length: 100 }, (_, index) => `SELECT ${index}`)
  const prepared = sql.map((query) => db.query(query))
  expect(sql.every((query, index) => db.query(query) === prepared[index])).toBe(true)
})
