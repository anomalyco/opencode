import { createMemoryHistory, MemoryRouter, Route } from "@solidjs/router"
import { createEffect, createMemo, For, on } from "solid-js"
import { createStore } from "solid-js/store"
import type { LabArgs } from "@/lab/catalog"
import { DialogLabRuntime, LAB_PROJECTS } from "@/lab/dialog-runtime"
import { useLanguage } from "@/runtime/i18n/language"
import { ServerConnection } from "@/runtime/server/registry"
import { NavigationList } from "./list"
import {
  DATE_SECTIONS,
  DEFAULT_NAVIGATION,
  EMPTY_NAVIGATION_GROUPS,
  navigationKey,
  SHOW_WINDOWS,
  type DateSection,
  type NavigationKey,
  type NavigationSettings,
  type NavSession,
  type NavServer,
  type Status,
} from "./model"
import { BUILD_SERVER, choiceArg, FIXTURES, GROUPS, local, pick, WIDTHS, type Fixture } from "./playground-kit"
import { dateSectioner, localeWeekStart, navigationView } from "./view"

/*
 * Group by Date as it ships: the production `navigationView` with Group by Date and the real `NavigationList`, over the
 * playground fixtures, with a clock to try midnight, Monday and the 1st. Show more and collapse write the same view
 * state the sidebar keeps. The boundary table asks `dateSectioner` where each section starts.
 */

const MINUTE = 60_000

const build = ServerConnection.key(BUILD_SERVER)

const SERVERS: NavServer[] = [
  { key: local, name: "This computer" },
  { key: build, name: "Build server" },
]

const PROJECTS = LAB_PROJECTS.flatMap((project) => [
  { server: local, id: project.id, name: project.name },
  { server: build, id: project.id, name: project.name },
])

/* ------------------------------------------------------------------------------------------------------------------ */
/* Clock and data                                                                                                     */
/* ------------------------------------------------------------------------------------------------------------------ */

const CLOCK_KEYS = ["midweek", "midnight", "monday", "monthStart", "sunday"] as const

type Clock = (typeof CLOCK_KEYS)[number]

// In the browser's time zone, as the sections are: midnight is local midnight.
const CLOCKS: Record<Clock, number> = {
  midweek: new Date(2026, 10, 18, 14, 0).getTime(),
  midnight: new Date(2026, 10, 19, 0, 10).getTime(),
  monday: new Date(2026, 10, 16, 9, 0).getTime(),
  monthStart: new Date(2026, 11, 1, 9, 0).getTime(),
  sunday: new Date(2026, 10, 22, 10, 0).getTime(),
}

const CLOCK_LABELS: Record<Clock, string> = {
  midweek: "Wed 18 Nov, 14:00",
  midnight: "Just after midnight (Thu 19 Nov, 00:10)",
  monday: "Monday morning (Mon 16 Nov, 09:00)",
  monthStart: "1st of the month (Tue 1 Dec, 09:00)",
  sunday: "Sunday (Sun 22 Nov, 10:00)",
}

const SPREAD_TITLES = [
  "Tidy the changelog",
  "Retry flaky upload",
  "Bump dependencies",
  "Copy review",
  "Fix focus ring",
  "Profile the list",
  "Rename settings keys",
  "Check dark mode",
  "Split the PR",
  "Answer the issue",
]

const SPREAD_PROJECTS = ["prj_opencode", "prj_website", "prj_docs", "prj_opencode"]

// 40 more sessions from an hour to about four months old, every ninth archived.
const SPREAD: Fixture[] = Array.from({ length: 40 }, (_, index) => ({
  id: `spread${index}`,
  title: `${SPREAD_TITLES[index % SPREAD_TITLES.length]} ${Math.floor(index / SPREAD_TITLES.length) + 1}`,
  project: SPREAD_PROJECTS[index % SPREAD_PROJECTS.length],
  status: index % 11 === 3 ? "unread" : "idle",
  ago: Math.round(60 * 1.23 ** index),
  build: index % 5 === 0,
  archived: index % 9 === 8,
}))

const HISTORIES = ["fixtures", "busy", "quiet"] as const

type History = (typeof HISTORIES)[number]

const RESTING: Status[] = ["idle", "unread", "failed"]

// Ten days with nothing new: only what runs or waits on you is recent.
const quietFixture = (item: Fixture) =>
  RESTING.includes(item.status) ? { ...item, ago: item.ago + 10 * 24 * 60 } : item

