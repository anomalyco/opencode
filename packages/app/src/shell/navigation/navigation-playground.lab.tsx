import { useNavigate } from "@solidjs/router"
import { createEffect, createMemo, createSignal, For, onMount, Show } from "solid-js"
import { LAB_DIRECTORY } from "@/lab/dialog-runtime"
import type { LabArgs } from "@/lab/catalog"
import { useGlobal } from "@/runtime/server/runtime"
import { useSettings } from "@/settings/model"
import { useSettingsCommand } from "@/settings/command"
import { useLayout } from "@/shell/state/layout"
import { tabHref, useTabs, type Tab } from "@/shell/tabs/tabs"
import { PinsProvider } from "@/shell/titlebar/pinned-area"
import { createRouteTabSync } from "@/shell/titlebar/route-sync"
import { SidebarAction, useSidebarHomeLabel } from "@/shell/titlebar/sidebar-action"
import { useCommand } from "@/shell/commands/command"
import { useLanguage } from "@/runtime/i18n/language"
import { createNavigationGroups } from "./groups"
import {
  DEFAULT_NAVIGATION,
  DEFAULT_CUSTOM_LAYOUT,
  FORM_ITEMS,
  GROUP_BYS,
  ITEM_FORMS,
  LANES,
  ROW_ACTIONS,
  ROW_DETAILS,
  ROW_ITEMS,
  SHOW_COUNTS,
  type GroupBy,
  type NavigationSettings,
  type RowDetails,
  type RowLayout,
} from "./model"
import {
  arg,
  changedKnobs,
  choiceArg,
  FIXTURES,
  flag,
  knobArgs,
  knobArgTypes,
  knobCss,
  knobReport,
  local,
  pick,
  PlaygroundWindow,
  PREVIEW_ARG_TYPES,
  PREVIEW_ARGS,
  PROJECT_COLOR_KEYS,
  PROJECT_COLOR_LABELS,
  readFrame,
  SCOPE,
  SELECTED,
  SIDEBAR_KNOBS,
  SidebarFrame,
  SUBAGENT_COUNTS,
  Toolbar,
  withSubagents,
  withWorktrees,
  WORKTREE_KEYS,
  WORKTREE_LABELS,
  type Frame,
  type Knob,
  type ProjectColors,
  type Worktrees,
} from "./playground-kit"
import { laneOf, moveItem, sameLayout, setForm } from "./row-layout"
import { createNavigationGroupsPrune, createNavigationWindow, NavigationAnnouncer, NavigationSessions } from "./sidebar"

/*
 * A workbench for the New navigation sidebar in Sessions mode. Each preview is its own app runtime (settings, tabs,
 * pins, groups and servers) rendering the production sidebar: the shell's sidebar markup, its header and actions, and
 * `NavigationSessions` over the real source, Inbox index and view. Only the servers are fixtures, answered by a
 * mocked fetch (see `playground-kit.tsx`). "Copy for agent" writes what changed, with where each value lives.
 */

const TITLE = ['[data-slot="navigation-row"] [data-slot="tab-link"]', '[data-slot="navigation-row-title"]']

const HEADING = ['[data-slot="navigation-section-header"] > :is(button, div[id])']

const META = ['[data-slot="navigation-row-line"] ~ [data-slot="navigation-row-line"]']

const ACTION = ['[data-component="navigation-list"] [data-titlebar-tab-action]']

