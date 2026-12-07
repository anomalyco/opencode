import type { SessionInfo } from "@opencode/client/promise"
import { createMemoryHistory, MemoryRouter, Route, useNavigate } from "@solidjs/router"
import { createEffect, createMemo, createSignal, For, onMount, Show } from "solid-js"
import {
  createLabFetch,
  createMemoryStorage,
  DialogLabRuntime,
  LAB_DIRECTORY,
  LAB_PROJECTS,
  LAB_SERVER,
} from "@/lab/dialog-runtime"
import type { LabArgs } from "@/lab/catalog"
import type { ProjectAvatarVariant } from "@opencode/ui/project-avatar"
import type { Platform } from "@/runtime/platform/platform"
import { ServerConnection } from "@/runtime/server/registry"
import { useGlobal } from "@/runtime/server/runtime"
import { useSettings } from "@/settings/model"
import { useSettingsCommand } from "@/settings/command"
import { SettingsSurfaceProvider } from "@/settings/surface"
import { useLayout } from "@/shell/state/layout"
import { macTrafficLightsTopClearance, macVerticalTrafficLights, SidebarToggle } from "@/shell/sidebar-toggle"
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
  navigationKey,
  ROW_ACTIONS,
  ROW_DETAILS,
  ROW_ITEMS,
  SHOW_COUNTS,
  type GroupBy,
  type NavigationGroups,
  type NavigationSettings,
  type RowDetails,
  type RowLayout,
  type Status,
} from "./model"
import { laneOf, moveItem, sameLayout, setForm } from "./row-layout"
import { createNavigationGroupsPrune, createNavigationWindow, NavigationAnnouncer, NavigationSessions } from "./sidebar"

/*
 * A workbench for the New navigation sidebar. Each preview is its own app runtime (settings, tabs, pins, groups and
 * servers) rendering the production sidebar: the shell's sidebar markup, its header and actions, and
 * `NavigationSessions` over the real source, Inbox index and view. Only the servers are fixtures, answered by a
 * mocked fetch. Knobs left at their default add no CSS, so an untouched preview is the shipped sidebar.
 * "Copy for agent" writes what changed, with where each value lives.
 */

const SCOPE = '[data-slot="navigation-playground-pane"]'

const started = Date.now()

const minute = 60_000

const local = ServerConnection.key(LAB_SERVER)

const BUILD_SERVER: ServerConnection.Http = {
  type: "http",
  displayName: "Build server",
  http: { url: "http://build.lab:4096" },
}

const WORKTREE = LAB_PROJECTS[0].sandboxes[0]

/** How many subagents "Landing page spacing" has: the two fixtures, then idle ones a few minutes apart. */
const SUBAGENT_COUNTS = ["2", "3", "5", "8"] as const

const SUBAGENT_TITLES = [
  "Check the hero layout",
  "Measure the nav",
  "Review spacing tokens",
  "Audit footer",
  "Update screenshots",
  "Lint styles",
]

function withSubagents(fixtures: Fixture[], count: number): Fixture[] {
  const extra = SUBAGENT_TITLES.slice(0, Math.max(0, count - 2)).map(
    (title, index): Fixture => ({
      id: `landing${index + 1}`,
      title,
      project: "prj_website",
      status: index < 4 ? "working" : "idle",
      ago: 4 + index * 3,
      parent: "landing",
    }),
  )

  return [...fixtures, ...extra]
}

/** Which sessions run in a worktree rather than their project's folder, newest roots first. */
const WORKTREES = {
  none: [],
  one: ["sync"],
  two: ["sync", "landing"],
  some: ["sync", "landing", "guide", "icons", "examples"],
  all: undefined,
} satisfies Record<string, string[] | undefined>

type Worktrees = keyof typeof WORKTREES

const WORKTREE_KEYS: Worktrees[] = ["none", "one", "two", "some", "all"]

const WORKTREE_LABELS = { none: "None", one: "One", two: "Two", some: "Some", all: "All sessions" }

/** A session's worktree folder: the opencode sandbox the Lab's projects list, else one beside the project. */
function worktreeOf(fixture: Fixture) {
  if (fixture.project === "prj_opencode" && fixture.id === "sync") return WORKTREE

  const project = LAB_PROJECTS.find((item) => item.id === fixture.project)?.worktree ?? "/Users/alex/work/scratch"

  return `${project}-${fixture.parent ?? fixture.id}`
}

