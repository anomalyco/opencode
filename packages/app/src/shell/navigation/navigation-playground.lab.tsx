import { createMemoryHistory, MemoryRouter, Route } from "@solidjs/router"
import { createEffect, createMemo, createSignal, For, Show, type JSX } from "solid-js"
import { createStore, type SetStoreFunction } from "solid-js/store"
import { useDialog } from "@opencode/ui/context/dialog"
import { Icon } from "@opencode/ui/icon"
import { Keybind } from "@opencode/ui/keybind"
import { DialogLabRuntime, LAB_PROJECTS, LAB_SERVER } from "@/lab/dialog-runtime"
import { useLanguage } from "@/runtime/i18n/language"
import { ServerConnection } from "@/runtime/server/registry"
import { useCommand } from "@/shell/commands/command"
import { NavigationFilterMenu } from "./filter-menu"
import { assignGroup, createGroup, recolorGroup, renameGroup, ungroup } from "./groups"
import { hide } from "./hide"
import { NavigationLayoutDialog } from "./layout-editor"
import { NavigationList } from "./list"
import {
  DEFAULT_NAVIGATION,
  DEFAULT_ROW_LAYOUT,
  draftKey,
  EMPTY_FILTERS,
  EMPTY_NAVIGATION_GROUPS,
  FORM_ITEMS,
  GROUP_BYS,
  GROUP_COLORS,
  ITEM_FORMS,
  LANES,
  navigationKey,
  ROW_ACTIONS,
  ROW_DETAILS,
  ROW_ITEMS,
  SHOW_COUNTS,
  type GroupBy,
  type HiddenUntilReply,
  type NavDraft,
  type NavigationFilters,
  type NavigationGroups,
  type NavigationKey,
  type NavigationSettings,
  type NavProject,
  type NavServer,
  type NavSession,
  type RowDetails,
  type RowKey,
  type RowLayout,
  type Status,
} from "./model"
import { NavigationRowActionButtons, toggleRowAction } from "./row-actions"
import { laneOf, moveItem, sameLayout, setForm } from "./row-layout"
import { moreStep, navigationView } from "./view"

/*
 * A workbench for the New navigation sidebar. Every setting and the spacing and type of the list are knobs; the
 * previews render the production list over fixture sessions, side by side. Knobs left at their default add no CSS, so
 * an untouched preview is the shipped sidebar. "Copy for agent" writes what changed, with where each value lives.
 */

const STORAGE = "opencode.lab.navigation-playground.v1"

const SCOPE = '[data-slot="navigation-playground-pane"]'

const now = Date.UTC(2026, 10, 3, 12)

const minute = 60_000

const local = ServerConnection.key(LAB_SERVER)

const build = ServerConnection.Key.make("lab-build")

const projects = Object.fromEntries(LAB_PROJECTS.map((project) => [project.id, project]))

const navProjects: NavProject[] = [local, build].flatMap((server) =>
  LAB_PROJECTS.map((project) => ({ server, id: project.id, name: project.name })),
)

function session(
  id: string,
  title: string,
  project: string | undefined,
  status: Status,
  ago: number,
  extra: Partial<NavSession> = {},
): NavSession {
  const server = extra.server ?? local

  return {
    key: navigationKey(server, `ses_${id}`),
    id: `ses_${id}`,
    server,
    title,
    projectID: project,
    directory: (project && projects[project]?.worktree) || "/Users/alex",
    worktree: undefined,
    branch: "dev",
    parentID: undefined,
    created: now - ago * minute - 60 * minute,
    activity: now - ago * minute,
    archived: false,
    status,
    requestSince: status === "approval" || status === "question" ? now - ago * minute : undefined,
    runSince: status === "working" ? now - ago * minute : undefined,
    muted: false,
    ...extra,
  }
}

const fixtureSessions = (): NavSession[] => [
  session("restore", "Restore workspace tabs", "prj_opencode", "idle", 5),
  session("approval", "Fix the flaky sidebar e2e test", "prj_opencode", "approval", 2),
  session("landing", "Landing page spacing", "prj_website", "working", 1, { branch: "landing-spacing" }),
  session("explore", "Explore sidebar CSS", "prj_website", "working", 1, { parentID: "ses_landing" }),
  session("tests", "Run the unit tests", "prj_website", "approval", 3, { parentID: "ses_landing" }),
  session(
    "sync",
    "Investigate synchronization across distributed sessions and remote worktrees",
    "prj_opencode",
    "question",
    8,
    { server: build, worktree: "/Users/alex/work/opencode-sync", branch: "sync-worktrees" },
  ),
  session("guide", "Review the keyboard navigation guide", "prj_docs", "unread", 20, { branch: undefined }),
  session("redirects", "Audit redirects", "prj_website", "failed", 180),
  session("release", "Draft the 1.4 release notes", "prj_docs", "idle", 240, { server: build }),
  session("search", "Search index refresh", "prj_docs", "idle", 1500, { muted: true }),
  session("icons", "Project icons", "prj_opencode", "idle", 2900),
  session("examples", "Update examples", "prj_docs", "idle", 4400, { server: build }),
  session("footer", "Footer links", "prj_website", "idle", 6000),
  session("scratch", "Scratch notes", undefined, "idle", 7000),
  session("theme", "Dark theme contrast", "prj_website", "idle", 8000),
  session("perf", "Profile startup", "prj_opencode", "idle", 9000, { server: build }),
  session("readme", "Tidy the README", "prj_docs", "idle", 12_000),
  session("migrate", "Migrate the settings store", "prj_opencode", "idle", 20_000, { archived: true }),
  session("logo", "Logo variants", "prj_website", "idle", 30_000, { archived: true }),
]

