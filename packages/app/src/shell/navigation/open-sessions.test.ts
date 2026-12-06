import { describe, expect, test } from "bun:test"
import { ServerConnection } from "@/runtime/server/registry"
import { navigationKey, type NavSession } from "./model"
import { autoArchiveCandidates } from "./archive"
import { OPEN_SESSIONS_REFRESH, OPEN_SESSIONS_STALE, openElsewhere, publishOpen, withoutWindow } from "./open-sessions"

const NOW = 1_800_000_000_000

const day = 24 * 60 * 60 * 1000

const LOCAL = ServerConnection.Key.make("local")

const key = (id: string) => navigationKey(LOCAL, id)

const session = (id: string): NavSession => ({
  key: key(id),
  id,
  server: LOCAL,
  title: id,
  projectID: "app",
  directory: "/repo/app",
  worktree: undefined,
  parentID: undefined,
  created: NOW - 60 * day,
  activity: NOW - 40 * day,
  archived: false,
  status: "idle",
  muted: false,
})

describe("open sessions across windows", () => {
  test("auto-archive in one window keeps a session open only in another", () => {
    const shared = publishOpen(publishOpen({}, "b", [key("open-in-b")], NOW), "a", [key("open-in-a")], NOW)

    const sessions = [session("open-in-a"), session("open-in-b"), session("closed")]

    const candidates = autoArchiveCandidates(sessions, { autoArchive: "7" }, NOW, {
      pins: [],
      open: [key("open-in-a"), ...openElsewhere(shared, "a", NOW)],
      selected: undefined,
    })

    expect(openElsewhere(shared, "a", NOW)).toEqual([key("open-in-b")])
    expect(candidates).toEqual([key("closed")])
  })

  test("publishing the same rows again returns the same object until the entry needs a refresh", () => {
    const state = publishOpen({}, "a", [key("x")], NOW)

    expect(publishOpen(state, "a", [key("x")], NOW + 1000)).toBe(state)
    expect(publishOpen(state, "a", [key("x"), key("y")], NOW + 1000)).toEqual({
      a: { keys: [key("x"), key("y")], at: NOW + 1000 },
    })
    expect(publishOpen(state, "a", [key("x")], NOW + OPEN_SESSIONS_REFRESH)).toEqual({
      a: { keys: [key("x")], at: NOW + OPEN_SESSIONS_REFRESH },
    })
  })

  test("the entry holds a copy of the rows, not the caller's array", () => {
    const keys = [key("x")]

    expect(publishOpen({}, "a", keys, NOW).a?.keys).not.toBe(keys)
  })

  test("an entry another window's write dropped is written again", () => {
    expect(publishOpen({ b: { keys: [], at: NOW } }, "a", [key("x")], NOW)).toEqual({
      b: { keys: [], at: NOW },
      a: { keys: [key("x")], at: NOW },
    })
  })

  test("a window that went away without removing its entry stops counting and is pruned", () => {
    const state = { gone: { keys: [key("x")], at: NOW - OPEN_SESSIONS_STALE } }

    expect(openElsewhere(state, "a", NOW)).toEqual([])
    expect(publishOpen(state, "a", [], NOW)).toEqual({ a: { keys: [], at: NOW } })
  })

  test("a closing window removes its entry", () => {
    const state = publishOpen({ b: { keys: [key("y")], at: NOW } }, "a", [key("x")], NOW)

    expect(withoutWindow(state, "a")).toEqual({ b: { keys: [key("y")], at: NOW } })
    expect(withoutWindow(state, "missing")).toBe(state)
  })
})
