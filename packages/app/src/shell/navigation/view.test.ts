import { describe, expect, test } from "bun:test"
import { ServerConnection } from "@/runtime/server/registry"
import {
  DEFAULT_NAVIGATION,
  EMPTY_NAVIGATION_GROUPS,
  draftKey,
  navigationKey,
  type NavDraft,
  type NavigationSettings,
  type NavSession,
  type Section,
  type ViewInput,
} from "./model"
import { familyRequests, localeWeekStart, navigationView, runningDescendants } from "./view"

const NOW = 1_800_000_000_000

const minute = 60_000

const hour = 60 * minute

const day = 24 * hour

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
  created: NOW - day,
  activity: NOW - hour,
  archived: false,
  status: "idle",
  muted: false,
  ...patch,
})

const draft = (id: string, patch: Partial<NavDraft> = {}): NavDraft => ({
  key: draftKey(id),
  draftID: id,
  server: LOCAL,
  projectID: "app",
  directory: "/repo/app",
  preview: `draft ${id}`,
  updated: NOW - minute,
  ...patch,
})

// Twenty "app" sessions a minute apart, eight "web" sessions on the remote server, and one with no project.
const SESSIONS = [
  ...Array.from({ length: 20 }, (_, index) => session(`app-${index}`, { activity: NOW - (index + 1) * minute })),
  ...Array.from({ length: 8 }, (_, index) =>
    session(`web-${index}`, { server: REMOTE, projectID: "web", activity: NOW - (index + 1) * 2 * minute }),
  ),
  session("loose", { projectID: undefined, activity: NOW - 10 * day }),
]

const input = (patch: Partial<ViewInput> = {}): ViewInput => ({
  sessions: SESSIONS,
  drafts: [],
  pins: [],
  groups: EMPTY_NAVIGATION_GROUPS,
  selected: undefined,
  open: [],
  now: NOW,
  servers: [
    { key: LOCAL, name: "Local" },
    { key: REMOTE, name: "Remote" },
  ],
  projects: [
    { server: LOCAL, id: "app", name: "App" },
    { server: REMOTE, id: "web", name: "Website" },
  ],
  view: { collapsed: {}, expanded: {} },
  ...patch,
})

const view = (patch: Partial<ViewInput> = {}, settings: Partial<NavigationSettings> = {}) =>
  navigationView(input(patch), { ...DEFAULT_NAVIGATION, ...settings })

const section = (sections: Section[], id: string) => sections.find((item) => item.id === id)

const keys = (item: Section | undefined) => item?.rows.map((row) => row.key)

const replace = (...patches: NavSession[]) => {
  const map = new Map(SESSIONS.map((item) => [item.key, item]))

  patches.forEach((item) => map.set(item.key, item))

  return [...map.values()]
}