const fixtureGroups = (sessions: NavSession[]): NavigationGroups => {
  const key = (id: string) => sessions.find((item) => item.id === `ses_${id}`)?.key ?? ""

  return {
    groups: [{ id: "launch", name: "Checkout launch", color: "blue" }],
    membership: { [key("approval")]: "launch", [key("landing")]: "launch" },
    order: [],
  }
}

const draft: NavDraft = {
  key: draftKey("lab-draft"),
  draftID: "lab-draft",
  server: local,
  projectID: "prj_opencode",
  directory: projects.prj_opencode.worktree,
  preview: "Plan the navigation migration",
  updated: now,
}

type Knob = {
  id: string
  group: string
  label: string
  /** The shipped value. */
  value: number | string
  min?: number
  max?: number
  step?: number
  options?: readonly string[]
  /** Where the shipped value lives, for whoever applies the change. */
  source: string
  selectors: string[]
  declare: (value: string) => Record<string, string>
}

const COLORS = ["strong", "base", "muted", "faint"] as const

const WEIGHTS = ["400", "440", "500", "530", "600"] as const

const color = (value: string) => `var(--v2-text-text-${value})`

const weight = (value: string) => ({ "font-weight": value })

const TITLE = ['[data-slot="navigation-row"] [data-slot="tab-link"]', '[data-slot="navigation-row-title"]']

const HEADING = ['[data-slot="navigation-section-header"] > :is(button, div[id])']

const META = ['[data-slot="navigation-row-line"] ~ [data-slot="navigation-row-line"]']