function fixturesFor(history: History) {
  if (history === "busy") return [...FIXTURES, ...SPREAD]

  if (history === "quiet") return [...FIXTURES, ...SPREAD.filter((_, index) => index % 4 === 0)].map(quietFixture)

  return FIXTURES
}

const toSession = (item: Fixture, now: number, statuses: Record<string, Status>): NavSession => {
  const server = item.build ? build : local

  const activity = now - item.ago * MINUTE

  const key = navigationKey(server, `ses_${item.id}`)

  return {
    key,
    id: `ses_${item.id}`,
    server,
    title: item.title,
    projectID: item.project,
    directory: LAB_PROJECTS.find((project) => project.id === item.project)?.worktree ?? "/Users/alex",
    worktree: undefined,
    branch: "dev",
    parentID: item.parent === undefined ? undefined : `ses_${item.parent}`,
    created: activity - 60 * MINUTE,
    activity,
    archived: item.archived ?? false,
    status: statuses[key] ?? item.status,
    requestSince: item.status === "approval" || item.status === "question" ? activity : undefined,
    runSince: item.status === "working" ? activity : undefined,
    muted: item.muted ?? false,
  }
}

const SELECTIONS = { guide: "ses_guide", old: "ses_readme", none: undefined }

type Selection = keyof typeof SELECTIONS

const selectedKey = (selection: Selection) => {
  const id = SELECTIONS[selection]

  return id === undefined ? undefined : navigationKey(local, id)
}

/* ------------------------------------------------------------------------------------------------------------------ */
/* Page                                                                                                               */
/* ------------------------------------------------------------------------------------------------------------------ */

const WEEK_STARTS = ["locale", "0", "1", "6"] as const

const CUSTOM_DAYS = ["3", "14", "60"] as const

/** On/Off knobs hand over "true" or "false". */
const flag = (value: LabArgs[string]) => value === true || value === "true"

const readArgs = (args: LabArgs) => {
  const weekStart = pick(args.weekStart, WEEK_STARTS, "locale")

  return {
    now: CLOCKS[pick(args.now, CLOCK_KEYS, "midweek")],
    weekStart: weekStart === "locale" ? localeWeekStart(navigator.language) : Number(weekStart),
    show: pick(args.show, SHOW_WINDOWS, "week"),
    showDays: Number(pick(args.showDays, CUSTOM_DAYS, "14")),
    history: pick(args.history, HISTORIES, "busy"),
    selected: pick(args.selected, ["guide", "old", "none"] as const, "guide"),
    subagents: flag(args.subagents),
    pins: flag(args.pins),
    groups: flag(args.groups),
    runningAtBottom: flag(args.runningAtBottom),
    archived: flag(args.archived),
    rowDetails: pick(args.rowDetails, ["compact", "detailed"] as const, "compact"),
    width: Number(pick(args.width, WIDTHS, "280")),
  }
}

function GroupByDateLab(props: { args: LabArgs }) {
  const history = createMemoryHistory()

  return (
    <MemoryRouter history={history}>
      <Route
        path="*all"
        component={() => (
          <DialogLabRuntime>
            <Page args={props.args} />
          </DialogLabRuntime>
        )}
      />
    </MemoryRouter>
  )
}

type PreviewState = {
  collapsed: Record<string, boolean>
  expanded: Record<string, number>
  selected: NavigationKey | undefined
  /** Read state changed from a section's Mark all as read or unread. */
  statuses: Record<string, Status>
}