describe("navigationView", () => {
  test("Don't group is one headerless list, newest activity first", () => {
    const result = view({}, { groupBy: "none", show: "all" })

    const main = section(result.sections, "main")

    expect(result.sections.filter((item) => item.kind === "group")).toEqual([])
    expect(main?.heading).toBeUndefined()
    expect(main?.rows).toHaveLength(SESSIONS.length)
    expect(main?.more).toBe(0)
    expect(keys(main)?.slice(0, 3)).toEqual([key("app-0"), key("app-1"), key("web-0", REMOTE)])
    expect(result.order).toEqual(keys(main) ?? [])
  })

  test("Show defaults to the last 7 days", () => {
    const result = view({}, { groupBy: "none" })

    expect(DEFAULT_NAVIGATION.show).toBe("week")
    expect(result.order).toHaveLength(28)
    expect(result.order).not.toContain(key("loose"))
  })

  test("Show is a time window: the last 24 hours, 7 or 30 days, a custom number of days, or everything", () => {
    const sessions = [
      session("hour", { activity: NOW - hour }),
      session("two", { activity: NOW - 2 * day }),
      session("ten", { activity: NOW - 10 * day }),
      session("sixty", { activity: NOW - 60 * day }),
    ]

    const shown = (settings: Partial<NavigationSettings>) =>
      keys(section(view({ sessions }, settings).sections, "main"))

    expect(shown({ show: "day" })).toEqual([key("hour")])
    expect(shown({ show: "week" })).toEqual([key("hour"), key("two")])
    expect(shown({ show: "month" })).toEqual([key("hour"), key("two"), key("ten")])
    expect(shown({ show: "all" })).toEqual([key("hour"), key("two"), key("ten"), key("sixty")])
    expect(shown({ show: "custom", showDays: 3 })).toEqual([key("hour"), key("two")])
  })

  test("Show more widens to the next window that adds a session, then to everything", () => {
    const sessions = [
      session("hour", { activity: NOW - hour }),
      session("three", { activity: NOW - 3 * day }),
      session("sixty", { activity: NOW - 60 * day }),
    ]

    const step = (clicks: number) => {
      const main = section(
        view({ sessions, view: { collapsed: {}, expanded: { main: clicks } } }, { show: "day" }).sections,
        "main",
      )

      return { keys: keys(main), more: main?.more }
    }

    expect(step(0)).toEqual({ keys: [key("hour")], more: 2 })
    expect(step(1)).toEqual({ keys: [key("hour"), key("three")], more: 1 })
    // Nothing falls between 7 and 30 days, so the next click skips 30 days.
    expect(step(2)).toEqual({ keys: [key("hour"), key("three"), key("sixty")], more: 0 })
    expect(step(5)).toEqual(step(2))
  })

  test("projects list only their sessions inside Show, with no Show more", () => {
    const sessions = replace(session("app-19", { activity: NOW - 8 * day }))

    const app = section(view({ sessions }, { groupBy: "project", show: "week" }).sections, `project:${key("app")}`)

    expect(app?.rows).toHaveLength(19)
    expect(keys(app)).not.toContain(key("app-19"))
    expect(app?.more).toBe(0)
  })

  test("a project or server with nothing inside Show drops out, unless every one would", () => {
    const old = (id: string, patch: Partial<NavSession> = {}) => session(id, { activity: NOW - 30 * day, ...patch })

    const sessions = [session("app-0"), old("web-0", { server: REMOTE, projectID: "web" })]

    const ids = (groupBy: NavigationSettings["groupBy"], list = sessions) =>
      view({ sessions: list }, { groupBy, show: "week" }).sections.map((item) => item.id)

    expect(ids("project")).toEqual([`project:${key("app")}`])
    expect(ids("server")).toEqual([`server:${LOCAL}`])

    const stale = view({ sessions: [old("app-0")] }, { groupBy: "project", show: "week" }).sections

    expect(stale.map((item) => item.id)).toEqual([`project:${key("app")}`])
    expect(stale[0]?.more).toBe(1)
  })

  test("projects all stay with Show more when none has a recent session, even beside a pinned or running one", () => {
    const sessions = [
      session("app-0", { activity: NOW - 30 * day }),
      session("web-0", { server: REMOTE, projectID: "web", activity: NOW - 30 * day }),
      session("pinned", { projectID: "other", activity: NOW - 30 * day }),
      session("runs", { projectID: "other", status: "working", activity: NOW - 30 * day }),
    ]

    const result = view(
      { sessions, pins: [key("pinned")] },
      { groupBy: "project", show: "week", runningAtBottom: true },
    ).sections

    const projects = result.filter((item) => item.heading?.type === "project")

    expect(projects.map((item) => item.id)).toContain(`project:${key("app")}`)
    expect(projects.map((item) => item.id)).toContain(`project:${key("web", REMOTE)}`)
    expect(projects.find((item) => item.id === `project:${key("app")}`)?.more).toBe(1)
  })

  test("the selected session, sessions that need you and running ones show past the window", () => {
    const sessions = [
      session("new", { activity: NOW - hour }),
      session("asks", { status: "question", requestSince: NOW - minute, activity: NOW - 20 * day }),
      session("runs", { status: "working", activity: NOW - 20 * day }),
      session("open", { activity: NOW - 20 * day }),
      session("old", { activity: NOW - 20 * day }),
    ]

    const main = section(view({ sessions, selected: key("open") }, { groupBy: "none", show: "day" }).sections, "main")

    expect(keys(main)?.toSorted()).toEqual([key("asks"), key("new"), key("open"), key("runs")].toSorted())
    expect(main?.more).toBe(1)
  })

  test("Group by Server with one server lists every session in one section without a heading", () => {
    const result = view({ servers: [{ key: LOCAL, name: "Local" }] }, { groupBy: "server" })

    expect(result.sections.map((item) => item.id)).toEqual(["main"])
    expect(section(result.sections, "main")?.heading).toBeUndefined()
    expect(section(result.sections, "main")?.collapsible).toBe(false)
  })

  test("drafts come first, then Pinned above every group whatever the server", () => {
    const result = view(
      { pins: [key("web-3", REMOTE), key("app-4")], drafts: [draft("old", { updated: NOW - hour }), draft("new")] },
      { groupBy: "server" },
    )

    expect(result.sections.map((item) => item.id)).toEqual(["drafts", "pinned", `server:${LOCAL}`, `server:${REMOTE}`])
    expect(section(result.sections, "drafts")?.heading).toBeUndefined()
    expect(keys(section(result.sections, "drafts"))).toEqual([draftKey("new"), draftKey("old")])
    expect(keys(section(result.sections, "pinned"))).toEqual([key("web-3", REMOTE), key("app-4")])
    expect(keys(section(result.sections, `server:${LOCAL}`))).not.toContain(key("app-4"))
    expect(section(result.sections, `server:${REMOTE}`)?.heading).toEqual({
      type: "server",
      server: REMOTE,
      name: "Remote",
    })
  })

  test("Group by Status: needs you by longest wait, running by start, then recent", () => {
    const sessions = replace(
      session("app-5", { status: "approval", requestSince: NOW - 2 * minute }),
      session("app-9", { status: "question", requestSince: NOW - 10 * minute }),
      session("app-1", { status: "working", runSince: NOW - minute }),
      session("app-7", { status: "working", runSince: NOW - 30 * minute }),
    )

    const result = view({ sessions }, { groupBy: "status", show: "all" })

    expect(result.sections.map((item) => item.heading)).toEqual([
      { type: "status", status: "attention" },
      { type: "status", status: "running" },
      { type: "status", status: "recent" },
    ])
    expect(keys(result.sections[0])).toEqual([key("app-9"), key("app-5")])
    expect(keys(result.sections[1])).toEqual([key("app-7"), key("app-1")])
    expect(result.sections[0]?.rows[0]).toMatchObject({ status: "question", request: { kind: "question" } })
  })

  test("Running at bottom moves running sessions to a shelf after the list", () => {
    const sessions = replace(session("app-0", { status: "working", runSince: NOW - minute }))

    const result = view({ sessions }, { runningAtBottom: true, show: "all" })

    expect(result.sections.map((item) => item.id)).toEqual(["main", "working"])
    expect(keys(section(result.sections, "working"))).toEqual([key("app-0")])
    expect(keys(section(result.sections, "main"))).not.toContain(key("app-0"))
    expect(section(result.sections, "working")?.heading).toEqual({ type: "running" })
  })

  test("groups come first whatever Group by is, empty ones too, newest activity first inside", () => {
    const groups = {
      groups: [
        { id: "release", name: "Release", color: "blue" as const },
        { id: "empty", name: "Empty", color: "green" as const },
      ],
      membership: { [key("app-3")]: "release", [key("app-1")]: "release", [key("app-2")]: "release" },
      order: [key("app-3"), key("app-1")],
    }

    const result = view({ groups }, { groupBy: "none", show: "all" })

    expect(result.sections.map((item) => item.id).slice(0, 3)).toEqual(["group:release", "group:empty", "main"])
    expect(keys(section(result.sections, "group:release"))).toEqual([key("app-1"), key("app-2"), key("app-3")])
    expect(view({ groups }, { groupBy: "project", show: "all" }).sections[0]?.id).toBe("group:release")
    expect(section(result.sections, "group:empty")?.rows).toEqual([])
    expect(section(result.sections, "group:release")?.rows[0]).toMatchObject({ group: { id: "release" } })
    expect(keys(section(result.sections, "main"))).not.toContain(key("app-3"))
  })

  test("with Subagents off, children are hidden and the root carries the oldest request below it", () => {
    const sessions = [
      ...SESSIONS,
      session("child", { parentID: "app-0", status: "approval", requestSince: NOW - 5 * minute }),
      session("grandchild", { parentID: "child", status: "question", requestSince: NOW - 9 * minute }),
    ]

    const result = view({ sessions }, { subagents: false, show: "all" })

    const root = section(result.sections, "main")?.rows.find((row) => row.key === key("app-0"))

    expect(result.order).not.toContain(key("child"))
    expect(result.order).not.toContain(key("grandchild"))
    expect(root).toMatchObject({ status: "question", request: { key: key("grandchild"), kind: "question" } })
  })

  test("with Subagents on, children nest under their parent with their own requests", () => {
    const sessions = [
      ...SESSIONS,
      session("child", { parentID: "app-0", status: "approval", requestSince: NOW - 5 * minute, activity: NOW }),
      session("grandchild", { parentID: "child", status: "working", activity: NOW - 20 * day }),
    ]

    const result = view({ sessions }, { subagents: true, show: "week" })

    const main = section(result.sections, "main")

    expect(keys(main)?.slice(0, 3)).toEqual([key("app-0"), key("child"), key("grandchild")])
    expect(main?.rows.slice(0, 3).map((row) => (row.kind === "session" ? row.depth : -1))).toEqual([0, 1, 2])
    expect(main?.rows[0]).toMatchObject({ status: "idle", request: undefined })
    expect(main?.rows[1]).toMatchObject({ status: "approval" })
  })

  test("a parent shows its three newest running subagents and any that need you, then View all", () => {
    const sessions = [
      ...SESSIONS,
      ...[1, 2, 3, 4, 5].map((index) =>
        session(`sub-${index}`, { parentID: "app-0", status: "working", activity: NOW - index * minute }),
      ),
      session("done", { parentID: "app-0", activity: NOW }),
      session("waiting", { parentID: "app-0", status: "approval", requestSince: NOW - day, activity: NOW - day }),
    ]

    const main = section(view({ sessions }, { subagents: true, show: "week" }).sections, "main")

    expect(keys(main)?.slice(0, 5)).toEqual([key("app-0"), key("sub-1"), key("sub-2"), key("waiting"), key("app-1")])
    expect(main?.rows[3]).toMatchObject({ more: [{ parent: key("app-0"), count: 7, depth: 1 }] })
    expect(main?.rows[2]).not.toHaveProperty("more")
  })

  test("an idle subagent stays while a subagent below it waits on you or is selected", () => {
    const sessions = [
      ...SESSIONS,
      session("idle-child", { parentID: "app-0", activity: NOW }),
      session("waiting", { parentID: "idle-child", status: "approval", requestSince: NOW - minute, activity: NOW }),
      session("idle-other", { parentID: "app-1", activity: NOW }),
      session("picked", { parentID: "idle-other", activity: NOW }),
    ]

    const result = view({ sessions, selected: key("picked") }, { subagents: true, show: "week" })

    const shown = keys(section(result.sections, "main"))

    expect(shown).toContain(key("waiting"))
    expect(shown?.slice(0, 3)).toEqual([key("app-0"), key("idle-child"), key("waiting")])
    expect(shown).toContain(key("picked"))
    expect(result.order).toContain(key("picked"))
  })

  test("a child that needs you keeps its parents past the window", () => {
    const sessions = [
      ...replace(session("app-19", { activity: NOW - 20 * day })),
      session("deep", {
        parentID: "app-19",
        status: "question",
        requestSince: NOW - minute,
        activity: NOW - 30 * minute,
      }),
    ]

    const result = view({ sessions }, { subagents: true, show: "day" })

    expect(keys(section(result.sections, "main"))?.slice(-2)).toEqual([key("app-19"), key("deep")])
  })

  test("a section lists every session it holds by read state, shown or not, for its header's Mark all", () => {
    const sessions = [
      session("new", { status: "unread", activity: NOW - hour }),
      session("seen", { activity: NOW - hour }),
      session("failed", { status: "failed", activity: NOW - 2 * day }),
      session("asks", { status: "question", requestSince: NOW - minute }),
      session("runs", { status: "working" }),
    ]

    const main = section(view({ sessions }, { groupBy: "none", show: "day" }).sections, "main")

    expect(main?.unread.toSorted()).toEqual([key("failed"), key("new")].toSorted())
    expect(main?.read).toEqual([key("seen")])
  })

  describe("Group by Date", () => {
    // Wednesday 18 November 2026, 14:00 local time; the week starts on Monday the 16th.
    const now = new Date(2026, 10, 18, 14).getTime()

    const at = (...parts: [number, number, number?]) => new Date(2026, parts[0], parts[1], parts[2] ?? 12).getTime()

    const dated = [
      session("today", { activity: at(10, 18, 9) }),
      session("yesterday", { activity: at(10, 17) }),
      session("monday", { activity: at(10, 16) }),
      session("lastWeek", { activity: at(10, 11) }),
      session("month", { activity: at(10, 3) }),
      session("older", { activity: at(9, 20) }),
    ]

    const grouped = (patch: Partial<ViewInput> = {}, settings: Partial<NavigationSettings> = {}) =>
      view({ sessions: dated, now, weekStart: 1, ...patch }, { groupBy: "date", show: "all", ...settings })

    test("splits sessions into calendar sections by last activity", () => {
      const result = grouped()

      expect(result.sections.map((item) => [item.id, keys(item)])).toEqual([
        ["date:today", [key("today")]],
        ["date:yesterday", [key("yesterday")]],
        ["date:week", [key("monday")]],
        ["date:lastWeek", [key("lastWeek")]],
        ["date:month", [key("month")]],
        ["date:older", [key("older")]],
      ])
      expect(result.sections[0]?.heading).toEqual({ type: "date", date: "today" })
    })

    test("the week starts where the locale says, and empty sections don't show", () => {
      const sunday = grouped({ weekStart: 0 }).sections.map((item) => item.id)

      expect(sunday).toContain("date:week")

      // On Monday the week has no earlier days, so Earlier this week can't hold anything.
      const monday = grouped({ now: new Date(2026, 10, 16, 14).getTime() }).sections.map((item) => item.id)

      expect(monday).not.toContain("date:week")
    })

    test("Show lists whole sections: those reaching into the window show in full, Show more opens the next", () => {
      const day = grouped({}, { show: "day" })

      expect(day.sections.map((item) => item.id)).toEqual(["date:today"])
      expect(day.sections[0]?.more).toBe(5)

      // Just after midnight the last 24 hours reach into yesterday, so both show, each in full.
      const night = grouped(
        {
          now: new Date(2026, 10, 19, 0, 10).getTime(),
          sessions: [...dated, session("late", { activity: at(10, 19, 0) })],
        },
        { show: "day" },
      )

      expect(night.sections.map((item) => [item.id, keys(item)])).toEqual([
        ["date:today", [key("late")]],
        ["date:yesterday", [key("today")]],
      ])

      const more = grouped({ view: { collapsed: {}, expanded: { "date:today": 1 } } }, { show: "day" })

      expect(more.sections.map((item) => item.id)).toEqual(["date:today", "date:yesterday"])
      expect(more.sections[0]?.more).toBe(0)
      expect(more.sections[1]?.more).toBe(4)
    })

    test("with nothing in the window the newest section still shows, and sections past it keep what must show", () => {
      const sessions = [
        session("old", { activity: at(10, 3) }),
        session("asks", { status: "question", requestSince: now - minute, activity: at(9, 20) }),
      ]

      const result = grouped({ sessions }, { show: "day" })

      expect(result.sections.map((item) => [item.id, keys(item)])).toEqual([
        ["date:month", [key("old")]],
        ["date:older", [key("asks")]],
      ])
    })

    test("Today can't collapse; the other sections can", () => {
      const result = grouped({ view: { collapsed: { "date:today": true, "date:older": true }, expanded: {} } })

      expect(section(result.sections, "date:today")).toMatchObject({ collapsible: false, collapsed: false })
      expect(section(result.sections, "date:older")).toMatchObject({ collapsible: true, collapsed: true })
    })
  })

  test("localeWeekStart reads the locale's first day of the week", () => {
    expect(localeWeekStart("en-US")).toBe(0)
    expect(localeWeekStart("de-DE")).toBe(1)
  })

  test("localeWeekStart falls back to Monday for a locale Intl rejects", () => {
    expect(["", "C", "C.UTF-8", "en_US"].map(localeWeekStart)).toEqual([1, 1, 1, 1])
  })

  test("familyRequests only gives roots their family's requests with Subagents off", () => {
    const sessions = [
      session("root"),
      session("child", { parentID: "root", status: "question", requestSince: NOW - minute }),
    ]

    expect(familyRequests(sessions, false).get(key("root"))?.key).toBe(key("child"))
    expect(familyRequests(sessions, true).get(key("root"))).toBeUndefined()
    expect(familyRequests(sessions, true).get(key("child"))?.kind).toBe("question")
  })

  test("Archived lists archived and hidden sessions last; one that needs you surfaces in place", () => {
    const sessions = replace(
      session("app-2", { archived: true }),
      session("app-4", { archived: true, status: "approval", requestSince: NOW - minute }),
      session("app-6"),
    )

    const hiddenUntilReply = { [key("app-6")]: NOW - hour }

    const off = view({ sessions, hiddenUntilReply }, { show: "all" })

    expect(off.order).not.toContain(key("app-2"))
    expect(off.order).not.toContain(key("app-6"))
    expect(section(off.sections, "main")?.rows.find((row) => row.key === key("app-4"))).toMatchObject({
      surfaced: true,
      archived: false,
    })

    const on = view({ sessions, hiddenUntilReply }, { show: "all", archived: true })

    expect(on.sections.at(-1)?.id).toBe("archived")
    expect(keys(on.sections.at(-1))).toEqual([key("app-2"), key("app-6")])
    expect(on.sections.at(-1)?.rows[0]).toMatchObject({ archived: true })
  })

  test("a collapsed section keeps its selected row and marks what it hides", () => {
    const sessions = replace(
      session("app-3", { status: "unread" }),
      session("web-2", { server: REMOTE, projectID: "web", status: "question", requestSince: NOW - minute }),
    )

    const collapsed = { [`project:${key("app")}`]: true, [`project:${key("web", REMOTE)}`]: true }

    const result = view({ sessions, selected: key("app-8"), view: { collapsed, expanded: {} } }, { groupBy: "project" })

    const app = section(result.sections, `project:${key("app")}`)

    expect(app).toMatchObject({ collapsed: true, collapsible: true, more: 0, hiddenMark: "unread" })
    expect(keys(app)).toEqual([key("app-8")])
    expect(section(result.sections, `project:${key("web", REMOTE)}`)?.hiddenMark).toBe("attention")
  })

  test("empty when there is no session or draft", () => {
    const result = view({ sessions: [] })

    expect(result).toEqual({ sections: [], order: [], empty: true })
  })

  test("rows know whether they are open, pinned and selected", () => {
    const result = view({ open: [key("app-1")], pins: [key("app-2")], selected: key("app-2") })

    expect(section(result.sections, "pinned")?.rows[0]).toMatchObject({ pinned: true, selected: true, open: false })
    expect(section(result.sections, "main")?.rows[1]).toMatchObject({ key: key("app-1"), open: true, pinned: false })
  })
})