const KNOBS: Knob[] = [
  {
    id: "sidebarTop",
    group: "Sidebar",
    label: "Padding top",
    value: 8,
    max: 32,
    source: "sidebar panel `pt-2`",
    selectors: ['[data-slot="vertical-tabs-sidebar"]'],
    declare: (v) => ({ "padding-block-start": v }),
  },
  {
    id: "sidebarStart",
    group: "Sidebar",
    label: "Padding start",
    value: 11,
    max: 32,
    source: "sidebar panel `ps-[11px]` and `--sidebar-inset-start`",
    selectors: ['[data-slot="vertical-tabs-sidebar"]'],
    declare: (v) => ({ "padding-inline-start": v, "--sidebar-inset-start": v }),
  },
  {
    id: "sidebarEnd",
    group: "Sidebar",
    label: "Padding end",
    value: 3,
    max: 32,
    source: "sidebar panel `pe-[3px]` and `--sidebar-inset-end`",
    selectors: ['[data-slot="vertical-tabs-sidebar"]'],
    declare: (v) => ({ "padding-inline-end": v, "--sidebar-inset-end": v }),
  },
  {
    id: "sidebarBottom",
    group: "Sidebar",
    label: "Padding bottom",
    value: 10,
    max: 32,
    source: "sidebar panel `pb-[10px]`",
    selectors: ['[data-slot="vertical-tabs-sidebar"]'],
    declare: (v) => ({ "padding-block-end": v }),
  },
  {
    id: "actionHeight",
    group: "Top actions",
    label: "Height",
    value: 28,
    min: 20,
    max: 40,
    source: "list.tsx `ListAction` and titlebar.tsx `SidebarAction` `h-7`",
    selectors: ['[data-component="navigation-list"] [data-titlebar-tab-action]'],
    declare: (v) => ({ height: v }),
  },
  {
    id: "actionSize",
    group: "Top actions",
    label: "Font size",
    value: 13,
    min: 10,
    max: 16,
    source: "list.tsx `ListAction` and titlebar.tsx `SidebarAction` `text-[13px]`",
    selectors: ['[data-component="navigation-list"] [data-titlebar-tab-action]'],
    declare: (v) => ({ "font-size": v }),
  },
  {
    id: "actionColor",
    group: "Top actions",
    label: "Color",
    value: "faint",
    options: COLORS,
    source: "list.tsx `ListAction` and titlebar.tsx `SidebarAction` `text-v2-text-text-faint`",
    selectors: ['[data-component="navigation-list"] [data-titlebar-tab-action]:not(:hover)'],
    declare: (v) => ({ color: color(v) }),
  },
  {
    id: "actionGap",
    group: "Top actions",
    label: "Gap between",
    value: 3,
    max: 16,
    source: "list.tsx actions column `gap-[3px]`",
    selectors: ['[data-component="navigation-list"] > :first-child'],
    declare: (v) => ({ gap: v }),
  },
  {
    id: "listTop",
    group: "Top actions",
    label: "Space below",
    value: 8,
    max: 32,
    source: "list.tsx spacer under the actions `h-2`",
    selectors: ['[data-component="navigation-list"] > div[aria-hidden="true"]'],
    declare: (v) => ({ height: v }),
  },
  {
    id: "sectionGap",
    group: "Sections",
    label: "Gap between sections",
    value: 10,
    max: 32,
    source: 'list.tsx sections column inside `data-slot="navigation-scroll"` `gap-2.5`',
    selectors: ['[data-slot="navigation-scroll"] > :first-child'],
    declare: (v) => ({ gap: v }),
  },
  {
    id: "headingHeight",
    group: "Sections",
    label: "Heading height",
    value: 24,
    min: 16,
    max: 40,
    source: "list.tsx `SectionHeader` `h-6`",
    selectors: ['[data-slot="navigation-section-header"]', ...HEADING],
    declare: (v) => ({ height: v }),
  },
  {
    id: "headingBelow",
    group: "Sections",
    label: "Space under heading",
    value: 0,
    max: 16,
    source: "list.tsx `SectionHeader` (none today)",
    selectors: ['[data-slot="navigation-section-header"]'],
    declare: (v) => ({ "margin-block-end": v }),
  },
  {
    id: "headingStart",
    group: "Sections",
    label: "Heading padding start",
    value: 8,
    max: 24,
    source: "list.tsx `SectionHeader` `ps-2`",
    selectors: HEADING,
    declare: (v) => ({ "padding-inline-start": v }),
  },
  {
    id: "headingSize",
    group: "Sections",
    label: "Heading font size",
    value: 13,
    min: 10,
    max: 16,
    source: "list.tsx `SectionHeader` `text-[13px]`",
    selectors: HEADING,
    declare: (v) => ({ "font-size": v }),
  },
  {
    id: "headingWeight",
    group: "Sections",
    label: "Heading weight",
    value: "530",
    options: WEIGHTS,
    source: "list.tsx `SectionHeader` `font-medium` (530)",
    selectors: HEADING,
    declare: weight,
  },
  {
    id: "headingColor",
    group: "Sections",
    label: "Heading color",
    value: "muted",
    options: COLORS,
    source: "list.tsx `SectionHeader` `text-v2-text-text-muted`",
    selectors: HEADING.map((selector) => `${selector}:not(:hover)`),
    declare: (v) => ({ color: color(v) }),
  },
  {
    id: "rowGap",
    group: "Rows",
    label: "Gap between rows",
    value: 0,
    max: 12,
    source: "navigation.css `[data-titlebar-tab-list]` `gap: 0`",
    selectors: ['[data-component="navigation-list"] [data-titlebar-tab-list][data-orientation="vertical"]'],
    declare: (v) => ({ gap: v }),
  },
  {
    id: "rowRadius",
    group: "Rows",
    label: "Corner radius",
    value: 6,
    max: 14,
    source: 'tab-nav.tsx `TabNavItem` and row.tsx `data-slot="navigation-row-link"` `rounded-[6px]`',
    selectors: ['[data-slot="navigation-row"] [data-titlebar-tab]', '[data-slot="navigation-row-link"]'],
    declare: (v) => ({ "border-radius": v }),
  },
  {
    id: "titleSize",
    group: "Rows",
    label: "Title font size",
    value: 13,
    min: 10,
    max: 16,
    source: "tab-nav.tsx `tab-link` and row.tsx `navigation-row-title` `text-[13px]`",
    selectors: TITLE,
    declare: (v) => ({ "font-size": v }),
  },
  {
    id: "titleWeight",
    group: "Rows",
    label: "Title weight",
    value: "440",
    options: WEIGHTS,
    source: "navigation.css `tab-link` `--font-weight-regular` (440)",
    selectors: TITLE,
    declare: weight,
  },
  {
    id: "titleColor",
    group: "Rows",
    label: "Title color",
    value: "base",
    options: COLORS,
    source: "navigation.css `tab-link` and row.tsx `navigation-row-title` `--v2-text-text-base`",
    selectors: TITLE,
    declare: (v) => ({ color: color(v) }),
  },
  {
    id: "dotSize",
    group: "Rows",
    label: "Status dot",
    value: 7,
    min: 4,
    max: 12,
    source: "row.tsx `StatusMark` and list.tsx section mark `size-[7px]`",
    selectors: [
      '[data-slot="navigation-row-age"] > span[aria-hidden]',
      '[data-slot="navigation-row-status"] > span[aria-hidden]',
      '[data-slot="navigation-section-mark"] > span',
    ],
    declare: (v) => ({ width: v, height: v }),
  },
  {
    id: "compactHeight",
    group: "Compact rows",
    label: "Height",
    value: 28,
    min: 20,
    max: 40,
    source: "tab-nav.tsx `TabNavItem` and `DraftTabItem` `h-7`",
    selectors: ['[data-slot="navigation-row"] [data-titlebar-tab]'],
    declare: (v) => ({ height: v }),
  },
  {
    id: "compactPadX",
    group: "Compact rows",
    label: "Padding inline",
    value: 6,
    max: 16,
    source: "tab-nav.tsx `TabNavItem` `px-1.5`",
    selectors: ['[data-slot="navigation-row"] [data-titlebar-tab]'],
    declare: (v) => ({ "padding-inline": v }),
  },
  {
    id: "compactGap",
    group: "Compact rows",
    label: "Icon to title",
    value: 6,
    max: 16,
    source: "tab-nav.tsx `tab-link` `gap-1.5`",
    selectors: ['[data-slot="navigation-row"] [data-slot="tab-link"]'],
    declare: (v) => ({ gap: v }),
  },
  {
    id: "detailedPadY",
    group: "Detailed rows",
    label: "Padding block",
    value: 8,
    max: 16,
    source: "row.tsx `RowLines` `p-2`",
    selectors: ['[data-slot="navigation-row-lines"]'],
    declare: (v) => ({ "padding-block": v }),
  },
  {
    id: "detailedPadX",
    group: "Detailed rows",
    label: "Padding inline",
    value: 8,
    max: 16,
    source: "row.tsx `RowLines` `p-2`",
    selectors: ['[data-slot="navigation-row-lines"]'],
    declare: (v) => ({ "padding-inline": v }),
  },
  {
    id: "lineGap",
    group: "Detailed rows",
    label: "Gap between lines",
    value: 6,
    max: 16,
    source: "row.tsx `RowLines` `gap-1.5`",
    selectors: ['[data-slot="navigation-row-lines"]'],
    declare: (v) => ({ gap: v }),
  },
  {
    id: "itemGap",
    group: "Detailed rows",
    label: "Gap between items",
    value: 8,
    max: 16,
    source: "row.tsx `navigation-row-line` `gap-2`",
    selectors: ['[data-slot="navigation-row-line"]'],
    declare: (v) => ({ gap: v }),
  },
  {
    id: "lineHeight",
    group: "Detailed rows",
    label: "Line height",
    value: 16,
    min: 12,
    max: 24,
    source: "row.tsx `navigation-row-line` `h-4 leading-4`",
    selectors: ['[data-slot="navigation-row-line"]'],
    declare: (v) => ({ height: v, "line-height": v }),
  },
  {
    id: "metaSize",
    group: "Detailed rows",
    label: "Line 2+ font size",
    value: 13,
    min: 10,
    max: 16,
    source: "row.tsx `navigation-row-line` `text-[13px]`",
    selectors: META,
    declare: (v) => ({ "font-size": v }),
  },
  {
    id: "metaColor",
    group: "Detailed rows",
    label: "Line 2+ color",
    value: "muted",
    options: COLORS,
    source: "row.tsx `navigation-row-line` `text-v2-text-text-muted`",
    selectors: META,
    declare: (v) => ({ color: color(v) }),
  },
  {
    id: "timeSize",
    group: "Detailed rows",
    label: "Time font size",
    value: 12,
    min: 10,
    max: 16,
    source: "row.tsx `navigation-row-age` `text-[12px]`",
    selectors: ['[data-slot="navigation-row-age"]'],
    declare: (v) => ({ "font-size": v }),
  },
  {
    id: "fadeOne",
    group: "Hover actions",
    label: "Fade, one button",
    value: 16,
    max: 48,
    source: "navigation.css `--navigation-row-fade: 16px`",
    selectors: ['[data-slot="navigation-row"]:has(> [data-slot="navigation-row-actions"][data-count="1"])'],
    declare: (v) => ({ "--navigation-row-fade": v }),
  },
  {
    id: "fadeMany",
    group: "Hover actions",
    label: "Fade, more buttons",
    value: 24,
    max: 48,
    source: "navigation.css `--navigation-row-fade: 24px`",
    selectors: ['[data-slot="navigation-row"]:has(> [data-slot="navigation-row-actions"]:not([data-count="1"]))'],
    declare: (v) => ({ "--navigation-row-fade": v }),
  },
  {
    id: "actionButtonsGap",
    group: "Hover actions",
    label: "Gap between buttons",
    value: 2,
    max: 12,
    source: "navigation.css `navigation-row-actions` `gap: 2px`",
    selectors: ['[data-slot="navigation-row-actions"]'],
    declare: (v) => ({ gap: v }),
  },
]