function withWorktrees(fixtures: Fixture[], worktrees: Worktrees): Fixture[] {
  const chosen: readonly string[] | undefined = WORKTREES[worktrees]

  // A subagent works where its parent does.
  const inWorktree = (fixture: Fixture) => !chosen || chosen.includes(fixture.parent ?? fixture.id)

  return fixtures.map((fixture) => (inWorktree(fixture) ? { ...fixture, directory: worktreeOf(fixture) } : fixture))
}

/** Branches by directory, as `/api/vcs` reports them. */
const BRANCHES = new Map([
  [LAB_DIRECTORY, "dev"],
  [WORKTREE, "sync-worktrees"],
  ["/Users/alex/work/website", "landing-spacing"],
  ["/Users/alex/work/docs", "main"],
])

type Fixture = {
  id: string
  title: string
  project: string | undefined
  status: Status
  /** Minutes since the last activity. */
  ago: number
  build?: boolean
  parent?: string
  archived?: boolean
  muted?: boolean
  directory?: string
}

const FIXTURES: Fixture[] = [
  { id: "restore", title: "Restore workspace tabs", project: "prj_opencode", status: "idle", ago: 5 },
  { id: "approval", title: "Fix the flaky sidebar e2e test", project: "prj_opencode", status: "approval", ago: 2 },
  { id: "landing", title: "Landing page spacing", project: "prj_website", status: "working", ago: 1 },
  { id: "explore", title: "Explore sidebar CSS", project: "prj_website", status: "working", ago: 1, parent: "landing" },
  { id: "tests", title: "Run the unit tests", project: "prj_website", status: "approval", ago: 3, parent: "landing" },
  {
    id: "sync",
    title: "Investigate synchronization across distributed sessions and remote worktrees",
    project: "prj_opencode",
    status: "question",
    ago: 8,
    build: true,
  },
  { id: "guide", title: "Review the keyboard navigation guide", project: "prj_docs", status: "unread", ago: 20 },
  { id: "redirects", title: "Audit redirects", project: "prj_website", status: "failed", ago: 180 },
  { id: "release", title: "Draft the 1.4 release notes", project: "prj_docs", status: "idle", ago: 240, build: true },
  { id: "search", title: "Search index refresh", project: "prj_docs", status: "unread", ago: 1500, muted: true },
  { id: "icons", title: "Project icons", project: "prj_opencode", status: "idle", ago: 2900 },
  { id: "examples", title: "Update examples", project: "prj_docs", status: "idle", ago: 4400, build: true },
  { id: "footer", title: "Footer links", project: "prj_website", status: "idle", ago: 6000 },
  { id: "theme", title: "Dark theme contrast", project: "prj_website", status: "idle", ago: 8000 },
  { id: "perf", title: "Profile startup", project: "prj_opencode", status: "idle", ago: 9000, build: true },
  { id: "readme", title: "Tidy the README", project: "prj_docs", status: "idle", ago: 12_000 },
  {
    id: "migrate",
    title: "Migrate the settings store",
    project: "prj_opencode",
    status: "idle",
    ago: 20_000,
    archived: true,
  },
  { id: "logo", title: "Logo variants", project: "prj_website", status: "idle", ago: 30_000, archived: true },
]

/** The session each preview opens on. */
const SELECTED: Tab = { type: "session", server: local, sessionId: "ses_guide" }

const RUNNING: Status[] = ["working", "approval", "question"]

function sessionInfo(fixture: Fixture): SessionInfo {
  const at = started - fixture.ago * minute

  const running = RUNNING.includes(fixture.status)

  return {
    id: `ses_${fixture.id}`,
    title: fixture.title,
    projectID: fixture.project ?? "global",
    parentID: fixture.parent && `ses_${fixture.parent}`,
    location: {
      directory:
        fixture.directory ?? LAB_PROJECTS.find((project) => project.id === fixture.project)?.worktree ?? "/Users/alex",
    },
    outcome: fixture.status === "failed" ? "failed" : undefined,
    time: {
      created: at - 60 * minute,
      updated: at,
      busy: running ? at : undefined,
      idle: running ? undefined : at,
      viewed: fixture.status === "idle" ? at : undefined,
      archived: fixture.archived ? at : undefined,
    },
    cost: 0,
    tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
  }
}