function Page(props: { args: LabArgs }) {
  const knobs = createMemo(() => readArgs(props.args))

  const [state, setState] = createStore<PreviewState>({
    collapsed: {},
    expanded: {},
    selected: undefined,
    statuses: {},
  })

  // A knob change starts the preview over, except collapse choices: they survive a clock change, as at midnight.
  createEffect(on(knobs, (value) => setState({ expanded: {}, statuses: {}, selected: selectedKey(value.selected) })))

  const settings = (): NavigationSettings => ({
    ...DEFAULT_NAVIGATION,
    enabled: true,
    groupBy: "date",
    show: knobs().show,
    showDays: knobs().showDays,
    rowDetails: knobs().rowDetails,
    subagents: knobs().subagents,
    archived: knobs().archived,
    runningAtBottom: knobs().runningAtBottom,
  })

  const view = createMemo(() =>
    navigationView(
      {
        sessions: fixturesFor(knobs().history).map((item) => toSession(item, knobs().now, state.statuses)),
        drafts: [],
        pins: knobs().pins ? [navigationKey(local, "ses_restore")] : [],
        groups: knobs().groups ? GROUPS : EMPTY_NAVIGATION_GROUPS,
        selected: state.selected,
        open: [],
        now: knobs().now,
        weekStart: knobs().weekStart,
        servers: SERVERS,
        projects: PROJECTS,
        view: { collapsed: { ...state.collapsed }, expanded: { ...state.expanded } },
      },
      settings(),
    ),
  )

  const stats = () => {
    const dates = view().sections.filter((section) => section.heading?.type === "date")

    const rows = dates.reduce((sum, section) => sum + section.rows.length, 0)

    const held = dates.reduce((sum, section) => sum + section.more, 0)

    return `${dates.length} date sections · ${rows} rows · ${held} behind Show more`
  }

  return (
    <div data-slot="group-by-date" class="flex flex-wrap items-start gap-8 p-6">
      <div
        data-slot="vertical-tabs-sidebar"
        class="flex min-h-0 shrink-0 flex-col overflow-hidden rounded-[6px] bg-v2-background-bg-deep pt-2 pb-[10px] ps-[11px] pe-[3px]"
        style={{
          width: `${knobs().width}px`,
          height: "760px",
          "--sidebar-inset-start": "11px",
          "--sidebar-inset-end": "3px",
        }}
      >
        <NavigationList
          view={view()}
          settings={settings()}
          now={knobs().now}
          servers={SERVERS}
          groups={knobs().groups ? GROUPS.groups : []}
          onOpen={(key) => setState("selected", key)}
          onToggleSection={(id) => setState("collapsed", id, !state.collapsed[id])}
          onShowMore={(id) => setState("expanded", id, (state.expanded[id] ?? 0) + 1)}
          onMarkSectionRead={(keys, read) => keys.forEach((key) => setState("statuses", key, read ? "idle" : "unread"))}
          onNewSession={() => undefined}
          onPin={() => undefined}
          onAssignGroup={() => undefined}
          onNewGroup={() => undefined}
          onRename={() => undefined}
          onDelete={() => undefined}
          onCloseDraft={() => undefined}
        />
      </div>
      <div class="flex w-[440px] flex-col gap-6">
        <section class="flex flex-col gap-2">
          <h1 class="text-[14px] font-medium leading-5 text-v2-text-text-strong">Group by date</h1>
          <p data-slot="date-stats" class="text-[12px] leading-4 text-v2-text-text-muted">
            {stats()}
          </p>
          <ul class="flex list-disc flex-col gap-1.5 ps-4 text-[12px] leading-4 text-v2-text-text-base">
            <li>
              Sections by last activity, the time the list sorts by, in calendar days from local midnight. The week
              starts where the locale says. Empty sections don't show.
            </li>
            <li>
              Whole sections: every section with a session inside Sessions to show lists in full, or the newest one when
              none has. One Show more, under the last open section, opens the next.
            </li>
            <li>
              Sections past the window list only what must show (the selected session, ones that need you, running
              ones), and drop out when that's nothing.
            </li>
            <li>Today can't collapse: at midnight its sessions would slide into a collapsed Yesterday.</li>
            <li>Pinned and your groups lead; the Running tray and Archived close the list.</li>
          </ul>
        </section>
        <Boundaries now={knobs().now} weekStart={knobs().weekStart} />
      </div>
    </div>
  )
}

const stamp = new Intl.DateTimeFormat(undefined, { weekday: "short", day: "numeric", month: "short", year: "numeric" })

const WEEKDAYS = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"]