const KNOB_GROUPS = [...new Set(KNOBS.map((knob) => knob.group))]

const COMPARES = {
  single: "One preview",
  details: "Row details",
  groupBy: "Group by",
  grid: "Group by × Row details",
} as const

type Compare = keyof typeof COMPARES

const COMPARE_KEYS: Compare[] = ["single", "details", "groupBy", "grid"]

const GROUP_BY_LABELS: Record<GroupBy, string> = {
  none: "Don't group",
  status: "Status",
  project: "Project",
  server: "Server",
}

const DETAIL_LABELS: Record<RowDetails, string> = { compact: "Compact", detailed: "Detailed", custom: "Custom" }

const SHOW_LABELS = { "5": "5", "10": "10", "30": "30", week: "Last 7 days", all: "All" } as const

const ACTION_LABELS = { markRead: "Mark read", hideUntilReply: "Hide until reply", pin: "Pin", archive: "Archive" }

const ITEM_LABELS = {
  projectIcon: "Project icon",
  title: "Title",
  time: "Time",
  projectName: "Project name",
  branch: "Branch",
  worktree: "Worktree",
  server: "Server",
  subagents: "Running subagents",
} as const

const LANE_LABELS = { line1: "Line 1", line2: "Line 2", hidden: "Hidden" } as const

type ListSettings = Pick<
  NavigationSettings,
  "groupBy" | "rowDetails" | "show" | "rowActions" | "subagents" | "archived" | "runningAtBottom"
> & { rowLayout: RowLayout }

const SETTING_KEYS = [
  "groupBy",
  "rowDetails",
  "show",
  "rowActions",
  "subagents",
  "archived",
  "runningAtBottom",
] as const

type Saved = {
  compare: Compare
  width: number
  height: number
  hints: boolean
  servers: boolean
  drafts: boolean
  pins: boolean
  groups: boolean
  settings: ListSettings
  knobs: Record<string, number | string>
}

const defaultSettings = (): ListSettings => ({
  groupBy: DEFAULT_NAVIGATION.groupBy,
  rowDetails: DEFAULT_NAVIGATION.rowDetails,
  show: DEFAULT_NAVIGATION.show,
  rowActions: [...DEFAULT_NAVIGATION.rowActions],
  subagents: DEFAULT_NAVIGATION.subagents,
  archived: DEFAULT_NAVIGATION.archived,
  runningAtBottom: DEFAULT_NAVIGATION.runningAtBottom,
  rowLayout: structuredClone(DEFAULT_ROW_LAYOUT),
})

const defaults = (): Saved => ({
  compare: "details",
  width: 280,
  height: 720,
  hints: false,
  servers: true,
  drafts: true,
  pins: true,
  groups: true,
  settings: defaultSettings(),
  knobs: Object.fromEntries(KNOBS.map((knob) => [knob.id, knob.value])),
})

function load(): Saved {
  const base = defaults()

  const stored = localStorage.getItem(STORAGE)

  if (!stored) return base

  const value: Partial<Saved> = JSON.parse(stored)

  return {
    ...base,
    ...value,
    settings: { ...base.settings, ...value.settings },
    knobs: { ...base.knobs, ...value.knobs },
  }
}

const unit = (knob: Knob, value: number | string) => (knob.options ? String(value) : `${value}px`)

const changedKnobs = (knobs: Saved["knobs"]) => KNOBS.filter((knob) => knobs[knob.id] !== knob.value)

function knobCss(knobs: Saved["knobs"], important: boolean) {
  return changedKnobs(knobs)
    .map((knob) => {
      const body = Object.entries(knob.declare(unit(knob, knobs[knob.id])))
        .map(([property, value]) => `  ${property}: ${value}${important ? " !important" : ""};`)
        .join("\n")

      return `${knob.selectors.map((selector) => `${SCOPE} ${selector}`).join(",\n")} {\n${body}\n}`
    })
    .join("\n\n")
}

