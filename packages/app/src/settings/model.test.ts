import { describe, expect, test } from "bun:test"
import { Schema } from "effect"
import { timelinePresets } from "@opencode/session-ui/timeline/detail"
import { Persistence } from "@/runtime/persistence/schema"
import { DEFAULT_NAVIGATION } from "@/shell/navigation/model"
import {
  settingsSchema,
  settingsPersistence,
  defaultSettings,
  recentSessionsAvailable,
  resolveSidebarOrganize,
  newNavigationAvailable,
  resolveNavigation,
  monoDefault,
  monoFontFamily,
  sansDefault,
  sansFontFamily,
  terminalFontFamily,
} from "./model"

const schema = Persistence.withInitial(settingsPersistence, defaultSettings)

const decode = Schema.decodeUnknownSync(schema)

const encode = Schema.encodeSync(schema)

describe("settings timeline detail migration", () => {
  test("migrates saved switches and round trips the current settings", () => {
    const settings = decode({
      general: { shellToolPartsExpanded: true, editToolPartsExpanded: false, showReasoningSummaries: true },
      appearance: { fontSize: 16 },
    })

    expect(settings.general.timelineDetail).toEqual({
      ...timelinePresets[2].value,
      shell: { placement: "separate", details: "expanded" },
      thinking: { placement: "separate", details: "expanded" },
    })
    expect(settings.appearance.fontSize).toBe(16)
    expect(decode(encode(settings))).toEqual(settings)
  })
})

