import { expect, test } from "bun:test"
import type { SessionInfo } from "@opencode/client/promise"
import { moveCachedSession } from "./inbox-archive"

const session = (id: string, archived?: number) => ({ id, time: { created: 1, updated: 2, archived } }) as SessionInfo

test("an archive event moves a cached row to the archived index", () => {
  const result = moveCachedSession({
    active: [session("a"), session("b")],
    archived: [],
    sessionID: "b",
    archivedAt: 50,
  })

  expect(result.found).toBe(true)
  expect(result.active?.map((item) => item.id)).toEqual(["a"])
  expect(result.archived?.map((item) => [item.id, item.time.archived])).toEqual([["b", 50]])
})

test("an archive event drops the row when the archived index is not loaded", () => {
  const result = moveCachedSession({ active: [session("a")], archived: undefined, sessionID: "a", archivedAt: 50 })

  expect(result.active).toEqual([])
  expect(result.archived).toBeUndefined()
})

test("an unarchive event moves a cached row back to the active index", () => {
  const result = moveCachedSession({ active: [], archived: [session("a", 50)], sessionID: "a", archivedAt: undefined })

  expect(result.active?.map((item) => [item.id, item.time.archived])).toEqual([["a", undefined]])
  expect(result.archived).toEqual([])
})

test("reports a session neither index holds", () => {
  const active = [session("a")]
  const result = moveCachedSession({ active, archived: undefined, sessionID: "z", archivedAt: undefined })

  expect(result.found).toBe(false)
  expect(result.active).toBe(active)
})