const display = (value: string | boolean | readonly string[]) =>
  Array.isArray(value) ? `[${value.join(", ")}]` : String(value)

function changedSettings(settings: ListSettings) {
  const base = defaultSettings()

  const lines = SETTING_KEYS.flatMap((key) => {
    const before = display(base[key])

    const after = display(settings[key])

    return before === after ? [] : [`- \`${key}\`: ${before} → ${after}`]
  })

  if (sameLayout(settings.rowLayout, base.rowLayout)) return lines

  return [
    ...lines,
    `- \`rowLayout\`: line1 [${settings.rowLayout.line1.join(", ")}], line2 [${settings.rowLayout.line2.join(", ")}], forms branch ${settings.rowLayout.forms.branch}, server ${settings.rowLayout.forms.server}`,
  ]
}

function report(saved: Saved) {
  const knobs = changedKnobs(saved.knobs)

  const settings = changedSettings(saved.settings)

  if (knobs.length === 0 && settings.length === 0) return ""

  const sections = [
    "New navigation sidebar changes from the Lab playground (App/Navigation/Sidebar playground).",
    knobs.length > 0 &&
      [
        "Spacing and type (shipped → new):",
        ...knobs.map(
          (knob) =>
            `- ${knob.group} / ${knob.label}: ${unit(knob, knob.value)} → ${unit(knob, saved.knobs[knob.id])} (${knob.source})`,
        ),
        "",
        "The playground applied them with this CSS; move each value into the source above rather than adding the CSS:",
        "```css",
        knobCss(saved.knobs, false),
        "```",
      ].join("\n"),
    settings.length > 0 &&
      ["Settings used, compared with `DEFAULT_NAVIGATION` / `DEFAULT_ROW_LAYOUT` in model.ts:", ...settings].join("\n"),
  ]

  return sections.filter(Boolean).join("\n\n")
}

function NavigationPlaygroundLab() {
  const history = createMemoryHistory()

  return (
    <MemoryRouter history={history}>
      <Route
        path="*all"
        component={() => (
          <DialogLabRuntime>
            <Workbench />
          </DialogLabRuntime>
        )}
      />
    </MemoryRouter>
  )
}

type World = {
  sessions: NavSession[]
  pins: NavigationKey[]
  groups: NavigationGroups
  hidden: HiddenUntilReply
  filters: NavigationFilters
  selected: RowKey | undefined
  collapsed: Record<string, boolean>
  expanded: Record<string, number>
  log: string
}

function createWorld(): World {
  const sessions = fixtureSessions()

  return {
    sessions,
    pins: [sessions[0].key],
    groups: fixtureGroups(sessions),
    hidden: {},
    filters: EMPTY_FILTERS,
    selected: sessions.find((item) => item.id === "ses_guide")?.key,
    collapsed: {},
    expanded: {},
    log: "",
  }
}

function Workbench() {
  const [saved, setSaved] = createStore<Saved>(load())

  const [world, setWorld] = createStore<World>(createWorld())

  const [copied, setCopied] = createSignal(false)

  createEffect(() => localStorage.setItem(STORAGE, JSON.stringify(saved)))

  const changes = () => changedKnobs(saved.knobs).length + changedSettings(saved.settings).length

  const text = createMemo(() => report(saved))

  const copy = async () => {
    await navigator.clipboard.writeText(text())
    setCopied(true)
    setTimeout(() => setCopied(false), 1500)
  }

  const panes = createMemo(() => {
    const groupBys: GroupBy[] =
      saved.compare === "groupBy" || saved.compare === "grid" ? [...GROUP_BYS] : [saved.settings.groupBy]

    const details: RowDetails[] =
      saved.compare === "details" || saved.compare === "grid" ? [...ROW_DETAILS] : [saved.settings.rowDetails]

    return groupBys.flatMap((groupBy) =>
      details.map((rowDetails) => ({
        groupBy,
        rowDetails,
        label: [
          groupBys.length > 1 || saved.compare === "single" ? GROUP_BY_LABELS[groupBy] : undefined,
          details.length > 1 || saved.compare === "single" ? DETAIL_LABELS[rowDetails] : undefined,
        ]
          .filter(Boolean)
          .join(" · "),
      })),
    )
  })

  return (
    <div class="flex size-full min-h-0 bg-v2-background-bg-base text-[12px] leading-4 text-v2-text-text-muted">
      <style>{knobCss(saved.knobs, true)}</style>
      <aside class="flex w-[280px] shrink-0 flex-col overflow-y-auto border-e border-v2-border-border-muted">
        <Group title="Previews">
          <SelectControl
            label="Compare"
            value={saved.compare}
            options={COMPARE_KEYS}
            labels={COMPARES}
            onChange={(value) => setSaved("compare", value)}
          />
          <NumberControl
            label="Sidebar width"
            value={saved.width}
            min={136}
            max={480}
            step={4}
            onChange={(value) => setSaved("width", value)}
          />
          <NumberControl
            label="Sidebar height"
            value={saved.height}
            min={240}
            max={1200}
            step={20}
            onChange={(value) => setSaved("height", value)}
          />
          <ToggleControl label="Hold ⌘ (shortcut numbers)" value={saved.hints} onChange={(v) => setSaved("hints", v)} />
        </Group>
        <Group title="Data">
          <ToggleControl label="Two servers" value={saved.servers} onChange={(v) => setSaved("servers", v)} />
          <ToggleControl label="Draft" value={saved.drafts} onChange={(v) => setSaved("drafts", v)} />
          <ToggleControl label="Pinned session" value={saved.pins} onChange={(v) => setSaved("pins", v)} />
          <ToggleControl label="A group you made" value={saved.groups} onChange={(v) => setSaved("groups", v)} />
          <button type="button" class={LINK} onClick={() => setWorld(createWorld())}>
            Reset sessions, pins and groups
          </button>
        </Group>
        <SettingsControls settings={saved.settings} compare={saved.compare} setSaved={setSaved} />
        <For each={KNOB_GROUPS}>
          {(group) => (
            <Group title={group}>
              <For each={KNOBS.filter((knob) => knob.group === group)}>
                {(knob) => (
                  <Show
                    when={knob.options}
                    fallback={
                      <NumberControl
                        label={knob.label}
                        value={Number(saved.knobs[knob.id])}
                        min={knob.min ?? 0}
                        max={knob.max ?? 32}
                        step={knob.step ?? 1}
                        unit="px"
                        shipped={Number(knob.value)}
                        title={knob.source}
                        onChange={(value) => setSaved("knobs", knob.id, value)}
                      />
                    }
                  >
                    {(options) => (
                      <SelectControl
                        label={knob.label}
                        value={String(saved.knobs[knob.id])}
                        options={options()}
                        shipped={String(knob.value)}
                        title={knob.source}
                        onChange={(value) => setSaved("knobs", knob.id, value)}
                      />
                    )}
                  </Show>
                )}
              </For>
            </Group>
          )}
        </For>
      </aside>
      <main class="flex min-w-0 flex-1 flex-col overflow-auto">
        <div class="sticky top-0 z-20 flex shrink-0 flex-wrap items-center gap-3 border-b border-v2-border-border-muted bg-v2-background-bg-base px-6 py-3">
          <span class="whitespace-nowrap text-[13px] font-medium text-v2-text-text-base">
            {changes() === 0 ? "No changes from what ships" : `${changes()} changed from what ships`}
          </span>
          <button type="button" class={BUTTON} disabled={changes() === 0} onClick={() => void copy()}>
            {copied() ? "Copied" : "Copy for agent"}
          </button>
          <button
            type="button"
            class={BUTTON}
            disabled={changedKnobs(saved.knobs).length === 0}
            onClick={() => setSaved("knobs", defaults().knobs)}
          >
            Reset spacing and type
          </button>
          <button type="button" class={BUTTON} onClick={() => setSaved(defaults())}>
            Reset everything
          </button>
          <Show when={world.log}>
            <span aria-live="polite" class="ms-auto text-v2-text-text-faint">
              {world.log}
            </span>
          </Show>
        </div>
        <Show when={text()}>
          <details class="shrink-0 border-b border-v2-border-border-muted px-6 py-3">
            <summary class="cursor-pointer text-v2-text-text-base">What Copy for agent writes</summary>
            <pre class="mt-2 overflow-x-auto whitespace-pre-wrap font-mono text-[11px] leading-4 text-v2-text-text-muted">
              {text()}
            </pre>
          </details>
        </Show>
        <div class="flex flex-wrap items-start gap-6 p-6">
          <For each={panes()}>
            {(pane) => (
              <Pane
                label={pane.label}
                saved={saved}
                settings={{ ...saved.settings, groupBy: pane.groupBy, rowDetails: pane.rowDetails }}
                world={world}
                setWorld={setWorld}
              />
            )}
          </For>
        </div>
      </main>
    </div>
  )
}