describe("settings schema", () => {
  test("recovers invalid typography without losing independent preferences and round trips valid values", () => {
    const valid = decode({ appearance: { fontSize: 16, lineHeight: 22 } })
    expect(valid.appearance).toMatchObject({ fontSize: 16, lineHeight: 22 })
    expect(decode(encode(valid))).toEqual(valid)

    for (const fontSize of [9, 17, 24, 14.5, Number.NaN, Number.POSITIVE_INFINITY]) {
      expect(decode({ appearance: { fontSize, lineHeight: 22, sans: "Custom Sans" } }).appearance).toMatchObject({
        fontSize: 14,
        lineHeight: 22,
        sans: "Custom Sans",
      })
    }

    for (const lineHeight of [19, 23, 30, 20.5, "large", Number.NaN, Number.POSITIVE_INFINITY]) {
      expect(decode({ appearance: { fontSize: 16, lineHeight } }).appearance).toMatchObject({
        fontSize: 16,
        lineHeight: 20,
      })
    }
  })

  test("keeps the values plugins copy out once and discards retired preferences", () => {
    const settings = decode({
      general: {
        showStatus: true,
        showSearch: true,
        experimentalBrowser: false,
        showProjectIcon: true,
        focusRing: "muted",
        releaseNotes: false,
        mobileDiffWrap: false,
      },
      appearance: { showProjectName: true },
      sessionSummary: { projectExpanded: false, serverExpanded: true },
    })

    expect(settings.general.showSearch).toBe(true)
    expect(settings.general).not.toHaveProperty("showStatus")
    expect(settings.general).not.toHaveProperty("experimentalBrowser")
    expect(settings.general).not.toHaveProperty("showProjectIcon")
    expect(settings.general).not.toHaveProperty("focusRing")
    expect(settings.appearance).not.toHaveProperty("showProjectName")

    const copied = (value: typeof settings) => ({
      sessionSummary: value.sessionSummary,
      releaseNotes: value.general.releaseNotes,
      mobileDiffWrap: value.general.mobileDiffWrap,
    })

    expect(copied(decode(encode(settings)))).toEqual({
      sessionSummary: { projectExpanded: false, serverExpanded: true },
      releaseNotes: false,
      mobileDiffWrap: false,
    })
  })

  test("uses the supplied initial values independently of the current schema", () => {
    const initial = {
      ...defaultSettings,
      general: { ...defaultSettings.general, timelineDetail: timelinePresets[4].value, autoSave: false },
      appearance: { ...defaultSettings.appearance, fontSize: 16 },
    }

    const restore = Schema.decodeUnknownSync(Persistence.withInitial(settingsPersistence, initial))
    expect(restore({})).toEqual(initial)
    expect(restore({ general: { reasoningMode: "invalid", showReasoningSummaries: true } })).toEqual(initial)
    expect(restore({ general: { showReasoningSummaries: true } }).general.timelineDetail.thinking).toEqual({
      placement: "separate",
      details: "expanded",
    })
    expect(() => Schema.decodeUnknownSync(settingsSchema)({})).toThrow()
  })

  test("supplies the existing defaults for an empty document", () => {
    expect(decode({})).toEqual({
      general: {
        timelineDetail: timelinePresets[2].value,
        showCustomAgents: true,
        showTurnDiffs: false,
        backgroundActivity: "left",
        timelineWidth: "comfortable",
        foldUserMessages: false,
        wrapCodeBlocks: false,
        sidebarOrganize: "list",
        mobileTitlebarPosition: "top",
        followUpBehavior: "steer",
        questionSubmitKey: "enter",
      },
      appearance: {
        fontSize: 14,
        lineHeight: 20,
        mono: "",
        sans: "",
        terminal: "",
        tabLayout: "horizontal",
        reduceMotion: "system",
      },
      keybinds: {},
      permissions: { autoApprove: false, autoApproveProjects: {} },
      workspaces: { defaultDestination: "last-used", lastUsed: {} },
      notifications: { agent: false, permissions: true, questions: true, errors: false },
      sounds: {
        agentEnabled: true,
        agent: "staplebops-01",
        permissionsEnabled: true,
        permissions: "staplebops-02",
        questionsEnabled: true,
        questions: "staplebops-05",
        errorsEnabled: true,
        errors: "nope-03",
        interfaceEnabled: true,
      },
    })
  })

  test.each(["list", "projects", "customize", "recent", "consolidated"])(
    "round trips saved side-tab organization %s",
    (mode) => {
      const settings = decode({ general: { sidebarOrganize: mode } })
      expect(decode(encode(settings)).general.sidebarOrganize).toBe(mode)
    },
  )

  test("the retired Projects organization moves to Consolidated where offered, and to Customize elsewhere", () => {
    expect(resolveSidebarOrganize("projects", ["list", "customize", "recent", "consolidated"])).toBe("consolidated")
    expect(resolveSidebarOrganize("projects", ["list", "customize"])).toBe("customize")
  })

  test("the retired Recent sessions switch does not opt into Recent organization", () => {
    expect(decode({ general: { recentSessions: true } }).general.sidebarOrganize).toBe("list")
  })

  test("defaults invalid preferences locally while retaining valid siblings", () => {
    const settings = decode({
      general: {
        showTerminal: true,
        autoSave: false,
        releaseNotes: undefined,
        reasoningMode: 3,
        followUpBehavior: "invalid",
        questionSubmitKey: "invalid",
        backgroundActivity: "invalid",
        timelineWidth: "invalid",
        questionComposer: "invalid",
        sidebarOrganize: "off",
      },
      appearance: { fontSize: "large", mono: "Custom Mono", tabLayout: "vertical", showProjectName: true },
      permissions: { autoApprove: true, autoApproveProjects: { on: true, off: false, bad: "yes" } },
      workspaces: { defaultDestination: "new", lastUsed: { good: "workspace", bad: true } },
      keybinds: { good: "ctrl+k", bad: 3 },
      notifications: { agent: false, permissions: "yes", errors: true },
      sounds: { agent: "custom", agentEnabled: false, permissions: 3 },
    })

    expect(settings.general).toMatchObject({
      showTerminal: true,
      autoSave: false,
      timelineDetail: timelinePresets[2].value,
      followUpBehavior: "steer",
      questionSubmitKey: "enter",
      backgroundActivity: "left",
      timelineWidth: "comfortable",
      sidebarOrganize: "list",
    })
    expect(settings.appearance).toEqual({
      fontSize: 14,
      lineHeight: 20,
      mono: "Custom Mono",
      sans: "",
      terminal: "",
      tabLayout: "vertical",
      reduceMotion: "system",
    })
    expect(settings.permissions).toEqual({ autoApprove: true, autoApproveProjects: { on: true, off: false } })
    expect(settings.workspaces).toEqual({ defaultDestination: "new", lastUsed: { good: "workspace" } })
    expect(settings.keybinds).toEqual({ good: "ctrl+k" })
    expect(settings.notifications).toEqual({ agent: false, permissions: true, questions: true, errors: true })
    expect(settings.sounds).toMatchObject({ agent: "custom", agentEnabled: false, permissions: "staplebops-02" })
    expect(decode(encode(settings))).toEqual(settings)
  })

  test.each([undefined, null, false, 7, "invalid", []].map((invalid) => [invalid]))(
    "defaults malformed sections without losing other sections: %j",
    (invalid) => {
      const defaults = decode({})
      expect(
        decode({
          general: invalid,
          appearance: { fontSize: 16 },
          keybinds: invalid,
          permissions: invalid,
          workspaces: invalid,
          notifications: invalid,
          sounds: invalid,
        }),
      ).toEqual({
        ...defaults,
        appearance: { ...defaults.appearance, fontSize: 16 },
      })
    },
  )

  test("does not silently repair invalid values during encoding", () => {
    expect(() =>
      Schema.encodeUnknownSync(settingsSchema)({ ...decode({}), appearance: { fontSize: "large" } }),
    ).toThrow()
  })
})

test.each(["local", "dev", "beta", "prod", undefined] as const)("Recent availability in %s", (channel) => {
  expect(recentSessionsAvailable("desktop", channel)).toBe(channel === "local" || channel === "dev")
  expect(recentSessionsAvailable("web", channel)).toBe(false)
})