/** Where each section starts, found by asking `dateSectioner` about each midnight back from today. */
function Boundaries(props: { now: number; weekStart: number }) {
  const language = useLanguage()

  const starts = createMemo(() => {
    const sectionOf = dateSectioner(props.now, props.weekStart)

    const midnights = Array.from({ length: 62 }, (_, offset) => {
      const date = new Date(props.now)

      date.setHours(0, 0, 0, 0)
      date.setDate(date.getDate() - offset)

      return date.getTime()
    })

    return new Map(
      DATE_SECTIONS.flatMap((section) => {
        const first = midnights.findLast((time) => sectionOf(time) === section)

        return first === undefined ? [] : [[section, first] as const]
      }),
    )
  })

  const from = (section: DateSection) => {
    if (section === "older") return "anything older"

    const start = starts().get(section)

    return start === undefined ? "empty today" : `from ${stamp.format(start)}`
  }

  return (
    <section class="flex flex-col gap-2">
      <h2 class="text-[13px] font-medium leading-5 text-v2-text-text-strong">
        Sections now · week starts {WEEKDAYS[props.weekStart]}
      </h2>
      <table data-slot="date-boundaries" class="w-full text-[12px] leading-4">
        <tbody>
          <For each={DATE_SECTIONS}>
            {(section) => (
              <tr classList={{ "text-v2-text-text-faint": section !== "older" && !starts().has(section) }}>
                <td class="py-0.5 pe-3 text-v2-text-text-base">{language.t(`navigation.section.date.${section}`)}</td>
                <td class="py-0.5 text-v2-text-text-muted">{from(section)}</td>
              </tr>
            )}
          </For>
        </tbody>
      </table>
    </section>
  )
}

/* ------------------------------------------------------------------------------------------------------------------ */
/* Knobs                                                                                                              */
/* ------------------------------------------------------------------------------------------------------------------ */

const ON_OFF = { false: "Off", true: "On" }

const ARG_TYPES = {
  now: choiceArg("Clock", "Now", CLOCK_KEYS, CLOCK_LABELS),
  weekStart: choiceArg(
    "Clock",
    "Week starts on",
    WEEK_STARTS,
    { locale: "Locale", 0: "Sunday", 1: "Monday", 6: "Saturday" },
    "locale",
  ),
  show: choiceArg(
    "Sessions to show",
    "Window",
    SHOW_WINDOWS,
    { day: "Today", week: "Last 7 days", month: "Last 30 days", all: "All", custom: "Custom" },
    "week",
  ),
  showDays: choiceArg("Sessions to show", "Custom days", CUSTOM_DAYS, { 3: "3 days", 14: "14 days", 60: "60 days" }),
  history: choiceArg(
    "Data",
    "History",
    HISTORIES,
    { fixtures: "Playground fixtures", busy: "Plus four busy months", quiet: "Quiet ten days" },
    "busy",
  ),
  selected: choiceArg("Data", "Selected session", ["guide", "old", "none"], {
    guide: "Recent (20 min)",
    old: "Old (8 days)",
    none: "None",
  }),
  subagents: choiceArg("Data", "Subagents", ["false", "true"], ON_OFF),
  pins: choiceArg("Sections", "Pinned", ["false", "true"], ON_OFF),
  groups: choiceArg("Sections", "Your groups", ["false", "true"], ON_OFF),
  runningAtBottom: choiceArg("Sections", "Running at bottom", ["false", "true"], ON_OFF),
  archived: choiceArg("Sections", "Archived", ["false", "true"], ON_OFF),
  rowDetails: choiceArg("Preview", "Row details", ["compact", "detailed"], {
    compact: "Compact",
    detailed: "Detailed",
  }),
  width: choiceArg(
    "Preview",
    "Sidebar width",
    WIDTHS,
    Object.fromEntries(WIDTHS.map((value) => [value, `${value} px`])),
    "280",
  ),
}

const ARGS: LabArgs = {
  now: "midweek",
  weekStart: "locale",
  show: "week",
  showDays: "14",
  history: "busy",
  selected: "guide",
  subagents: "false",
  pins: "true",
  groups: "true",
  runningAtBottom: "false",
  archived: "false",
  rowDetails: "compact",
  width: "280",
}

export default {
  title: "App/Navigation/Group by date",
  id: "app-navigation-group-by-date",
  render: (args: LabArgs) => <GroupByDateLab args={args} />,
  args: ARGS,
  argTypes: ARG_TYPES,
  parameters: {
    layout: "fullscreen",
    docs: {
      description: {
        component:
          "The New navigation sidebar grouped by Date, rendered by the production view and list over the playground fixtures, with a clock for midnight, Monday and the 1st, the week start and Sessions to show.",
      },
    },
  },
}

export const Default = {}

export const JustAfterMidnight = { args: { now: "midnight" } }

export const MondayMorning = { args: { now: "monday" } }

export const MonthStart = { args: { now: "monthStart" } }

export const BusyMonth = { args: { show: "month", runningAtBottom: "true", archived: "true" } }

export const Quiet = { args: { history: "quiet", show: "day" } }

export const SundayWeekStart = { args: { now: "sunday", weekStart: "0" } }

export const ShowAll = { args: { show: "all" } }