export const KNOBS: Knob[] = [
  ...SIDEBAR_KNOBS,
  {
    id: "actionHeight",
    group: "Top actions",
    label: "Height",
    scale: "space",
    ships: "7",
    source: "list.tsx `ListAction` and sidebar-action.tsx `SidebarAction` `h-7`",
    selectors: ACTION,
    declare: (v) => ({ height: v }),
  },
  {
    id: "actionPadX",
    group: "Top actions",
    label: "Padding inline",
    scale: "space",
    ships: "2",
    source: "list.tsx `ListAction` and sidebar-action.tsx `SidebarAction` `px-2`",
    selectors: ACTION,
    declare: (v) => ({ "padding-inline": v }),
  },
  {
    id: "actionIconGap",
    group: "Top actions",
    label: "Icon to label",
    scale: "space",
    ships: "2",
    source: "list.tsx `ListAction` and sidebar-action.tsx `SidebarAction` `gap-2`",
    selectors: ACTION,
    declare: (v) => ({ gap: v }),
  },
  {
    id: "actionSize",
    group: "Top actions",
    label: "Font size",
    scale: "font",
    ships: "13px",
    source: "list.tsx `ListAction` and sidebar-action.tsx `SidebarAction` `text-[13px]`",
    selectors: ACTION,
    declare: (v) => ({ "font-size": v }),
  },
  {
    id: "actionColor",
    group: "Top actions",
    label: "Color",
    scale: "color",
    ships: "faint",
    source: "list.tsx `ListAction` and sidebar-action.tsx `SidebarAction` `text-v2-text-text-faint`",
    selectors: ACTION.map((selector) => `${selector}:not(:hover, [data-state="pressed"])`),
    declare: (v) => ({ color: v }),
  },
  {
    id: "actionGap",
    group: "Top actions",
    label: "Gap between",
    scale: "space",
    ships: "3px",
    source: "list.tsx actions column `gap-[3px]`",
    selectors: ['[data-component="navigation-list"] > :first-child'],
    declare: (v) => ({ gap: v }),
  },
  {
    id: "listTop",
    group: "Top actions",
    label: "Space below",
    scale: "space",
    ships: "2",
    source: "list.tsx spacer under the actions `h-2`",
    selectors: ['[data-component="navigation-list"] > div[aria-hidden="true"]'],
    declare: (v) => ({ height: v }),
  },
  {
    id: "sectionGap",
    group: "Sections",
    label: "Gap between sections",
    scale: "space",
    ships: "3",
    source: 'list.tsx sections column inside `data-slot="navigation-scroll"` `gap-3`',
    selectors: ['[data-slot="navigation-scroll"] > :first-child'],
    declare: (v) => ({ gap: v }),
  },
  {
    id: "headingHeight",
    group: "Sections",
    label: "Heading height",
    scale: "space",
    ships: "6",
    source: "list.tsx `SectionHeader` `h-6`",
    selectors: ['[data-slot="navigation-section-header"]', ...HEADING],
    declare: (v) => ({ height: v }),
  },
  {
    id: "headingBelow",
    group: "Sections",
    label: "Space under heading",
    scale: "space",
    ships: "0",
    source: "list.tsx `SectionHeader` (none today)",
    selectors: ['[data-slot="navigation-section-header"]'],
    declare: (v) => ({ "margin-block-end": v }),
  },
  {
    id: "headingStart",
    group: "Sections",
    label: "Heading padding start",
    scale: "space",
    ships: "2",
    source: "list.tsx `SectionHeader` `ps-2`",
    selectors: HEADING,
    declare: (v) => ({ "padding-inline-start": v }),
  },
  {
    id: "headingSize",
    group: "Sections",
    label: "Heading font size",
    scale: "font",
    ships: "13px",
    source: "list.tsx `SectionHeader` `text-[13px]`",
    selectors: HEADING,
    declare: (v) => ({ "font-size": v }),
  },
  {
    id: "headingWeight",
    group: "Sections",
    label: "Heading weight",
    scale: "weight",
    ships: "medium",
    source: "list.tsx `SectionHeader` `font-medium`",
    selectors: HEADING,
    declare: (v) => ({ "font-weight": v }),
  },
  {
    id: "headingColor",
    group: "Sections",
    label: "Heading color",
    scale: "color",
    ships: "faint",
    source: "list.tsx `SectionHeader` `text-v2-text-text-faint`",
    selectors: HEADING.map((selector) => `${selector}:not(:hover)`),
    declare: (v) => ({ color: v }),
  },
  {
    id: "rowGap",
    group: "Rows",
    label: "Gap between rows",
    scale: "space",
    ships: "0",
    source: "navigation.css `[data-titlebar-tab-list]` `gap: 0`",
    selectors: ['[data-component="navigation-list"] [data-titlebar-tab-list][data-orientation="vertical"]'],
    declare: (v) => ({ gap: v }),
  },
  {
    id: "rowRadius",
    group: "Rows",
    label: "Corner radius",
    scale: "radius",
    ships: "6px",
    source: 'tab-nav.tsx `TabNavItem` and row.tsx `data-slot="navigation-row-link"` `rounded-[6px]`',
    selectors: ['[data-slot="navigation-row"] [data-titlebar-tab]', '[data-slot="navigation-row-link"]'],
    declare: (v) => ({ "border-radius": v }),
  },
  {
    id: "titleSize",
    group: "Rows",
    label: "Title font size",
    scale: "font",
    ships: "13px",
    source: "tab-nav.tsx `tab-link` and row.tsx `navigation-row-title` `text-[13px]`",
    selectors: TITLE,
    declare: (v) => ({ "font-size": v }),
  },
  {
    id: "titleWeight",
    group: "Rows",
    label: "Title weight",
    scale: "weight",
    ships: "regular",
    source: "navigation.css `tab-link` `font-weight: var(--font-weight-regular)`",
    selectors: TITLE,
    declare: (v) => ({ "font-weight": v }),
  },
  {
    id: "selectedTitleWeight",
    group: "Rows",
    label: "Current session title weight",
    scale: "weight",
    ships: "medium",
    source: 'navigation.css `[data-slot="navigation-row"][data-selected]` `font-weight: var(--font-weight-medium)`',
    selectors: [
      '[data-slot="navigation-row"][data-selected] [data-slot="tab-link"]',
      '[data-slot="navigation-row"][data-selected] [data-slot="navigation-row-title"]',
    ],
    declare: (v) => ({ "font-weight": v }),
  },
  {
    id: "titleColor",
    group: "Rows",
    label: "Title color",
    scale: "color",
    ships: "base",
    source: "navigation.css `tab-link` and row.tsx `navigation-row-title` `--v2-text-text-base`",
    selectors: TITLE,
    declare: (v) => ({ color: v }),
  },
  {
    id: "dotSize",
    group: "Rows",
    label: "Status dot",
    scale: "space",
    ships: "7px",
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
    scale: "space",
    ships: "7",
    source: "tab-nav.tsx `TabNavItem` and `DraftTabItem` `h-7`",
    selectors: ['[data-slot="navigation-row"] [data-titlebar-tab]'],
    declare: (v) => ({ height: v }),
  },
  {
    id: "compactPadX",
    group: "Compact rows",
    label: "Padding inline",
    scale: "space",
    ships: "1.5",
    source: "tab-nav.tsx `TabNavItem` `px-1.5`",
    selectors: ['[data-slot="navigation-row"] [data-titlebar-tab]'],
    declare: (v) => ({ "padding-inline": v }),
  },
  {
    id: "compactGap",
    group: "Compact rows",
    label: "Icon to title",
    scale: "space",
    ships: "1.5",
    source: "tab-nav.tsx `tab-link` `gap-1.5`",
    selectors: ['[data-slot="navigation-row"] [data-slot="tab-link"]'],
    declare: (v) => ({ gap: v }),
  },
  {
    id: "detailedPadY",
    group: "Detailed rows",
    label: "Padding block",
    scale: "space",
    ships: "2",
    source: "row.tsx `RowLines` `p-2`",
    selectors: ['[data-slot="navigation-row-lines"]'],
    declare: (v) => ({ "padding-block": v }),
  },
  {
    id: "detailedPadX",
    group: "Detailed rows",
    label: "Padding inline",
    scale: "space",
    ships: "2",
    source: "row.tsx `RowLines` `p-2`",
    selectors: ['[data-slot="navigation-row-lines"]'],
    declare: (v) => ({ "padding-inline": v }),
  },
  {
    id: "lineGap",
    group: "Detailed rows",
    label: "Gap between lines",
    scale: "space",
    ships: "1.5",
    source: "row.tsx `RowLines` `gap-1.5`",
    selectors: ['[data-slot="navigation-row-lines"]'],
    declare: (v) => ({ gap: v }),
  },
  {
    id: "itemGap",
    group: "Detailed rows",
    label: "Gap between items",
    scale: "space",
    ships: "2",
    source: "row.tsx `navigation-row-line` `gap-2`",
    selectors: ['[data-slot="navigation-row-line"]'],
    declare: (v) => ({ gap: v }),
  },
  {
    id: "lineHeight",
    group: "Detailed rows",
    label: "Line height",
    scale: "space",
    ships: "4",
    source: "row.tsx `navigation-row-line` `h-4` `leading-4`",
    selectors: ['[data-slot="navigation-row-line"]'],
    declare: (v) => ({ height: v, "line-height": v }),
  },
  {
    id: "metaSize",
    group: "Detailed rows",
    label: "Line 2+ font size",
    scale: "font",
    ships: "13px",
    source: "row.tsx `navigation-row-line` `text-[13px]`",
    selectors: META,
    declare: (v) => ({ "font-size": v }),
  },
  {
    id: "metaColor",
    group: "Detailed rows",
    label: "Line 2+ color",
    scale: "color",
    ships: "muted",
    source: "row.tsx `navigation-row-line` `text-v2-text-text-muted`",
    selectors: META,
    declare: (v) => ({ color: v }),
  },
  {
    id: "timeSize",
    group: "Detailed rows",
    label: "Time font size",
    scale: "font",
    ships: "12px",
    source: "row.tsx `navigation-row-age` `text-[12px]`",
    selectors: ['[data-slot="navigation-row-age"]'],
    declare: (v) => ({ "font-size": v }),
  },
  {
    id: "fadeOne",
    group: "Hover actions",
    label: "Fade, one button",
    scale: "space",
    ships: "4",
    source: "navigation.css `--navigation-row-fade: 16px`",
    selectors: ['[data-slot="navigation-row"]:has(> [data-slot="navigation-row-actions"][data-count="1"])'],
    declare: (v) => ({ "--navigation-row-fade": v }),
  },
  {
    id: "fadeMany",
    group: "Hover actions",
    label: "Fade, more buttons",
    scale: "space",
    ships: "6",
    source: "navigation.css `--navigation-row-fade: 24px`",
    selectors: ['[data-slot="navigation-row"]:has(> [data-slot="navigation-row-actions"]:not([data-count="1"]))'],
    declare: (v) => ({ "--navigation-row-fade": v }),
  },
  {
    id: "actionButtonsGap",
    group: "Hover actions",
    label: "Gap between buttons",
    scale: "space",
    ships: "0.5",
    source: "navigation.css `navigation-row-actions` `gap: 2px`",
    selectors: ['[data-slot="navigation-row-actions"]'],
    declare: (v) => ({ gap: v }),
  },
]

