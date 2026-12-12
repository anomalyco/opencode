import { describe, expect, test } from "bun:test"
import { DEFAULT_NAVIGATION, type NavigationSettings, type SeedInput } from "./model"
import { seedNavigation } from "./seed"

// Values no row of the table seeds, so a test can tell what seeding changed from what it kept.
const current: NavigationSettings = {
  ...DEFAULT_NAVIGATION,
  mode: "sessions",
  tabPosition: "side",
  groupBy: "server",
  rowDetails: "custom",
  rowLayout: {
    line1: ["title"],
    line2: [],
    line3: [],
    hidden: ["time", "projectName", "branch", "worktree", "server", "subagents"],
    forms: { branch: "icon", worktree: "icon", server: "icon", projectName: "name" },
  },
  show: "all",
  rowActions: ["pin", "markRead"],
  subagents: false,
  archived: false,
  runningAtBottom: false,
  autoArchive: "30",
}

function input(overrides: Partial<SeedInput>): SeedInput {
  return {
    tabLayout: "vertical",
    sidebarOrganize: "list",
    tabGroups: false,
    prototypeNavigation: "tabs",
    prototypeGrouping: "none",
    customizeSubagents: false,
    current,
    ...overrides,
  }
}

describe("seedNavigation", () => {
  test.each<[string, Partial<SeedInput>, Partial<NavigationSettings>]>([
    ["horizontal tabs", { tabLayout: "horizontal" }, { mode: "tabs", tabPosition: "top" }],
    [
      "horizontal tabs ignore the vertical organization",
      { tabLayout: "horizontal", sidebarOrganize: "recent" },
      {
        mode: "tabs",
        tabPosition: "top",
      },
    ],
    ["vertical list", { tabLayout: "vertical", sidebarOrganize: "list" }, { mode: "tabs", tabPosition: "side" }],
    [
      "vertical list with tab groups",
      { tabLayout: "vertical", sidebarOrganize: "list", tabGroups: true },
      {
        mode: "tabs",
        tabPosition: "side",
      },
    ],
    [
      "inbox",
      { tabLayout: "inbox" },
      {
        mode: "sessions",
        groupBy: "status",
        rowDetails: "detailed",
        archived: true,
        runningAtBottom: true,
        rowActions: ["archive"],
      },
    ],
    ["recent", { sidebarOrganize: "recent" }, { mode: "sessions", groupBy: "none", show: "week", rowActions: [] }],
    [
      "customize without subagents",
      { sidebarOrganize: "customize" },
      {
        mode: "sessions",
        groupBy: "project",
        subagents: false,
      },
    ],
    [
      "customize with subagents",
      { sidebarOrganize: "customize", customizeSubagents: true },
      {
        mode: "sessions",
        groupBy: "project",
        subagents: true,
      },
    ],
    [
      "consolidated tabs at the side",
      { sidebarOrganize: "consolidated", prototypeNavigation: "tabs" },
      {
        mode: "tabs",
        tabPosition: "side",
      },
    ],
    [
      "consolidated tabs at the top",
      {
        sidebarOrganize: "consolidated",
        prototypeNavigation: "tabs",
        tabLayout: "horizontal",
      },
      { mode: "tabs", tabPosition: "top" },
    ],
    [
      "consolidated list",
      { sidebarOrganize: "consolidated", prototypeNavigation: "list" },
      {
        mode: "sessions",
        groupBy: "none",
        show: "week",
      },
    ],
    [
      "consolidated list by project",
      {
        sidebarOrganize: "consolidated",
        prototypeNavigation: "list",
        prototypeGrouping: "project",
      },
      { mode: "sessions", groupBy: "project", show: "week" },
    ],
    [
      "consolidated list by server",
      {
        sidebarOrganize: "consolidated",
        prototypeNavigation: "list",
        prototypeGrouping: "server",
      },
      { mode: "sessions", groupBy: "server", show: "week" },
    ],
  ])("%s", (_, overrides, seeded) => {
    expect(seedNavigation(input(overrides))).toEqual({ ...current, ...seeded, enabled: true, seeded: true })
  })

  test("enables and marks seeded from a never-seeded store", () => {
    const result = seedNavigation(input({ current: DEFAULT_NAVIGATION }))

    expect(result.enabled).toBe(true)
    expect(result.seeded).toBe(true)
  })

  test("leaves the current settings untouched", () => {
    const before = structuredClone(current)

    seedNavigation(input({ tabLayout: "inbox" }))

    expect(current).toEqual(before)
  })
})