test("font defaults are Inter and OpenMono", () => {
  expect(sansDefault).toBe("Inter")
  expect(monoDefault).toBe("OpenMono")
})

test.each([
  { name: "sans", family: sansFontFamily, font: undefined, prefix: '"Inter", ' },
  { name: "sans", family: sansFontFamily, font: "", prefix: '"Inter", ' },
  { name: "sans", family: sansFontFamily, font: "   ", prefix: '"Inter", ' },
  { name: "sans", family: sansFontFamily, font: "Custom Sans", prefix: '"Custom Sans", "Inter", ' },
  { name: "mono", family: monoFontFamily, font: undefined, prefix: '"OpenMono", ' },
  { name: "mono", family: monoFontFamily, font: "", prefix: '"OpenMono", ' },
  { name: "mono", family: monoFontFamily, font: "   ", prefix: '"OpenMono", ' },
  { name: "mono", family: monoFontFamily, font: "Custom Mono", prefix: '"Custom Mono", "OpenMono", ' },
  { name: "terminal", family: terminalFontFamily, font: undefined, prefix: '"OpenMono", ' },
])("$name font family for $font starts with $prefix", ({ family, font, prefix }) => {
  expect(family(font)).toStartWith(prefix)
})

describe("New navigation settings", () => {
  test("reads as the defaults until something is stored", () => {
    expect(decode({}).navigation).toBeUndefined()
    expect(resolveNavigation(undefined)).toEqual(DEFAULT_NAVIGATION)
  })

  test("drops invalid fields and keeps valid siblings", () => {
    const settings = decode({
      navigation: {
        enabled: true,
        seeded: "yes",
        mode: "tabs",
        groupBy: "month",
        show: "week",
        rowsPerGroup: "3",
        rowActions: ["pin", "bogus", "archive"],
        rowLayout: { line1: ["title", "bogus"], line2: [], hidden: [], forms: { branch: "icon", server: "name" } },
      },
    })

    expect(resolveNavigation(settings.navigation)).toEqual({
      ...DEFAULT_NAVIGATION,
      enabled: true,
      mode: "tabs",
      show: "week",
      rowActions: ["pin", "archive"],
      rowLayout: {
        line1: ["title"],
        line2: [],
        line3: [],
        hidden: ["time", "projectName", "branch", "worktree", "server", "subagents"],
        forms: { branch: "icon", worktree: "icon", server: "name", projectName: "name" },
      },
    })
    expect(settings.navigation).not.toHaveProperty("rowsPerGroup")
    expect(decode(encode(settings))).toEqual(settings)
  })

  test("reads the old 5, 10 and 30 counts as Last 7 days, and keeps custom days in range", () => {
    expect((["5", "10", "30"] as const).map((show) => resolveNavigation({ show }).show)).toEqual([
      "week",
      "week",
      "week",
    ])
    expect(resolveNavigation({ show: "custom", showDays: 3 })).toMatchObject({ show: "custom", showDays: 3 })
    expect(resolveNavigation({ showDays: 0 }).showDays).toBe(1)
    expect(resolveNavigation({ showDays: 9999 }).showDays).toBe(365)
    expect(resolveNavigation({}).showDays).toBe(14)
  })

  test("normalizes a stored row layout", () => {
    expect(
      resolveNavigation({
        rowLayout: {
          line1: ["time", "time"],
          line2: ["branch"],
          line3: [],
          hidden: ["title", "projectName", "worktree", "server", "subagents"],
          forms: { branch: "icon", server: "name" },
        },
      }).rowLayout,
    ).toEqual({
      line1: ["time", "title"],
      line2: ["branch"],
      line3: [],
      hidden: ["projectName", "worktree", "server", "subagents"],
      forms: { branch: "icon", worktree: "icon", server: "name", projectName: "name" },
    })
  })

  test("reads the retired Group by Manual as Don't group", () => {
    expect(resolveNavigation({ groupBy: "manual" }).groupBy).toBe("none")
  })

  test("keeps row actions in their fixed order", () => {
    expect(resolveNavigation({ rowActions: ["archive", "pin", "markRead", "hideUntilReply"] }).rowActions).toEqual([
      "markRead",
      "hideUntilReply",
      "pin",
      "archive",
    ])
  })

  test("is offered on local and dev builds and on any dev server", () => {
    expect(newNavigationAvailable("local")).toBe(true)
    expect(newNavigationAvailable("dev")).toBe(true)
    expect(newNavigationAvailable("beta")).toBe(false)
    expect(newNavigationAvailable("prod")).toBe(false)
    expect(newNavigationAvailable(undefined, true)).toBe(true)
    expect(newNavigationAvailable(undefined)).toBe(false)
  })
})
