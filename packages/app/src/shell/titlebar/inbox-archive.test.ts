import { expect, test } from "bun:test"
import type { SessionInfo } from "@opencode/client/promise"
import { createSessionRecency } from "@/runtime/server/data"
import { moveInboxSession } from "./inbox-archive"

const session = (id: string, opts: { archived?: number; parentID?: string; updated?: number } = {}) =>
  // SAFETY: moveInboxSession only reads id, parentID, and time; other SessionInfo fields are spread through untouched.
  ({
    id,
    parentID: opts.parentID,
    time: { created: 1, updated: opts.updated ?? 2, archived: opts.archived },
  }) as SessionInfo

test("archive moves a cached root row to the archived index", () => {
  const result = moveInboxSession({
    active: [session("a"), session("b")],
    archived: [],
    sessionID: "b",
    archivedAt: 50,
  })

  expect(result.found).toBe(true)
  expect(result.active?.map((item) => item.id)).toEqual(["a"])
  expect(result.archived?.map((item) => [item.id, item.time.archived])).toEqual([["b", 50]])
})

test("archive drops the row when the archived index is not loaded", () => {
  const result = moveInboxSession({
    active: [session("a")],
    archived: undefined,
    sessionID: "a",
    archivedAt: 50,
  })

  expect(result.found).toBe(true)
  expect(result.active).toEqual([])
  expect(result.archived).toBeUndefined()
})

test("unarchive moves a cached row back to the active index", () => {
  const result = moveInboxSession({
    active: [],
    archived: [session("a", { archived: 50 })],
    sessionID: "a",
    archivedAt: undefined,
  })

  expect(result.found).toBe(true)
  expect(result.active?.map((item) => [item.id, item.time.archived])).toEqual([["a", undefined]])
  expect(result.archived).toEqual([])
})

test("moves a session found only in known into the loaded target index", () => {
  const result = moveInboxSession({
    active: [session("a")],
    archived: [],
    sessionID: "b",
    archivedAt: 50,
    known: session("b"),
  })

  expect(result.found).toBe(true)
  expect(result.active?.map((item) => item.id)).toEqual(["a"])
  expect(result.archived?.map((item) => [item.id, item.time.archived])).toEqual([["b", 50]])
})

test("ignores subagent sessions", () => {
  const active = [session("a")]
  const archived: SessionInfo[] = []

  const result = moveInboxSession({
    active,
    archived,
    sessionID: "sub",
    archivedAt: undefined,
    known: session("sub", { parentID: "a" }),
  })

  expect(result.found).toBe(true)
  expect(result.active).toBe(active)
  expect(result.archived).toBe(archived)
})

test("reports a session neither index nor known holds", () => {
  const active = [session("a")]

  const result = moveInboxSession({
    active,
    archived: undefined,
    sessionID: "z",
    archivedAt: undefined,
  })

  expect(result.found).toBe(false)
  expect(result.active).toBe(active)
  expect(result.archived).toBeUndefined()
})

test("strips projected send recency when moving into the cache", () => {
  const recency = createSessionRecency()
  const raw = session("a", { updated: 10 })
  recency.acceptSend("a", raw, 999)
  const [projected] = recency.apply([raw])

  expect(projected.time.updated).toBe(999)

  const result = moveInboxSession({
    active: [raw],
    archived: [],
    sessionID: "a",
    archivedAt: 50,
    known: projected,
  })

  expect(result.archived?.[0]?.time.updated).toBe(10)
  expect(result.archived?.[0]?.time.archived).toBe(50)

  const fromKnown = moveInboxSession({
    active: [],
    archived: [],
    sessionID: "a",
    archivedAt: 50,
    known: projected,
  })

  expect(fromKnown.archived?.[0]?.time.updated).toBe(10)
})