/** The two servers' sessions, requests and branches, over the Lab's other fixtures. */
/** The colour a project's owner can pick in its settings (`icon.color`), per fixture project. Without one, it is gray. */
const PROJECT_COLORS = {
  none: {},
  distinct: { prj_opencode: "blue", prj_docs: "green", prj_website: "orange" },
  warm: { prj_opencode: "orange", prj_docs: "red", prj_website: "yellow" },
  cool: { prj_opencode: "cyan", prj_docs: "purple", prj_website: "blue" },
  same: { prj_opencode: "purple", prj_docs: "purple", prj_website: "purple" },
} satisfies Record<string, Partial<Record<(typeof LAB_PROJECTS)[number]["id"], ProjectAvatarVariant>>>

type ProjectColors = keyof typeof PROJECT_COLORS

const PROJECT_COLOR_KEYS: ProjectColors[] = ["none", "distinct", "warm", "cool", "same"]

const PROJECT_COLOR_LABELS = {
  none: "No colour",
  distinct: "Blue, green, orange",
  warm: "Warm",
  cool: "Cool",
  same: "All the same",
}

function playgroundFetch(fixtures: Fixture[], colors: ProjectColors): typeof fetch {
  const fallback = createLabFetch()

  const palette: Partial<Record<string, ProjectAvatarVariant>> = PROJECT_COLORS[colors]

  const projects = LAB_PROJECTS.map((project) => {
    const color = palette[project.id]

    return color ? { ...project, icon: { color } } : project
  })

  const records = fixtures.map((fixture) => ({ fixture, info: sessionInfo(fixture) }))

  const encoder = new TextEncoder()

  // Each server's open event streams, which hear what its sessions' writes would broadcast.
  const streams = new Map<boolean, Set<ReadableStreamDefaultController<Uint8Array>>>([
    [false, new Set()],
    [true, new Set()],
  ])

  let sequence = 0

  const emit = (onBuild: boolean, type: string, info: SessionInfo, data: { title?: string } = {}) => {
    sequence += 1

    const event = {
      id: `evt_playground_${sequence}`,
      created: Date.now(),
      type,
      durable: { aggregateID: info.id, seq: sequence, version: 1 },
      location: info.location,
      data: { sessionID: info.id, ...data },
    }

    streams
      .get(onBuild)
      ?.forEach((controller) => controller.enqueue(encoder.encode(`data: ${JSON.stringify(event)}\n\n`)))
  }

  const handler = async (input: RequestInfo | URL, init?: RequestInit) => {
    const request = new Request(input, init)

    const url = new URL(request.url)

    const onBuild = url.origin === new URL(BUILD_SERVER.http.url).origin

    const mine = records.filter((record) => !!record.fixture.build === onBuild)

    if (url.pathname === "/api/event") {
      const open = streams.get(onBuild)

      const stream = new ReadableStream<Uint8Array>({
        start(controller) {
          open?.add(controller)
          controller.enqueue(
            encoder.encode(
              `data: ${JSON.stringify({ id: "evt_playground_0", type: "server.connected", data: {} })}\n\n`,
            ),
          )
          request.signal.addEventListener(
            "abort",
            () => {
              open?.delete(controller)
              controller.error(request.signal.reason)
            },
            { once: true },
          )
        },
      })

      return new Response(stream, { headers: { "cache-control": "no-cache", "content-type": "text/event-stream" } })
    }

    if (url.pathname === "/api/session") {
      const parent = url.searchParams.get("parentID")

      const archived = url.searchParams.get("archived") === "true"

      const data = mine.flatMap((record) => {
        const info = record.info

        if (parent && parent !== "null") return info.parentID === parent ? [info] : []

        return !info.parentID && (info.time.archived !== undefined) === archived ? [info] : []
      })

      return Response.json({ data, cursor: {} })
    }

    if (url.pathname === "/api/session/active")
      return Response.json({
        data: Object.fromEntries(
          mine.flatMap((record) =>
            RUNNING.includes(record.fixture.status) ? [[record.info.id, { type: "running" }]] : [],
          ),
        ),
      })

    if (url.pathname === "/api/project") return Response.json(projects)

    if (url.pathname === "/api/vcs") {
      const directory = url.searchParams.get("location[directory]") ?? LAB_DIRECTORY

      return Response.json({
        location: { directory },
        data: {
          branch: { current: BRANCHES.get(directory) ?? directory.match(/-([a-z]+)$/)?.[1] ?? "dev", default: "dev" },
        },
      })
    }

    const match = /^\/api\/session\/(ses_[^/]+)(?:\/(\w+))?$/.exec(url.pathname)

    if (!match) return fallback(input, init)

    const record = mine.find((item) => item.info.id === match[1])

    if (!record) return new Response(null, { status: 404 })

    if (match[2] === "permission")
      return Response.json({
        data:
          record.fixture.status === "approval"
            ? [
                {
                  id: `per_${record.fixture.id}`,
                  sessionID: record.info.id,
                  action: "bash",
                  resources: ["rm -rf dist"],
                },
              ]
            : [],
      })

    if (match[2] === "form")
      return Response.json({
        data:
          record.fixture.status === "question"
            ? [
                {
                  id: `frm_${record.fixture.id}`,
                  sessionID: record.info.id,
                  title: "Which port should the dev server use?",
                  metadata: { kind: "question" },
                  fields: [{ key: "port", type: "string" }],
                },
              ]
            : [],
      })

    if (match[2] === "message") return Response.json({ data: [], cursor: {} })

    if (match[2] === "view") record.info.time.viewed = record.info.time.idle

    if (request.method === "DELETE") {
      records.splice(records.indexOf(record), 1)
      emit(onBuild, "session.deleted", record.info)

      return new Response(null, { status: 204 })
    }

    if (request.method === "PATCH") {
      const body: { title?: string; archived?: boolean } = await request.json()

      if (body.title !== undefined) {
        record.info.title = body.title
        emit(onBuild, "session.renamed", record.info, { title: body.title })
      }

      if (body.archived !== undefined) {
        record.info.time.archived = body.archived ? Date.now() : undefined
        emit(onBuild, body.archived ? "session.archived" : "session.unarchived", record.info)
      }

      return new Response(null, { status: 204 })
    }

    if (request.method !== "GET") return new Response(null, { status: 204 })

    return Response.json({ data: match[2] ? [] : record.info })
  }

  return Object.assign(handler, { preconnect: fallback.preconnect })
}