/** Without the rail, a group's sessions sit flush with the rest, as before. */
const NO_GROUP_RAIL = `${SCOPE} [data-titlebar-tab-list][data-group-rail] { padding-inline-start: 0 !important; }
${SCOPE} [data-titlebar-tab-list][data-group-rail]::before { display: none !important; }`

const groupRail = (args: LabArgs) => args.groupRail !== false

const COMPARES = {
  single: "One",
  details: "Row details",
  groupBy: "Group by",
  grid: "Both",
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

const LANE_LABELS = { line1: "Line 1", line2: "Line 2", line3: "Line 3", hidden: "Hidden" } as const

type ListSettings = Pick<
  NavigationSettings,
  "groupBy" | "rowDetails" | "show" | "rowActions" | "subagents" | "archived" | "runningAtBottom"
> & { rowLayout: RowLayout }

const layoutArgs = () => {
  const lanes = Object.fromEntries(
    ROW_ITEMS.map((item) => [
      `lane.${item}`,
      choiceArg(
        "Custom row layout",
        ITEM_LABELS[item],
        item === "title" ? LANES.filter((lane) => lane !== "hidden") : LANES,
        LANE_LABELS,
        laneOf(DEFAULT_CUSTOM_LAYOUT, item),
      ),
    ]),
  )

  const forms = Object.fromEntries(
    FORM_ITEMS.map((item) => [
      `form.${item}`,
      choiceArg(
        "Custom row layout",
        `${ITEM_LABELS[item]} shows`,
        ITEM_FORMS,
        { icon: "Icon", name: "Icon and name" },
        DEFAULT_CUSTOM_LAYOUT.forms[item],
      ),
    ]),
  )

  return { ...lanes, ...forms }
}

function readSettings(args: LabArgs): ListSettings {
  const layout = ROW_ITEMS.reduce(
    // Items stay where the default puts them unless their line changes, which appends them to the new one.
    (current, item) => {
      const lane = pick(args[`lane.${item}`], LANES, laneOf(DEFAULT_CUSTOM_LAYOUT, item))

      return lane === laneOf(current, item) ? current : moveItem(current, item, lane)
    },
    structuredClone(DEFAULT_CUSTOM_LAYOUT),
  )

  return {
    groupBy: pick(args.groupBy, GROUP_BYS, DEFAULT_NAVIGATION.groupBy),
    rowDetails: pick(args.rowDetails, ROW_DETAILS, DEFAULT_NAVIGATION.rowDetails),
    show: pick(args.show, SHOW_COUNTS, DEFAULT_NAVIGATION.show),
    rowActions: ROW_ACTIONS.filter((action) => flag(args[`action.${action}`])),
    subagents: flag(args.subagents),
    archived: flag(args.archived),
    runningAtBottom: flag(args.runningAtBottom),
    rowLayout: FORM_ITEMS.reduce(
      (current, item) =>
        setForm(current, item, pick(args[`form.${item}`], ITEM_FORMS, DEFAULT_CUSTOM_LAYOUT.forms[item])),
      layout,
    ),
  }
}

const SETTING_KEYS = [
  "groupBy",
  "rowDetails",
  "show",
  "rowActions",
  "subagents",
  "archived",
  "runningAtBottom",
] as const

const display = (value: string | boolean | readonly string[]) =>
  Array.isArray(value) ? `[${value.join(", ")}]` : String(value)

function changedSettings(settings: ListSettings) {
  const lines = SETTING_KEYS.flatMap((key) => {
    const before = display(DEFAULT_NAVIGATION[key])

    const after = display(settings[key])

    return before === after ? [] : [`- \`${key}\`: ${before} → ${after}`]
  })

  if (sameLayout(settings.rowLayout, DEFAULT_CUSTOM_LAYOUT)) return lines

  return [
    ...lines,
    `- \`rowLayout\`: line1 [${settings.rowLayout.line1.join(", ")}], line2 [${settings.rowLayout.line2.join(", ")}], forms branch ${settings.rowLayout.forms.branch}, worktree ${settings.rowLayout.forms.worktree}, server ${settings.rowLayout.forms.server}`,
  ]
}

const ARG_TYPES = {
  compare: choiceArg("Previews", "Compare", COMPARE_KEYS, COMPARES),
  ...PREVIEW_ARG_TYPES,
  servers: arg("Data", "Two servers"),
  drafts: arg("Data", "Draft"),
  pins: arg("Data", "Pinned session"),
  groups: arg("Data", "A group you made"),
  projectColors: choiceArg("Data", "Project colours", PROJECT_COLOR_KEYS, PROJECT_COLOR_LABELS, "none"),
  subagentCount: {
    ...choiceArg(
      "Data",
      "Subagents of one session",
      SUBAGENT_COUNTS,
      Object.fromEntries(SUBAGENT_COUNTS.map((count) => [count, count])),
      "2",
    ),
    description: "How many subagents Landing page spacing has. Turn Subagents on under Settings to see them.",
  },
  worktrees: {
    ...choiceArg("Data", "Sessions in a worktree", WORKTREE_KEYS, WORKTREE_LABELS),
    description: "Rows name the worktree once Worktree is on a line of the Custom row layout; Detailed hides it.",
  },
  branches: arg("Data", "Branches loaded", {
    description:
      "What rows show once a session in each folder has been opened; New navigation doesn't load them itself.",
  }),
  groupBy: choiceArg("Settings", "Group by", GROUP_BYS, GROUP_BY_LABELS, DEFAULT_NAVIGATION.groupBy),
  rowDetails: choiceArg("Settings", "Row details", ROW_DETAILS, DETAIL_LABELS, DEFAULT_NAVIGATION.rowDetails),
  show: choiceArg("Settings", "Sessions to show", SHOW_COUNTS, SHOW_LABELS, DEFAULT_NAVIGATION.show),
  ...Object.fromEntries(
    ROW_ACTIONS.map((action) => [`action.${action}`, arg("Settings", `Row action: ${ACTION_LABELS[action]}`)]),
  ),
  subagents: arg("Settings", "Subagents"),
  archived: arg("Settings", "Show archived"),
  runningAtBottom: arg("Settings", "Running at the bottom"),
  ...layoutArgs(),
  groupRail: arg("Sections", "Rail under groups (ships)", {
    description: "A group's sessions indent under its marker, with a line like the one under subagents.",
  }),
  ...knobArgTypes(KNOBS),
}

const ARGS: LabArgs = {
  compare: "details",
  ...PREVIEW_ARGS,
  servers: true,
  drafts: true,
  pins: true,
  groups: true,
  projectColors: "none",
  worktrees: "one",
  subagentCount: "2",
  branches: false,
  groupBy: DEFAULT_NAVIGATION.groupBy,
  rowDetails: DEFAULT_NAVIGATION.rowDetails,
  show: DEFAULT_NAVIGATION.show,
  ...Object.fromEntries(
    ROW_ACTIONS.map((action) => [`action.${action}`, DEFAULT_NAVIGATION.rowActions.includes(action)]),
  ),
  subagents: DEFAULT_NAVIGATION.subagents,
  archived: DEFAULT_NAVIGATION.archived,
  runningAtBottom: DEFAULT_NAVIGATION.runningAtBottom,
  ...Object.fromEntries(ROW_ITEMS.map((item) => [`lane.${item}`, laneOf(DEFAULT_CUSTOM_LAYOUT, item)])),
  ...Object.fromEntries(FORM_ITEMS.map((item) => [`form.${item}`, DEFAULT_CUSTOM_LAYOUT.forms[item]])),
  groupRail: true,
  ...knobArgs(KNOBS),
}

function report(args: LabArgs) {
  const knobs = knobReport(KNOBS, args)

  const settings = changedSettings(readSettings(args))

  const rail = groupRail(args)

  if (!knobs && settings.length === 0 && rail) return ""

  return [
    "New navigation sidebar changes from the Lab playground (App/Navigation/Sidebar playground).",
    knobs,
    !rail &&
      "Group rail: on → off. Remove `data-group-rail` from the group's rows in list.tsx and its rules in navigation.css.",
    settings.length > 0 &&
      ["Settings used, compared with `DEFAULT_NAVIGATION` / `DEFAULT_CUSTOM_LAYOUT` in model.ts:", ...settings].join(
        "\n",
      ),
  ]
    .filter(Boolean)
    .join("\n\n")
}

/** The sidebar around the previews, plus whether branches have loaded, which only Sessions rows show. */
type Preview = Frame & { branches: boolean }

function Workbench(props: { args: LabArgs }) {
  const [seed, setSeed] = createSignal(0)

  const settings = createMemo(() => readSettings(props.args))

  const changes = () =>
    changedKnobs(KNOBS, props.args).length + changedSettings(settings()).length + (groupRail(props.args) ? 0 : 1)

  const compare = () => pick(props.args.compare, COMPARE_KEYS, "details")

  const frame = createMemo((): Preview => ({ ...readFrame(props.args), branches: flag(props.args.branches) }))

  // What each preview's runtime is seeded with; changing it starts the previews over.
  const world = createMemo(
    (): World => ({
      seed: seed(),
      servers: flag(props.args.servers),
      drafts: flag(props.args.drafts),
      pins: flag(props.args.pins),
      groups: flag(props.args.groups),
      colors: pick(props.args.projectColors, PROJECT_COLOR_KEYS, "none"),
      worktrees: pick(props.args.worktrees, WORKTREE_KEYS, "one"),
      subagents: Number(pick(props.args.subagentCount, SUBAGENT_COUNTS, "2")),
    }),
    undefined,
    { equals: (a, b) => JSON.stringify(a) === JSON.stringify(b) },
  )

  const panes = createMemo(() => {
    const groupBys: GroupBy[] = compare() === "groupBy" || compare() === "grid" ? [...GROUP_BYS] : [settings().groupBy]

    const details: RowDetails[] =
      compare() === "details" || compare() === "grid" ? [...ROW_DETAILS] : [settings().rowDetails]

    return groupBys.flatMap((groupBy) =>
      details.map((rowDetails) => ({
        id: `${groupBy}-${rowDetails}`,
        groupBy,
        rowDetails,
        label: [
          groupBys.length > 1 || compare() === "single" ? GROUP_BY_LABELS[groupBy] : undefined,
          details.length > 1 || compare() === "single" ? DETAIL_LABELS[rowDetails] : undefined,
        ]
          .filter(Boolean)
          .join(" · "),
      })),
    )
  })

  return (
    <div class="flex size-full min-h-0 flex-col overflow-auto bg-v2-background-bg-base text-[12px] leading-4 text-v2-text-text-muted">
      <style>{knobCss(KNOBS, props.args, true)}</style>
      <style>{groupRail(props.args) ? "" : NO_GROUP_RAIL}</style>
      <Toolbar changes={changes()} text={report(props.args)} onRestart={() => setSeed((value) => value + 1)} />
      <Show when={world()} keyed>
        {(seeded) => (
          <div class="flex flex-wrap items-start gap-6 p-6">
            <For each={panes()}>
              {(pane) => (
                <Pane
                  id={pane.id}
                  label={pane.label}
                  frame={frame()}
                  world={seeded}
                  settings={{ ...settings(), groupBy: pane.groupBy, rowDetails: pane.rowDetails }}
                />
              )}
            </For>
          </div>
        )}
      </Show>
    </div>
  )
}

type World = {
  seed: number
  servers: boolean
  drafts: boolean
  pins: boolean
  groups: boolean
  colors: ProjectColors
  worktrees: Worktrees
  subagents: number
}

/** One preview: its own window, as the app would open it, seeded from `world`. */
function Pane(props: { id: string; label: string; frame: Preview; world: World; settings: ListSettings }) {
  const fixtures = withWorktrees(
    withSubagents(
      FIXTURES.filter((fixture) => props.world.servers || !fixture.build),
      props.world.subagents,
    ),
    props.world.worktrees,
  )

  return (
    <PlaygroundWindow
      label={props.label}
      servers={props.world.servers}
      colors={props.world.colors}
      seed={{
        windowID: `navigation-playground-${props.id}`,
        navigation: navigationSettings(props.settings),
        tabs: [SELECTED],
        pins: props.world.pins,
        groups: props.world.groups,
        fixtures,
      }}
    >
      {() => <PaneWindow frame={props.frame} world={props.world} settings={props.settings} />}
    </PlaygroundWindow>
  )
}

const navigationSettings = (settings: ListSettings): NavigationSettings => ({
  ...DEFAULT_NAVIGATION,
  enabled: true,
  seeded: true,
  mode: "sessions",
  ...settings,
})

function PaneWindow(props: { frame: Preview; world: World; settings: ListSettings }) {
  const route = createRouteTabSync()

  const settings = useSettings()

  createEffect(() => settings.navigation.set(navigationSettings(props.settings)))

  return (
    <PinsProvider currentTab={route.currentTab}>
      <PaneSidebar frame={props.frame} world={props.world} currentTab={route.currentTab()} />
    </PinsProvider>
  )
}

/** The shell's sidebar markup (`shell.tsx` and `titlebar.tsx`) around `NavigationSessions`, in Sessions mode. */
function PaneSidebar(props: { frame: Preview; world: World; currentTab: Tab | undefined }) {
  const tabs = useTabs()

  const layout = useLayout()

  const command = useCommand()

  const language = useLanguage()

  const homeLabel = useSidebarHomeLabel()

  const showSettings = useSettingsCommand()

  const groups = createNavigationGroups()
  createNavigationGroupsPrune(groups)

  const navigation = createNavigationWindow()

  const navigate = useNavigate()

  // A draft with text, as one left behind. Opening it moves the route, so the selected session comes back after.
  onMount(() => {
    if (!props.world.drafts) return

    void tabs
      .newDraft({ server: local, directory: LAB_DIRECTORY }, "Plan the navigation migration")
      .then(() => navigate(tabHref(SELECTED)))
  })

  const global = useGlobal()

  onMount(() => void global.serverCtx(local)?.data.session.sync("ses_landing", { children: true }))

  createEffect(() => {
    if (props.frame.branches) navigation.source.inbox.loadBranches(navigation.source.inbox.entries())
  })

  return (
    <SidebarFrame frame={props.frame} after={<NavigationAnnouncer navigation={navigation} />}>
      <div class="flex min-h-0 flex-1 flex-col gap-1">
        <NavigationSessions
          navigation={navigation}
          groups={groups}
          onNewSession={() => void tabs.newDraft({ server: local, directory: LAB_DIRECTORY })}
          actions={
            <>
              <SidebarAction
                action="vertical-tabs-home"
                icon="sessions-stack"
                label={homeLabel()}
                keybind={command.keybindParts("home.toggle")}
                pressed={layout.route().type === "home"}
                onClick={() => tabs.toggleHome({ home: layout.route().type === "home", current: props.currentTab })}
              />
              <SidebarAction
                action="vertical-tabs-automations"
                icon="clock"
                label={language.t("automations.title")}
                keybind={command.keybindParts("automations.open")}
                pressed={layout.route().type === "automations"}
                onClick={() =>
                  tabs.toggleAutomations({
                    automations: layout.route().type === "automations",
                    current: props.currentTab,
                  })
                }
              />
              <SidebarAction
                action="vertical-tabs-settings"
                icon="settings-gear"
                label={language.t("sidebar.settings")}
                keybind={command.keybindParts("settings.open")}
                current={layout.route().type === "settings"}
                onClick={showSettings}
              />
            </>
          }
        />
      </div>
    </SidebarFrame>
  )
}

export default {
  title: "App/Navigation/Sidebar playground",
  id: "app-navigation-sidebar-playground",
  render: (args: LabArgs) => <Workbench args={args} />,
  args: ARGS,
  argTypes: ARG_TYPES,
  parameters: {
    layout: "fullscreen",
    // The app's avatar style for projects without a colour (Letters or Generated), beside the page's controls.
    motion: ["projectAvatar.style"],
    docs: {
      description: {
        component:
          "The production New navigation sidebar over two fixture servers. Every setting, and the sidebar's spacing, type, colour and radius as design tokens, are controls in the inspector. Compare previews side by side, then Copy for agent to hand over what changed.",
      },
    },
  },
}

export const Playground = {}
