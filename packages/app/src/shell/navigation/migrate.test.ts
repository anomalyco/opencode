import { describe, expect, test } from "bun:test"
import { ServerConnection } from "@/runtime/server/registry"
import { EMPTY_PINS, type PinsState } from "@/shell/tabs/pins"
import { tabKey, type Tab } from "@/shell/tabs/tabs"
import { DEFAULT_TAB_GROUPS_STATE, type TabGroupsState } from "@/shell/titlebar/tab-groups"
import { EMPTY_NAVIGATION_GROUPS, navigationKey, type NavigationGroups } from "./contract"
import { migratePins, migrateTabGroups } from "./migrate"

const local = ServerConnection.Key.make("local")

const remote = ServerConnection.Key.make("https://remote.example.com")

const session = (sessionId: string, server = local): Tab => ({ type: "session", server, sessionId })

const draft: Tab = { type: "draft", draftID: "d1", server: local, directory: "/repo" }

const a = session("a")

const b = session("b")

const c = session("c", remote)

const d = session("d")

const key = (tab: Tab) => (tab.type === "session" ? navigationKey(tab.server, tab.sessionId) : "")

const old: TabGroupsState = {
  ...DEFAULT_TAB_GROUPS_STATE,
  mode: "none",
  manualGroups: [
    { id: "g1", name: "Docs", color: "pink" },
    { id: "g2", name: "Bugs", color: "green" },
    { id: "g3", name: "Empty", color: "blue" },
  ],
  manualAssignments: {
    [tabKey(c)]: "g2",
    [tabKey(a)]: "g1",
    [tabKey(b)]: "g1",
    [tabKey(draft)]: "g2",
    [tabKey(d)]: "gone",
    [tabKey(session("closed"))]: "g1",
  },
}

describe("migrateTabGroups", () => {
  test("copies manual groups with their sessions, in tab order, dropping drafts, unknown groups and closed tabs", () => {
    const next = migrateTabGroups(old, [a, draft, c, b, d], EMPTY_NAVIGATION_GROUPS)

    expect(next).toEqual({
      groups: [
        { id: "g1", name: "Docs", color: "pink" },
        { id: "g2", name: "Bugs", color: "green" },
      ],
      membership: { [key(a)]: "g1", [key(c)]: "g2", [key(b)]: "g1" },
      order: [key(a), key(c), key(b)],
    })
  })

  test("keeps the groups and memberships already in navigation.groups", () => {
    const current: NavigationGroups = {
      groups: [
        { id: "g1", name: "Renamed", color: "gray" },
        { id: "own", name: "Own", color: "blue" },
      ],
      membership: { [key(a)]: "own" },
      order: [key(b)],
    }

    const next = migrateTabGroups(old, [a, b, c], current)

    expect(next.groups.map((group) => group.name)).toEqual(["Renamed", "Own", "Bugs"])
    expect(next.membership).toEqual({ [key(a)]: "own", [key(b)]: "g1", [key(c)]: "g2" })
    expect(next.order).toEqual([key(b), key(c)])
  })

  test("returns the same state on a second run and when there is nothing to move", () => {
    const once = migrateTabGroups(old, [a, b, c], EMPTY_NAVIGATION_GROUPS)

    expect(migrateTabGroups(old, [a, b, c], once)).toBe(once)
    expect(migrateTabGroups(DEFAULT_TAB_GROUPS_STATE, [a, b], EMPTY_NAVIGATION_GROUPS)).toBe(EMPTY_NAVIGATION_GROUPS)
  })
})

const pins: PinsState = {
  items: [
    { type: "session", server: local, sessionId: "a" },
    {
      type: "group",
      id: "f1",
      name: "Release",
      color: "orange",
      sessions: [
        { server: local, sessionId: "b" },
        { server: remote, sessionId: "c" },
      ],
    },
    { type: "group", id: "f2", name: "Later", color: "purple", sessions: [{ server: local, sessionId: "d" }] },
  ],
  collapsed: { f2: true },
}

describe("migratePins", () => {
  test("copies each folder into a manual group and leaves the folders in place", () => {
    const next = migratePins([], pins, EMPTY_NAVIGATION_GROUPS)

    expect(next.pins).toBe(pins)
    expect(next.groups).toEqual({
      groups: [
        { id: "f1", name: "Release", color: "orange" },
        { id: "f2", name: "Later", color: "purple" },
      ],
      membership: { [key(b)]: "f1", [key(c)]: "f1", [key(d)]: "f2" },
      order: [key(b), key(c), key(d)],
    })
  })

  test("appends Recent's pins as plain pins, skipping ones already pinned, repeated or malformed", () => {
    const recent = [`local\0a`, `local\0e`, "malformed", `\0f`, `local\0`, `${remote}\0c`, `${remote}\0g`, `local\0e`]

    const next = migratePins(recent, pins, EMPTY_NAVIGATION_GROUPS)

    expect(next.pins).toEqual({
      items: [
        ...pins.items,
        { type: "session", server: local, sessionId: "e" },
        { type: "session", server: remote, sessionId: "g" },
      ],
      collapsed: { f2: true },
    })
  })

  test("keeps memberships already in navigation.groups", () => {
    const groups: NavigationGroups = {
      groups: [{ id: "own", name: "Own", color: "blue" }],
      membership: { [key(d)]: "own" },
      order: [],
    }

    const next = migratePins([], pins, groups)

    expect(next.groups.groups.map((group) => group.id)).toEqual(["own", "f1"])
    expect(next.groups.membership[key(d)]).toBe("own")
  })

  test("a session in two folders joins the first", () => {
    const twice: PinsState = {
      ...pins,
      items: [
        ...pins.items,
        { type: "group", id: "f3", name: "Again", color: "gray", sessions: [{ server: local, sessionId: "b" }] },
      ],
    }

    const next = migratePins([], twice, EMPTY_NAVIGATION_GROUPS)

    expect(next.groups.membership[key(b)]).toBe("f1")
    expect(next.groups.groups.map((group) => group.id)).toEqual(["f1", "f2"])
    expect(next.groups.order).toEqual([key(b), key(c), key(d)])
  })

  test("returns the same objects on a second run and with nothing to move", () => {
    const once = migratePins([`local\0e`], pins, EMPTY_NAVIGATION_GROUPS)

    const twice = migratePins([`local\0e`], once.pins, once.groups)

    expect(twice.pins).toBe(once.pins)
    expect(twice.groups).toBe(once.groups)

    const none = migratePins([], EMPTY_PINS, EMPTY_NAVIGATION_GROUPS)

    expect(none.pins).toBe(EMPTY_PINS)
    expect(none.groups).toBe(EMPTY_NAVIGATION_GROUPS)
  })
})