/** Tailwind's spacing steps (`--spacing` is 4px): `p-2` is step 2, 8px. */
const SPACE_STEPS = ["0", "0.5", "1", "1.5", "2", "2.5", "3", "3.5", "4", "5", "6", "7", "8", "9", "10", "12"] as const

const FONT_SIZES = new Map([
  ["sm", { token: "--font-size-small", px: 13 }],
  ["base", { token: "--font-size-base", px: 14 }],
  ["lg", { token: "--font-size-large", px: 16 }],
  ["xl", { token: "--font-size-x-large", px: 20 }],
])

const WEIGHTS = new Map([
  ["regular", "--font-weight-regular"],
  ["medium", "--font-weight-medium"],
])

const COLORS = ["base", "muted", "faint", "accent"] as const

const RADII = new Map([
  ["xs", 2],
  ["sm", 4],
  ["md", 6],
  ["lg", 8],
  ["xl", 10],
])

type Scale = "space" | "font" | "weight" | "color" | "radius"

/** A token on its scale, or a px value the code uses outside the scale (`text-[13px]`, `gap-[3px]`). */
function tokenOptions(scale: Scale, ships: string) {
  const tokens = (() => {
    if (scale === "space") return [...SPACE_STEPS]

    if (scale === "font") return [...FONT_SIZES.keys()]

    if (scale === "weight") return [...WEIGHTS.keys()]

    if (scale === "color") return [...COLORS]

    return [...RADII.keys()]
  })()

  return tokens.includes(ships) ? tokens : [ships, ...tokens]
}

function tokenLabel(scale: Scale, option: string) {
  if (option.endsWith("px")) return `${option} · custom`

  if (scale === "space") return `${option} · ${Number(option) * 4}px`

  if (scale === "font") return `${option} · ${FONT_SIZES.get(option)?.px}px`

  if (scale === "radius") return `${option} · ${RADII.get(option)}px`

  return option
}