function SettingsControls(props: { settings: ListSettings; compare: Compare; setSaved: SetStoreFunction<Saved> }) {
  const dialog = useDialog()

  const set = <K extends keyof ListSettings>(key: K, value: ListSettings[K]) => props.setSaved("settings", key, value)

  const layout = () => props.settings.rowLayout

  return (
    <Group title="Settings">
      <SelectControl
        label="Group by"
        value={props.settings.groupBy}
        options={GROUP_BYS}
        labels={GROUP_BY_LABELS}
        shipped={DEFAULT_NAVIGATION.groupBy}
        disabled={props.compare === "groupBy" || props.compare === "grid"}
        onChange={(value) => set("groupBy", value)}
      />
      <SelectControl
        label="Row details"
        value={props.settings.rowDetails}
        options={ROW_DETAILS}
        labels={DETAIL_LABELS}
        shipped={DEFAULT_NAVIGATION.rowDetails}
        disabled={props.compare === "details" || props.compare === "grid"}
        onChange={(value) => set("rowDetails", value)}
      />
      <SelectControl
        label="Sessions to show"
        value={props.settings.show}
        options={SHOW_COUNTS}
        labels={SHOW_LABELS}
        shipped={DEFAULT_NAVIGATION.show}
        onChange={(value) => set("show", value)}
      />
      <span class="pt-1 text-v2-text-text-faint">Row actions</span>
      <For each={ROW_ACTIONS}>
        {(action) => (
          <ToggleControl
            label={ACTION_LABELS[action]}
            value={props.settings.rowActions.includes(action)}
            onChange={(on) => set("rowActions", toggleRowAction(props.settings.rowActions, action, on))}
          />
        )}
      </For>
      <ToggleControl label="Subagents" value={props.settings.subagents} onChange={(v) => set("subagents", v)} />
      <ToggleControl label="Show archived" value={props.settings.archived} onChange={(v) => set("archived", v)} />
      <ToggleControl
        label="Running at the bottom"
        value={props.settings.runningAtBottom}
        onChange={(v) => set("runningAtBottom", v)}
      />
      <span class="pt-1 text-v2-text-text-faint">Custom row layout</span>
      <For each={ROW_ITEMS}>
        {(item) => (
          <SelectControl
            label={ITEM_LABELS[item]}
            value={laneOf(layout(), item)}
            options={item === "title" ? LANES.filter((lane) => lane !== "hidden") : LANES}
            labels={LANE_LABELS}
            onChange={(lane) => set("rowLayout", moveItem(structuredClone(layout()), item, lane))}
          />
        )}
      </For>
      <For each={FORM_ITEMS}>
        {(item) => (
          <SelectControl
            label={`${ITEM_LABELS[item]} shows`}
            value={layout().forms[item]}
            options={ITEM_FORMS}
            onChange={(form) => set("rowLayout", setForm(structuredClone(layout()), item, form))}
          />
        )}
      </For>
      <button
        type="button"
        class={LINK}
        onClick={() =>
          void dialog.show(() => (
            <NavigationLayoutDialog
              layout={structuredClone(layout())}
              onSave={(next) => {
                set("rowLayout", next)
                set("rowDetails", "custom")
              }}
            />
          ))
        }
      >
        Open the layout editor…
      </button>
    </Group>
  )
}

