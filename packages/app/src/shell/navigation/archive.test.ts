import { describe, expect, test } from "bun:test"
import { ServerConnection } from "@/runtime/server/registry"
import {
  DEFAULT_NAVIGATION,
  EMPTY_FILTERS,
  EMPTY_NAVIGATION_GROUPS,
  draftKey,
  navigationKey,
  type ArchiveKeep,
  type NavigationKey,
  type NavigationSettings,
  type NavSession,
  type RowKey,
} from "./model"
import { autoArchiveCandidates, navigationArchive, nextAfterRemoval, transitionAutoArchive } from "./archive"
import { navigationView } from "./view"

const NOW = 1_800_000_000_000

const day = 24 * 60 * 60 * 1000

const LOCAL = ServerConnection.Key.make("local")

const REMOTE = ServerConnection.Key.make("remote")

const key = (id: string, server = LOCAL) => navigationKey(server, id)

const session = (id: string, patch: Partial<NavSession> = {}): NavSession => ({
  key: key(id, patch.server ?? LOCAL),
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
  ...patch,
})

const NONE: ArchiveKeep = { pins: [], open: [], selected: undefined }

const week = { autoArchive: "7" as const }

describe("autoArchiveCandidates", () => {
  test("Never takes nothing", () => {
    expect(autoArchiveCandidates([session("a")], { autoArchive: "never" }, NOW, NONE)).toEqual([])
  })

  test("takes roots older than the chosen days, in order", () => {
    const sessions = [
      session("old"),
      session("fresh", { activity: NOW - 6 * day }),
      session("month", { activity: NOW - 31 * day }),
    ]

    expect(autoArchiveCandidates(sessions, week, NOW, NONE)).toEqual([key("old"), key("month")])
    expect(autoArchiveCandidates(sessions, { autoArchive: "30" }, NOW, NONE)).toEqual([key("old"), key("month")])
    expect(autoArchiveCandidates([session("edge", { activity: NOW - 7 * day })], week, NOW, NONE)).toEqual([])
  })

  test("skips archived sessions and never takes a subagent itself", () => {
    const sessions = [session("archived", { archived: true }), session("child", { parentID: "archived" })]

    expect(autoArchiveCandidates(sessions, week, NOW, NONE)).toEqual([])
  })

  test("keeps sessions that need you or run", () => {
    const sessions = [
      session("approval", { status: "approval" }),
      session("question", { status: "question" }),
      session("working", { status: "working" }),
      session("failed", { status: "failed" }),
      session("unread", { status: "unread" }),
    ]

    expect(autoArchiveCandidates(sessions, week, NOW, NONE)).toEqual([key("failed"), key("unread")])
  })

  test("keeps roots whose descendants need you, run or were active lately", () => {
    const sessions = [
      session("asks"),
      session("asks-child", { parentID: "asks" }),
      session("asks-grandchild", { parentID: "asks-child", status: "question" }),
      session("runs"),
      session("runs-child", { parentID: "runs", status: "working" }),
      session("busy"),
      session("busy-child", { parentID: "busy", activity: NOW - day }),
      session("quiet"),
      session("quiet-child", { parentID: "quiet" }),
    ]

    expect(autoArchiveCandidates(sessions, week, NOW, NONE)).toEqual([key("quiet")])
  })

  test("matches parents on the same server only", () => {
    const sessions = [session("a"), session("child", { server: REMOTE, parentID: "a", status: "working" })]

    expect(autoArchiveCandidates(sessions, week, NOW, NONE)).toEqual([key("a")])
  })

  test("keeps pinned, open and selected sessions and families", () => {
    const sessions = [
      session("pinned"),
      session("open"),
      session("selected"),
      session("parent"),
      session("child", { parentID: "parent" }),
      session("free"),
    ]

    const keep: ArchiveKeep = {
      pins: [key("pinned")],
      open: [key("open"), draftKey("d")],
      selected: key("child"),
    }

    expect(autoArchiveCandidates(sessions, week, NOW, keep)).toEqual([key("selected"), key("free")])
    expect(autoArchiveCandidates(sessions, week, NOW, { ...keep, selected: key("selected") })).toEqual([
      key("parent"),
      key("free"),
    ])
  })
})

const view = (sessions: NavSession[], settings: Partial<NavigationSettings> = {}) =>
  navigationView(
    {
      sessions,
      drafts: [],
      pins: [],
      groups: EMPTY_NAVIGATION_GROUPS,
      selected: undefined,
      open: [],
      now: NOW,
      servers: [{ key: LOCAL, name: "Local" }],
      projects: [],
      view: { filters: EMPTY_FILTERS, collapsed: {}, expanded: {} },
    },
    { ...DEFAULT_NAVIGATION, show: "all", ...settings },
  )

