import type { SessionInfo } from "@opencode/client/promise"
import { createMemoryHistory, MemoryRouter, Route, useNavigate } from "@solidjs/router"
import { createEffect, createMemo, createSignal, For, onMount, Show, type JSX } from "solid-js"
import { createStore, type SetStoreFunction } from "solid-js/store"
import { useDialog } from "@opencode/ui/context/dialog"
import {
  createLabFetch,
  createMemoryStorage,
  DialogLabRuntime,
  LAB_DIRECTORY,
  LAB_PROJECTS,
  LAB_SERVER,
} from "@/lab/dialog-runtime"
import type { Platform } from "@/runtime/platform/platform"
import { ServerConnection } from "@/runtime/server/registry"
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
import { NavigationLayoutDialog } from "./layout-editor"
import {
  DEFAULT_NAVIGATION,
  DEFAULT_ROW_LAYOUT,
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
import { toggleRowAction } from "./row-actions"
import { laneOf, moveItem, sameLayout, setForm } from "./row-layout"
import { createNavigationGroupsPrune, createNavigationWindow, NavigationAnnouncer, NavigationSessions } from "./sidebar"

/*
 * A workbench for the New navigation sidebar. Each preview is its own app runtime (settings, tabs, pins, groups and
 * servers) rendering the production sidebar: the shell's sidebar markup, its header and actions, and
 * `NavigationSessions` over the real source, Inbox index and view. Only the servers are fixtures, answered by a
 * mocked fetch. Knobs left at their default add no CSS, so an untouched preview is the shipped sidebar.
 * "Copy for agent" writes what changed, with where each value lives.
 */

const STORAGE = "opencode.lab.navigation-playground.v2"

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
    directory: WORKTREE,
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
function playgroundFetch(fixtures: Fixture[]): typeof fetch {
  const fallback = createLabFetch()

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

    if (url.pathname === "/api/vcs") {
      const directory = url.searchParams.get("location[directory]") ?? LAB_DIRECTORY

      return Response.json({
        location: { directory },
        data: { branch: { current: BRANCHES.get(directory) ?? "dev", default: "dev" } },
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
    source: "shell.tsx `vertical-tabs-mount` `pt-[var(--shell-top-inset,8px)]`",
    selectors: ['[data-slot="vertical-tabs-mount"]'],
    declare: (v) => ({ "padding-block-start": v }),
  },
  {
    id: "sidebarStart",
    group: "Sidebar",
    label: "Padding start",
    value: 11,
    max: 32,
    source: "shell.tsx `--sidebar-inset-start: 11px`",
    selectors: ["&"],
    declare: (v) => ({ "--sidebar-inset-start": v }),
  },
  {
    id: "sidebarEnd",
    group: "Sidebar",
    label: "Padding end",
    value: 3,
    max: 32,
    source: "shell.tsx `--sidebar-inset-end: 3px`",
    selectors: ["&"],
    declare: (v) => ({ "--sidebar-inset-end": v }),
  },
  {
    id: "sidebarBottom",
    group: "Sidebar",
    label: "Padding bottom",
    value: 10,
    max: 32,
    source: "shell.tsx `vertical-tabs-mount` `padding-bottom: max(10px, safe area)`",
    selectors: ['[data-slot="vertical-tabs-mount"]'],
    declare: (v) => ({ "padding-bottom": v }),
  },
  {
    id: "headerTop",
    group: "Sidebar",
    label: "Header padding top (web)",
    value: 10,
    max: 32,
    source: "titlebar.tsx `sidebar-header` `pt-2.5` (macOS windows use `h-12 items-center`)",
    selectors: ['[data-slot="sidebar-header"][data-has-action]'],
    declare: (v) => ({ "padding-block-start": v }),
  },
  {
    id: "headerBottom",
    group: "Sidebar",
    label: "Header padding bottom (web)",
    value: 3,
    max: 32,
    source: "titlebar.tsx `sidebar-header` `pb-[3px]`",
    selectors: ['[data-slot="sidebar-header"][data-has-action]'],
    declare: (v) => ({ "padding-block-end": v }),
  },
  {
    id: "actionHeight",
    group: "Top actions",
    label: "Height",
    value: 28,
    min: 20,
    max: 40,
    source: "list.tsx `ListAction` and sidebar-action.tsx `SidebarAction` `h-7`",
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
    source: "list.tsx `ListAction` and sidebar-action.tsx `SidebarAction` `text-[13px]`",
    selectors: ['[data-component="navigation-list"] [data-titlebar-tab-action]'],
    declare: (v) => ({ "font-size": v }),
  },
  {
    id: "actionColor",
    group: "Top actions",
    label: "Color",
    value: "faint",
    options: COLORS,
    source: "list.tsx `ListAction` and sidebar-action.tsx `SidebarAction` `text-v2-text-text-faint`",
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

const HEADERS = { web: "Web or full screen", mac: "macOS window (traffic lights)" } as const

type Header = keyof typeof HEADERS

const HEADER_KEYS: Header[] = ["web", "mac"]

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
  header: Header
  hints: boolean
  branches: boolean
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
  width: 240,
  height: 760,
  header: "web",
  hints: false,
  branches: false,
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

      return `${knob.selectors.map((selector) => (selector === "&" ? SCOPE : `${SCOPE} ${selector}`)).join(",\n")} {\n${body}\n}`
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
  const [saved, setSaved] = createStore<Saved>(load())

  const [seed, setSeed] = createSignal(0)

  const [copied, setCopied] = createSignal(false)

  createEffect(() => localStorage.setItem(STORAGE, JSON.stringify(saved)))

  const changes = () => changedKnobs(saved.knobs).length + changedSettings(saved.settings).length

  const text = createMemo(() => report(saved))

  const copy = async () => {
    await navigator.clipboard.writeText(text())
    setCopied(true)
    setTimeout(() => setCopied(false), 1500)
  }

  // What each preview's runtime is seeded with; changing it starts the previews over.
  const world = createMemo(() => ({
    seed: seed(),
    servers: saved.servers,
    drafts: saved.drafts,
    pins: saved.pins,
    groups: saved.groups,
  }))

  const panes = createMemo(() => {
    const groupBys: GroupBy[] =
      saved.compare === "groupBy" || saved.compare === "grid" ? [...GROUP_BYS] : [saved.settings.groupBy]

    const details: RowDetails[] =
      saved.compare === "details" || saved.compare === "grid" ? [...ROW_DETAILS] : [saved.settings.rowDetails]

    return groupBys.flatMap((groupBy) =>
      details.map((rowDetails) => ({
        id: `${groupBy}-${rowDetails}`,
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
            shipped={240}
            onChange={(value) => setSaved("width", value)}
          />
          <NumberControl
            label="Window height"
            value={saved.height}
            min={240}
            max={1200}
            step={20}
            onChange={(value) => setSaved("height", value)}
          />
          <SelectControl
            label="Header"
            value={saved.header}
            options={HEADER_KEYS}
            labels={HEADERS}
            onChange={(value) => setSaved("header", value)}
          />
          <ToggleControl label="Hold ⌘ (shortcut numbers)" value={saved.hints} onChange={(v) => setSaved("hints", v)} />
        </Group>
        <Group title="Data">
          <ToggleControl label="Two servers" value={saved.servers} onChange={(v) => setSaved("servers", v)} />
          <ToggleControl label="Draft" value={saved.drafts} onChange={(v) => setSaved("drafts", v)} />
          <ToggleControl label="Pinned session" value={saved.pins} onChange={(v) => setSaved("pins", v)} />
          <ToggleControl label="A group you made" value={saved.groups} onChange={(v) => setSaved("groups", v)} />
          <ToggleControl
            label="Branches loaded (after opening a session there)"
            value={saved.branches}
            onChange={(v) => setSaved("branches", v)}
          />
          <button type="button" class={LINK} onClick={() => setSeed((value) => value + 1)}>
            Start the previews over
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
                    saved={saved}
                    world={seeded}
                    settings={{ ...saved.settings, groupBy: pane.groupBy, rowDetails: pane.rowDetails }}
                  />
                )}
              </For>
            </div>
          )}
        </Show>
      </main>
    </div>
  )
}

type World = { seed: number; servers: boolean; drafts: boolean; pins: boolean; groups: boolean }

/** One preview: its own window, as the app would open it, seeded from `world`. */
function Pane(props: { id: string; label: string; saved: Saved; world: World; settings: ListSettings }) {
  const fixtures = FIXTURES.filter((fixture) => props.world.servers || !fixture.build)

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
    fetch: playgroundFetch(fixtures),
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
                <PaneWindow saved={props.saved} world={props.world} settings={props.settings} />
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

function PaneWindow(props: { saved: Saved; world: World; settings: ListSettings }) {
  const route = createRouteTabSync()

  const settings = useSettings()

  createEffect(() => settings.navigation.set(navigationSettings(props.settings)))

  return (
    <PinsProvider currentTab={route.currentTab}>
      <PaneSidebar saved={props.saved} world={props.world} currentTab={route.currentTab()} />
    </PinsProvider>
  )
}

/** The shell's sidebar markup (`shell.tsx` and `titlebar.tsx`) around `NavigationSessions`, in Sessions mode. */
function PaneSidebar(props: { saved: Saved; world: World; currentTab: Tab | undefined }) {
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

  const mac = () => props.saved.header === "mac"

  // A draft with text, as one left behind. Opening it moves the route, so the selected session comes back after.
  onMount(() => {
    if (!props.world.drafts) return

    void tabs
      .newDraft({ server: local, directory: LAB_DIRECTORY }, "Plan the navigation migration")
      .then(() => navigate(tabHref(SELECTED)))
  })

  createEffect(() => {
    if (props.saved.branches) navigation.source.inbox.loadBranches(navigation.source.inbox.entries())
  })

  return (
    <div
      data-slot="navigation-playground-pane"
      data-shortcut-hints={props.saved.hints ? "" : undefined}
      class="relative flex bg-v2-background-bg-deep select-none"
      style={{
        height: `${props.saved.height}px`,
        "--shell-inline-inset": "8px",
        "--sidebar-inset-start": "11px",
        "--sidebar-inset-end": "3px",
      }}
    >
      <aside
        data-slot="vertical-tabs-sidebar"
        data-state="open"
        class="relative z-10 h-full min-h-0 shrink-0"
        style={{ width: `${props.saved.width}px`, "--sidebar-peek-width": `${props.saved.width}px` }}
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