describe("runningDescendants", () => {
  test("counts running sessions below each ancestor, at any depth", () => {
    const sessions = [
      session("root"),
      session("child", { parentID: "root", status: "working" }),
      session("grandchild", { parentID: "child", status: "working" }),
      session("idle-child", { parentID: "root" }),
      session("other", { status: "working" }),
      session("remote-child", { server: REMOTE, parentID: "root", status: "working" }),
    ]

    const counts = runningDescendants(sessions)

    expect(counts.get(key("root"))).toBe(2)
    expect(counts.get(key("child"))).toBe(1)
    expect(counts.has(key("other"))).toBe(false)
    expect(counts.get(key("root", REMOTE))).toBe(1)
  })

  test("survives a parent cycle", () => {
    const counts = runningDescendants([
      session("a", { parentID: "b", status: "working" }),
      session("b", { parentID: "a", status: "working" }),
    ])

    expect(counts.get(key("a"))).toBe(1)
    expect(counts.get(key("b"))).toBe(1)
  })

  test("rows carry their running subagents", () => {
    const list = navigationView(
      {
        sessions: [session("root"), session("child", { parentID: "root", status: "working" })],
        drafts: [],
        pins: [],
        groups: EMPTY_NAVIGATION_GROUPS,
        selected: undefined,
        open: [],
        now: NOW,
        servers: [{ key: LOCAL, name: "Local" }],
        projects: [],
        view: { collapsed: {}, expanded: {} },
      },
      DEFAULT_NAVIGATION,
    )

    const row = list.sections.flatMap((section) => section.rows).find((item) => item.key === key("root"))

    expect(row?.kind === "session" ? row.runningChildren : undefined).toBe(1)
  })
})