function tokenCss(scale: Scale, option: string) {
  if (option.endsWith("px")) return option

  if (scale === "space") return option === "0" ? "0px" : `calc(var(--spacing) * ${option})`

  if (scale === "font") return `var(${FONT_SIZES.get(option)?.token})`

  if (scale === "weight") return `var(${WEIGHTS.get(option)})`

  if (scale === "color") return `var(--v2-text-text-${option})`

  return `var(--radius-${option})`
}

/** How the token reads in code, for the agent. */
function tokenCode(scale: Scale, option: string) {
  if (option.endsWith("px")) return `${option} (arbitrary)`

  if (scale === "space") return `spacing ${option} (${Number(option) * 4}px, Tailwind step ${option})`

  if (scale === "font") return `${FONT_SIZES.get(option)?.token} (\`text-${option}\`)`

  if (scale === "weight") return `${WEIGHTS.get(option)} (\`font-${option}\`)`

  if (scale === "color") return `--v2-text-text-${option} (\`text-v2-text-text-${option}\`)`

  return `--radius-${option} (\`rounded-${option}\`)`
}

type Knob = {
  id: string
  group: string
  label: string
  scale: Scale
  /** The value that ships: a token, or a px value outside the scale. */
  ships: string
  /**
   * Where the shipped value lives, for whoever applies the change: file names, then each name or class in backticks as
   * it appears in one of them, which `navigation-playground.test.ts` checks.
   */
  source: string
  /** `&` is the preview itself. */
  selectors: string[]
  declare: (value: string) => Record<string, string>
}

const TITLE = ['[data-slot="navigation-row"] [data-slot="tab-link"]', '[data-slot="navigation-row-title"]']

const HEADING = ['[data-slot="navigation-section-header"] > :is(button, div[id])']

const META = ['[data-slot="navigation-row-line"] ~ [data-slot="navigation-row-line"]']

const ACTION = ['[data-component="navigation-list"] [data-titlebar-tab-action]']