function Pane(props: {
  label: string
  saved: Saved
  settings: ListSettings
  world: World
  setWorld: SetStoreFunction<World>
}) {
  const language = useLanguage()

  const command = useCommand()

  const settings = (): NavigationSettings => ({ ...DEFAULT_NAVIGATION, enabled: true, seeded: true, ...props.settings })

  const servers = (): NavServer[] =>
    props.saved.servers
      ? [
          { key: local, name: "This computer" },
          { key: build, name: "Build server" },
        ]
      : [{ key: local, name: "This computer" }]

  const sessions = () =>
    props.saved.servers ? props.world.sessions : props.world.sessions.filter((item) => item.server === local)

  const view = createMemo(() =>
    navigationView(
      {
        sessions: sessions(),
        drafts: props.saved.drafts ? [draft] : [],
        pins: props.saved.pins ? props.world.pins : [],
        groups: props.saved.groups ? props.world.groups : EMPTY_NAVIGATION_GROUPS,
        selected: props.world.selected,
        open: [],
        now,
        servers: servers(),
        projects: navProjects.filter((project) => props.saved.servers || project.server === local),
        view: { filters: props.world.filters, collapsed: props.world.collapsed, expanded: props.world.expanded },
        hiddenUntilReply: props.world.hidden,
      },
      settings(),
    ),
  )

  const log = (text: string) => props.setWorld("log", text)

  const name = (key: RowKey) => props.world.sessions.find((item) => item.key === key)?.title ?? key

  const update = (key: RowKey, change: Partial<NavSession>) =>
    props.setWorld("sessions", (item: NavSession) => item.key === key, change)

  const groups = () => (props.saved.groups ? props.world.groups : EMPTY_NAVIGATION_GROUPS)

  const setGroups = (next: NavigationGroups) => {
    props.setWorld("groups", next)
    props.setWorld("log", "")
  }

  const action = (icon: string, label: string, keybind: string[] = []) => (
    <button
      type="button"
      data-titlebar-tab-action
      class="group flex h-7 w-full shrink-0 items-center gap-2 rounded-[6px] px-2 text-[13px] leading-[var(--line-height-compact)] text-v2-text-text-faint hover:text-v2-text-text-base"
      aria-label={label}
      onClick={() => log(label)}
    >
      <Icon name={icon} class="shrink-0" />
      <span class="min-w-0 truncate">{label}</span>
      <Show when={keybind.length > 0}>
        <div class="ms-auto hidden shrink-0 group-hover:block" aria-hidden="true">
          <Keybind keys={keybind} variant="neutral" dir="ltr" />
        </div>
      </Show>
    </button>
  )

  return (
    <section class="flex shrink-0 flex-col gap-2">
      <span class="text-[12px] font-medium text-v2-text-text-base">{props.label}</span>
      <div data-slot="navigation-playground-pane" data-shortcut-hints={props.saved.hints ? "" : undefined}>
        <div
          data-slot="vertical-tabs-sidebar"
          class="flex min-h-0 flex-col overflow-hidden rounded-[6px] bg-v2-background-bg-deep pt-2 pb-[10px] ps-[11px] pe-[3px]"
          style={{
            width: `${props.saved.width}px`,
            height: `${props.saved.height}px`,
            "--sidebar-inset-start": "11px",
            "--sidebar-inset-end": "3px",
          }}
        >
          <NavigationList
            view={view()}
            settings={settings()}
            now={now}
            servers={servers()}
            groups={groups().groups}
            actions={
              <>
                {action("sessions-stack", language.t("navigation.allSessions"), command.keybindParts("home.toggle"))}
                {action("clock", language.t("automations.title"))}
                {action("settings-gear", language.t("sidebar.settings"))}
              </>
            }
            filter={
              <NavigationFilterMenu
                filters={props.world.filters}
                onFilters={(filters) => props.setWorld("filters", filters)}
                projects={navProjects}
                servers={servers()}
              />
            }
            onOpen={(key) => {
              props.setWorld("selected", key)

              const item = props.world.sessions.find((entry) => entry.key === key)

              if (item?.status === "unread") update(key, { status: "idle" })
            }}
            onToggleSection={(id) => props.setWorld("collapsed", id, (value: boolean | undefined) => !value)}
            onShowMore={(id) =>
              props.setWorld(
                "expanded",
                id,
                (value: number | undefined) => (value ?? 0) + moreStep(props.settings.show),
              )
            }
            onNewSession={() => log("New session")}
            onClearFilters={() => props.setWorld("filters", EMPTY_FILTERS)}
            onPin={(key, pinned) =>
              props.setWorld("pins", (pins: NavigationKey[]) =>
                pinned ? [...pins.filter((item) => item !== key), key] : pins.filter((item) => item !== key),
              )
            }
            onAssignGroup={(key, group) => setGroups(assignGroup(groups(), key, group))}
            onNewGroup={(key) =>
              setGroups(
                createGroup(
                  groups(),
                  {
                    id: `group-${groups().groups.length + 1}`,
                    name: "New group",
                    color: GROUP_COLORS[groups().groups.length % GROUP_COLORS.length],
                  },
                  [key],
                ),
              )
            }
            onRename={(key, title) => update(key, { title })}
            onDelete={(key) => {
              log(`Deleted ${name(key)}`)
              props.setWorld("sessions", (list: NavSession[]) => list.filter((item) => item.key !== key))
            }}
            onCloseDraft={() => log("Close draft (turn Draft off under Data)")}
            onRenameGroup={(id, value) => setGroups(renameGroup(groups(), id, value))}
            onRecolorGroup={(id, value) => setGroups(recolorGroup(groups(), id, value))}
            onUngroup={(id) => setGroups(ungroup(groups(), id))}
            rowActions={(row) => (
              <NavigationRowActionButtons
                row={row}
                actions={
                  row.pinned ? toggleRowAction(props.settings.rowActions, "pin", true) : props.settings.rowActions
                }
                onArchive={(key, archived) => update(key, { archived })}
                onPin={(key, pinned) =>
                  props.setWorld("pins", (pins: NavigationKey[]) =>
                    pinned ? [...pins, key] : pins.filter((item) => item !== key),
                  )
                }
                onMarkRead={(key, read) => update(key, { status: read ? "idle" : "unread" })}
                onHide={(key) => props.setWorld("hidden", hide(props.world.hidden, key, row.session.activity))}
              />
            )}
          />
        </div>
      </div>
    </section>
  )
}