describe("nextAfterRemoval", () => {
  const sessions = [
    session("a", { activity: NOW - 1000 }),
    session("b", { activity: NOW - 2000 }),
    session("c", { activity: NOW - 3000 }),
  ]

  test("selects the row after, else the one before", () => {
    const list = view(sessions)

    expect(list.order).toEqual([key("a"), key("b"), key("c")])
    expect(nextAfterRemoval(list, key("a"))).toBe(key("b"))
    expect(nextAfterRemoval(list, key("b"))).toBe(key("c"))
    expect(nextAfterRemoval(list, key("c"))).toBe(key("b"))
  })

  test("is undefined for the only row and for keys outside the view", () => {
    expect(nextAfterRemoval(view([session("a")]), key("a"))).toBeUndefined()
    expect(nextAfterRemoval(view(sessions), key("missing"))).toBeUndefined()
  })

  test("skips the subagents nested under the removed row", () => {
    const nested = view(
      [
        ...sessions,
        session("a-child", { parentID: "a", status: "working", activity: NOW - 1500 }),
        session("a-grandchild", { parentID: "a-child", status: "working", activity: NOW - 1600 }),
      ],
      { subagents: true },
    )

    expect(nested.order).toEqual([key("a"), key("a-child"), key("a-grandchild"), key("b"), key("c")])
    expect(nextAfterRemoval(nested, key("a"))).toBe(key("b"))
    expect(nextAfterRemoval(nested, key("a-child"))).toBe(key("b"))
    expect(nextAfterRemoval(nested, key("a-grandchild"))).toBe(key("b"))
  })
})

describe("transitionAutoArchive", () => {
  test("runs one pass at a time and one more for requests during a pass", () => {
    expect(transitionAutoArchive("idle", "requested")).toBe("running")
    expect(transitionAutoArchive("running", "requested")).toBe("queued")
    expect(transitionAutoArchive("queued", "requested")).toBe("queued")
    expect(transitionAutoArchive("queued", "finished")).toBe("running")
    expect(transitionAutoArchive("running", "finished")).toBe("idle")
    expect(transitionAutoArchive("idle", "finished")).toBe("idle")
  })
})

describe("navigationArchive", () => {
  const sessions = [
    session("a", { activity: NOW - 1000 }),
    session("b", { activity: NOW - 2000 }),
    session("c", { activity: NOW - 3000, archived: true }),
    session("b-child", { parentID: "b", activity: NOW - 2500 }),
  ]

  const setup = (input: { selected?: RowKey; ok?: boolean } = {}) => {
    const log: string[] = []

    const selected: RowKey[] = []

    const announced: string[] = []

    const controller = navigationArchive<NavigationKey>({
      sessions: () => sessions,
      selected: () => input.selected,
      view: () => view(sessions),
      entryOf: (key) => key,
      archive: async (entry) => {
        log.push(`archive ${entry}`)

        return input.ok ?? true
      },
      unarchive: async (entry) => {
        log.push(`unarchive ${entry}`)

        return input.ok ?? true
      },
      hideUntilReply: (server, id) => log.push(`hide ${server}/${id}`),
      showAgain: (server, id) => log.push(`show ${server}/${id}`),
      select: (key) => selected.push(key),
      announce: (text) => announced.push(text),
      t: (key, params) => `${key} ${params.title}`,
    })

    return { controller, log, selected, announced }
  }

  test("archiving the selected row selects the next one and announces it", async () => {
    const run = setup({ selected: key("a") })

    expect(await run.controller.archiveSession(key("a"))).toBe(true)
    expect(run.log).toEqual([`archive ${key("a")}`])
    expect(run.selected).toEqual([key("b")])
    expect(run.announced).toEqual(["navigation.announce.archived a"])
  })

  test("archiving another row keeps the selection", async () => {
    const run = setup({ selected: key("a") })

    expect(await run.controller.archiveSession(key("b"))).toBe(true)
    expect(run.selected).toEqual([])
  })

  test("a failed archive resolves false, keeps the selection and announces nothing", async () => {
    const run = setup({ selected: key("a"), ok: false })

    expect(await run.controller.archiveSession(key("a"))).toBe(false)
    expect(run.log).toEqual([`archive ${key("a")}`])
    expect(run.selected).toEqual([])
    expect(run.announced).toEqual([])
  })

  test("subagents do not archive", async () => {
    const run = setup()

    expect(await run.controller.archiveSession(key("b-child"))).toBe(false)
    expect(run.log).toEqual([])
  })

  test("restore unarchives an archived session and shows it again", async () => {
    const run = setup()

    expect(await run.controller.restoreSession(key("c"))).toBe(true)
    expect(run.log).toEqual([`unarchive ${key("c")}`, "show local/c"])
    expect(run.announced).toEqual(["navigation.announce.restored c"])
  })

  test("restore of a hidden session only shows it again", async () => {
    const run = setup()

    expect(await run.controller.restoreSession(key("a"))).toBe(true)
    expect(run.log).toEqual(["show local/a"])
  })

  test("a failed restore resolves false and announces nothing", async () => {
    const run = setup({ ok: false })

    expect(await run.controller.restoreSession(key("c"))).toBe(false)
    expect(run.log).toEqual([`unarchive ${key("c")}`])
    expect(run.announced).toEqual([])
  })

  test("hiding the selected row hides it until reply and selects the next one", () => {
    const run = setup({ selected: key("b-child") })

    expect(run.controller.hideSession(key("b"))).toBe(true)
    expect(run.log).toEqual(["hide local/b"])
    expect(run.selected).toEqual([key("a")])
    expect(run.announced).toEqual(["navigation.announce.hidden b"])
  })
})