export const KNOBS: Knob[] = [
  {
    id: "sidebarTop",
    group: "Sidebar",
    label: "Padding top",
    scale: "space",
    ships: "2",
    source: "shell.tsx `vertical-tabs-mount` `pt-[var(--shell-top-inset,8px)]`",
    selectors: ['[data-slot="vertical-tabs-mount"]'],
    declare: (v) => ({ "padding-block-start": v }),
  },
  {
    id: "sidebarStart",
    group: "Sidebar",
    label: "Padding start",
    scale: "space",
    ships: "11px",
    source: 'shell.tsx `"--sidebar-inset-start": "11px"`',
    selectors: ["&"],
    declare: (v) => ({ "--sidebar-inset-start": v }),
  },
  {
    id: "sidebarEnd",
    group: "Sidebar",
    label: "Padding end",
    scale: "space",
    ships: "3px",
    source: 'shell.tsx `"--sidebar-inset-end": "3px"`',
    selectors: ["&"],
    declare: (v) => ({ "--sidebar-inset-end": v }),
  },
  {
    id: "sidebarBottom",
    group: "Sidebar",
    label: "Padding bottom",
    scale: "space",
    ships: "2.5",
    source: 'shell.tsx `vertical-tabs-mount` `"padding-bottom": "max(10px,`',
    selectors: ['[data-slot="vertical-tabs-mount"]'],
    declare: (v) => ({ "padding-bottom": v }),
  },
  {
    id: "headerTop",
    group: "Sidebar",
    label: "Header padding top",
    scale: "space",
    ships: "2.5",
    source: "titlebar.tsx `sidebar-header` `pt-2.5` (web; macOS windows use `h-12 items-center`)",
    selectors: ['[data-slot="sidebar-header"][data-has-action]'],
    declare: (v) => ({ "padding-block-start": v }),
  },
  {
    id: "headerBottom",
    group: "Sidebar",
    label: "Header padding bottom",
    scale: "space",
    ships: "3px",
    source: "titlebar.tsx `sidebar-header` `pb-[3px]`",
    selectors: ['[data-slot="sidebar-header"][data-has-action]'],
    declare: (v) => ({ "padding-block-end": v }),
  },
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

const COMPARES = {
  single: "One",
  details: "Row details",
  groupBy: "Group by",
  grid: "Both",
} as const

type Compare = keyof typeof COMPARES

const COMPARE_KEYS: Compare[] = ["single", "details", "groupBy", "grid"]

const HEADERS = { web: "Web", mac: "macOS window" } as const

type Header = keyof typeof HEADERS

const HEADER_KEYS: Header[] = ["web", "mac"]

const WIDTHS = ["200", "240", "280", "320", "360"] as const

const HEIGHTS = ["560", "680", "760", "900"] as const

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

/** What a preview shows around the sidebar. */
type Frame = { width: number; height: number; header: Header; hints: boolean; branches: boolean }

const shipsLabel = (labels: Record<string, string>, ships: string) =>
  Object.fromEntries(Object.entries(labels).map(([key, label]) => [key, key === ships ? `${label} (ships)` : label]))

type ArgExtra = {
  options?: readonly string[]
  control?: { type: "select"; labels: Record<string, string> }
  description?: string
}

const arg = (category: string, name: string, extra: ArgExtra = {}) => ({ name, table: { category }, ...extra })

const choiceArg = <T extends string>(
  category: string,
  name: string,
  options: readonly T[],
  labels: Record<string, string>,
  ships?: T,
) => arg(category, name, { options, control: { type: "select", labels: ships ? shipsLabel(labels, ships) : labels } })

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

const ARG_TYPES = {
  compare: choiceArg("Previews", "Compare", COMPARE_KEYS, COMPARES),
  width: choiceArg(
    "Previews",
    "Sidebar width",
    WIDTHS,
    Object.fromEntries(WIDTHS.map((width) => [width, `${width}px`])),
    "240",
  ),
  height: choiceArg("Previews", "Window height", HEIGHTS, Object.fromEntries(HEIGHTS.map((h) => [h, `${h}px`]))),
  header: choiceArg("Previews", "Header", HEADER_KEYS, HEADERS),
  hints: arg("Previews", "Hold ⌘ (shortcut numbers)"),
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
  ...Object.fromEntries(
    KNOBS.map((knob) => {
      const options = tokenOptions(knob.scale, knob.ships)

      return [
        `style.${knob.id}`,
        choiceArg(
          knob.group,
          knob.label,
          options,
          Object.fromEntries(options.map((option) => [option, tokenLabel(knob.scale, option)])),
          knob.ships,
        ),
      ]
    }),
  ),
}

const ARGS: LabArgs = {
  compare: "details",
  width: "240",
  height: "760",
  header: "web",
  hints: false,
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
  ...Object.fromEntries(KNOBS.map((knob) => [`style.${knob.id}`, knob.ships])),
}

/** An arg as one of its options, or the fallback when the Lab hands over something else. */
function pick<T extends string>(value: LabArgs[string], options: readonly T[], fallback: T): T {
  return options.find((option) => option === value) ?? fallback
}

const flag = (value: LabArgs[string]) => value === true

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

const styleValue = (args: LabArgs, knob: Knob) => {
  return pick(args[`style.${knob.id}`], tokenOptions(knob.scale, knob.ships), knob.ships)
}

const changedKnobs = (args: LabArgs) => KNOBS.filter((knob) => styleValue(args, knob) !== knob.ships)

function knobCss(args: LabArgs, important: boolean) {
  return changedKnobs(args)
    .map((knob) => {
      const body = Object.entries(knob.declare(tokenCss(knob.scale, styleValue(args, knob))))
        .map(([property, value]) => `  ${property}: ${value}${important ? " !important" : ""};`)
        .join("\n")

      return `${knob.selectors.map((selector) => (selector === "&" ? SCOPE : `${SCOPE} ${selector}`)).join(",\n")} {\n${body}\n}`
    })
    .join("\n\n")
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
    `- \`rowLayout\`: line1 [${settings.rowLayout.line1.join(", ")}], line2 [${settings.rowLayout.line2.join(", ")}], forms branch ${settings.rowLayout.forms.branch}, server ${settings.rowLayout.forms.server}`,
  ]
}