const BUTTON =
  "h-7 shrink-0 whitespace-nowrap rounded-[6px] border border-v2-border-border-base px-2.5 text-[12px] text-v2-text-text-base hover:bg-v2-overlay-simple-overlay-hover disabled:opacity-40"

const LINK = "self-start pt-1 text-[12px] text-v2-text-text-base underline-offset-2 hover:underline"

function Group(props: { title: string; children: JSX.Element }) {
  return (
    <details open class="border-b border-v2-border-border-muted">
      <summary class="cursor-pointer px-4 py-2.5 text-[12px] font-medium text-v2-text-text-base select-none">
        {props.title}
      </summary>
      <div class="flex flex-col gap-2 px-4 pb-3">{props.children}</div>
    </details>
  )
}

function Label(props: { label: string; changed: boolean; title?: string }) {
  return (
    <span class="flex min-w-0 items-center gap-1.5" title={props.title}>
      <Show when={props.changed}>
        <span aria-label="Changed" class="size-1.5 shrink-0 rounded-full bg-v2-background-bg-accent" />
      </Show>
      <span class="min-w-0 truncate" classList={{ "text-v2-text-text-base": props.changed }}>
        {props.label}
      </span>
    </span>
  )
}

function NumberControl(props: {
  label: string
  value: number
  min: number
  max: number
  step: number
  unit?: string
  shipped?: number
  title?: string
  onChange: (value: number) => void
}) {
  const changed = () => props.shipped !== undefined && props.value !== props.shipped

  return (
    <div class="flex flex-col gap-1">
      <div class="flex items-center justify-between gap-2">
        <Label label={props.label} changed={changed()} title={props.title} />
        <span class="flex shrink-0 items-center gap-1.5">
          <Show when={changed()}>
            <button
              type="button"
              class="text-v2-text-text-faint hover:text-v2-text-text-base"
              title={`Back to ${props.shipped}${props.unit ?? ""}`}
              onClick={() => props.onChange(props.shipped ?? props.value)}
            >
              Reset
            </button>
          </Show>
          <input
            type="number"
            aria-label={props.label}
            class="h-6 w-14 rounded-[4px] border border-v2-border-border-muted bg-transparent px-1 text-end tabular-nums text-v2-text-text-base"
            value={props.value}
            min={props.min}
            max={props.max}
            step={props.step}
            onInput={(event) => {
              const value = event.currentTarget.valueAsNumber

              if (!Number.isNaN(value)) props.onChange(value)
            }}
          />
        </span>
      </div>
      <input
        type="range"
        aria-label={props.label}
        class="w-full accent-[var(--v2-background-bg-accent)]"
        value={props.value}
        min={props.min}
        max={props.max}
        step={props.step}
        onInput={(event) => props.onChange(event.currentTarget.valueAsNumber)}
      />
    </div>
  )
}

function SelectControl<T extends string>(props: {
  label: string
  value: T
  options: readonly T[]
  labels?: Record<T, string>
  shipped?: T
  title?: string
  disabled?: boolean
  onChange: (value: T) => void
}) {
  const changed = () => props.shipped !== undefined && props.value !== props.shipped

  return (
    <label class="flex items-center justify-between gap-2" classList={{ "opacity-50": props.disabled }}>
      <Label label={props.label} changed={changed()} title={props.title} />
      <select
        class="h-6 max-w-[150px] rounded-[4px] border border-v2-border-border-muted bg-v2-background-bg-base px-1 text-v2-text-text-base"
        value={props.value}
        disabled={props.disabled}
        onChange={(event) => {
          const value = props.options.find((option) => option === event.currentTarget.value)

          if (value) props.onChange(value)
        }}
      >
        <For each={props.options}>
          {(option) => (
            <option value={option}>
              {props.labels?.[option] ?? option}
              {option === props.shipped ? " (ships)" : ""}
            </option>
          )}
        </For>
      </select>
    </label>
  )
}

function ToggleControl(props: { label: string; value: boolean; onChange: (value: boolean) => void }) {
  return (
    <label class="flex items-center justify-between gap-2">
      <span class="min-w-0 truncate">{props.label}</span>
      <input
        type="checkbox"
        class="accent-[var(--v2-background-bg-accent)]"
        checked={props.value}
        onChange={(event) => props.onChange(event.currentTarget.checked)}
      />
    </label>
  )
}

export default {
  title: "App/Navigation/Sidebar playground",
  id: "app-navigation-sidebar-playground",
  render: NavigationPlaygroundLab,
  parameters: {
    layout: "fullscreen",
    docs: {
      description: {
        component:
          "Every New navigation setting and the sidebar's spacing and type as knobs, over the production Sessions list with fixture sessions. Compare previews side by side, then Copy for agent to hand over what changed. Knobs are kept in this browser.",
      },
    },
  },
}

export const Playground = {}