function report(args: LabArgs) {
  const knobs = changedKnobs(args)

  const settings = changedSettings(readSettings(args))

  if (knobs.length === 0 && settings.length === 0) return ""

  return [
    "New navigation sidebar changes from the Lab playground (App/Navigation/Sidebar playground).",
    knobs.length > 0 &&
      [
        "Spacing and type (shipped → new). Use the token named on the right, not a px value:",
        ...knobs.map(
          (knob) =>
            `- ${knob.group} / ${knob.label}: ${tokenCode(knob.scale, knob.ships)} → ${tokenCode(knob.scale, styleValue(args, knob))}. In ${knob.source}`,
        ),
        "",
        "The playground applied them with this CSS; put each value in the source above rather than adding the CSS:",
        "```css",
        knobCss(args, false),
        "```",
      ].join("\n"),
    settings.length > 0 &&
      ["Settings used, compared with `DEFAULT_NAVIGATION` / `DEFAULT_CUSTOM_LAYOUT` in model.ts:", ...settings].join(
        "\n",
      ),
  ]
    .filter(Boolean)
    .join("\n\n")
}

function Workbench(props: { args: LabArgs }) {
  const [seed, setSeed] = createSignal(0)

  const [copied, setCopied] = createSignal(false)

  const settings = createMemo(() => readSettings(props.args))

  const changes = () => changedKnobs(props.args).length + changedSettings(settings()).length

  const text = createMemo(() => report(props.args))

  const copy = async () => {
    await navigator.clipboard.writeText(text())
    setCopied(true)
    setTimeout(() => setCopied(false), 1500)
  }

  const compare = () => pick(props.args.compare, COMPARE_KEYS, "details")

  const frame = createMemo(
    (): Frame => ({
      width: Number(pick(props.args.width, WIDTHS, "240")),
      height: Number(pick(props.args.height, HEIGHTS, "760")),
      header: pick(props.args.header, HEADER_KEYS, "web"),
      hints: flag(props.args.hints),
      branches: flag(props.args.branches),
    }),
  )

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
      <style>{knobCss(props.args, true)}</style>
      <div class="sticky top-0 z-20 flex shrink-0 flex-wrap items-center gap-3 border-b border-v2-border-border-muted bg-v2-background-bg-base px-6 py-3">
        <span class="whitespace-nowrap text-[13px] font-medium text-v2-text-text-base">
          {changes() === 0 ? "No changes from what ships" : `${changes()} changed from what ships`}
        </span>
        <button type="button" class={BUTTON} disabled={changes() === 0} onClick={() => void copy()}>
          {copied() ? "Copied" : "Copy for agent"}
        </button>
        <button type="button" class={BUTTON} onClick={() => setSeed((value) => value + 1)}>
          Start the previews over
        </button>
      </div>
      <Show when={text()}>
        <details class="shrink-0 border-b border-v2-border-border-muted px-6 py-3">
          <summary class="cursor-pointer text-v2-text-text-base">What Copy for agent writes</summary>
          <pre class="mt-2 overflow-x-auto whitespace-pre-wrap font-mono text-[11px] leading-4 text-v2-text-text-muted">
            {text()}
          </pre>
        </details>
      </Show>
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

const BUTTON =
  "h-7 shrink-0 whitespace-nowrap rounded-[6px] border border-v2-border-border-base px-2.5 text-[12px] text-v2-text-text-base hover:bg-v2-overlay-simple-overlay-hover disabled:opacity-40"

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
function Pane(props: { id: string; label: string; frame: Frame; world: World; settings: ListSettings }) {
  const fixtures = withWorktrees(
    withSubagents(
      FIXTURES.filter((fixture) => props.world.servers || !fixture.build),
      props.world.subagents,
    ),
    props.world.worktrees,
  )

  const key = (id: string) => navigationKey(local, `ses_${id}`)

  const windowID = `navigation-playground-${props.id}`

  const storage = createMemoryStorage()

  const groups: NavigationGroups = {
    groups: [{ id: "launch", name: "Checkout launch", color: "blue" }],
    membership: { [key("approval")]: "launch", [key("landing")]: "launch" },
    order: [],
  }

  storage().setItem("settings.v3", JSON.stringify({ navigation: navigationSettings(props.settings) }))
  storage(`opencode.window.${windowID}.dat`).setItem("tabs", JSON.stringify([SELECTED]))
  storage("opencode.global.dat").setItem(
    "navigation.pins",
    JSON.stringify({
      items: props.world.pins ? [{ type: "session", server: local, sessionId: "ses_restore" }] : [],
      collapsed: {},
    }),
  )
  storage("opencode.global.dat").setItem(
    "navigation.groups",
    JSON.stringify(props.world.groups ? groups : { groups: [], membership: {}, order: [] }),
  )
  storage("opencode.global.dat").setItem(
    "session.preferences",
    JSON.stringify({
      hidden: [],
      muted: fixtures.flatMap((fixture) => (fixture.muted ? [key(fixture.id)] : [])),
      hiddenUntilReply: {},
    }),
  )

  const platform: Platform = {
    platform: "desktop",
    windowID,
    openDirectoryPickerDialog: async () => null,
    openExternal() {},
    notify: async () => {},
    restart: async () => {},
    storage,
    fetch: playgroundFetch(fixtures, props.world.colors),
  }

  const history = createMemoryHistory()

  history.set({ value: tabHref(SELECTED), replace: true, scroll: false })

  return (
    <section class="flex shrink-0 flex-col gap-2">
      <span class="text-[12px] font-medium text-v2-text-text-base">{props.label}</span>
      <MemoryRouter history={history}>
        <Route
          path="*all"
          component={() => (
            <DialogLabRuntime
              platform={platform}
              servers={props.world.servers ? [LAB_SERVER, BUILD_SERVER] : [LAB_SERVER]}
            >
              <SettingsSurfaceProvider>
                <PaneWindow frame={props.frame} world={props.world} settings={props.settings} />
              </SettingsSurfaceProvider>
            </DialogLabRuntime>
          )}
        />
      </MemoryRouter>
    </section>
  )
}

const navigationSettings = (settings: ListSettings): NavigationSettings => ({
  ...DEFAULT_NAVIGATION,
  enabled: true,
  seeded: true,
  mode: "sessions",
  ...settings,
})

function PaneWindow(props: { frame: Frame; world: World; settings: ListSettings }) {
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
function PaneSidebar(props: { frame: Frame; world: World; currentTab: Tab | undefined }) {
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

  const mac = () => props.frame.header === "mac"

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
    <div
      data-slot="navigation-playground-pane"
      data-shortcut-hints={props.frame.hints ? "" : undefined}
      class="relative flex bg-v2-background-bg-deep select-none"
      style={{
        height: `${props.frame.height}px`,
        "--shell-inline-inset": "8px",
        "--sidebar-inset-start": "11px",
        "--sidebar-inset-end": "3px",
      }}
    >
      <aside
        data-slot="vertical-tabs-sidebar"
        data-state="open"
        class="relative z-10 h-full min-h-0 shrink-0"
        style={{ width: `${props.frame.width}px`, "--sidebar-peek-width": `${props.frame.width}px` }}
      >
        <div
          data-slot="vertical-tabs-panel"
          class="absolute inset-0 overflow-clip [contain:layout_style_paint] [overflow-clip-margin:var(--sidebar-divider-bleed,0px)]"
        >
          <div
            data-slot="vertical-tabs-mount"
            class="absolute inset-y-0 end-0 contain-strict [overflow-clip-margin:var(--sidebar-divider-bleed,0px)] flex min-h-0 flex-col bg-v2-background-bg-deep ps-[var(--sidebar-inset-start)] pe-[var(--sidebar-inset-end)] pb-[var(--shell-bottom-inset,8px)] pt-[var(--shell-top-inset,8px)]"
            style={{
              width: "var(--sidebar-peek-width)",
              "padding-bottom": "max(10px, var(--safe-area-inset-bottom, env(safe-area-inset-bottom, 0px)))",
            }}
          >
            <div class="flex size-full min-h-0 flex-col">
              <div
                data-slot="sidebar-header"
                data-has-action={mac() ? undefined : ""}
                class="flex w-full shrink-0 gap-2"
                classList={{ "items-start pt-2.5 pb-[3px]": !mac(), "mb-0.5 h-12 items-center": mac() }}
                style={{ "min-height": mac() ? `${macTrafficLightsTopClearance}px` : undefined }}
              >
                <Show when={mac()}>
                  <div
                    class="shrink-0"
                    style={{ width: `calc(${macVerticalTrafficLights(1).width}px - var(--sidebar-inset-start))` }}
                    aria-hidden="true"
                  />
                </Show>
                <div class="flex-1" />
                <SidebarToggle handoff="out" />
              </div>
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
                        onClick={() =>
                          tabs.toggleHome({ home: layout.route().type === "home", current: props.currentTab })
                        }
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
            </div>
          </div>
        </div>
      </aside>
      <NavigationAnnouncer navigation={navigation} />
    </div>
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
