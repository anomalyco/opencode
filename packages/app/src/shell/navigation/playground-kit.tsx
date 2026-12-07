import type { SessionInfo } from "@opencode/client/promise"
import { createMemoryHistory, MemoryRouter, Route } from "@solidjs/router"
import { createSignal, Show, type JSX } from "solid-js"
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
import { SettingsSurfaceProvider } from "@/settings/surface"
import { macTrafficLightsTopClearance, macVerticalTrafficLights, SidebarToggle } from "@/shell/sidebar-toggle"
import { tabHref, type Tab } from "@/shell/tabs/tabs"
import { DEFAULT_NAVIGATION, navigationKey, type NavigationGroups, type NavigationSettings, type Status } from "./model"

/*
 * What the New navigation playgrounds share: two fixture servers behind a mocked fetch, the token scales and knobs,
 * the Lab controls built from them, and the shell's sidebar markup (`shell.tsx` and `titlebar.tsx`) that each preview
 * renders its sidebar in. Knobs left at their default add no CSS, so an untouched preview is the shipped sidebar.
 */

export const SCOPE = '[data-slot="navigation-playground-pane"]'

const started = Date.now()

const minute = 60_000

export const local = ServerConnection.key(LAB_SERVER)

export const BUILD_SERVER: ServerConnection.Http = {
  type: "http",
  displayName: "Build server",
  http: { url: "http://build.lab:4096" },
}

const WORKTREE = LAB_PROJECTS[0].sandboxes[0]

/** How many subagents "Landing page spacing" has: the two fixtures, then idle ones a few minutes apart. */
export const SUBAGENT_COUNTS = ["2", "3", "5", "8"] as const

const SUBAGENT_TITLES = [
  "Check the hero layout",
  "Measure the nav",
  "Review spacing tokens",
  "Audit footer",
  "Update screenshots",
  "Lint styles",
]

export function withSubagents(fixtures: Fixture[], count: number): Fixture[] {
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

export type Worktrees = keyof typeof WORKTREES

export const WORKTREE_KEYS: Worktrees[] = ["none", "one", "two", "some", "all"]

export const WORKTREE_LABELS = { none: "None", one: "One", two: "Two", some: "Some", all: "All sessions" }

/** A session's worktree folder: the opencode sandbox the Lab's projects list, else one beside the project. */
function worktreeOf(fixture: Fixture) {
  if (fixture.project === "prj_opencode" && fixture.id === "sync") return WORKTREE

  const project = LAB_PROJECTS.find((item) => item.id === fixture.project)?.worktree ?? "/Users/alex/work/scratch"

  return `${project}-${fixture.parent ?? fixture.id}`
}

export function withWorktrees(fixtures: Fixture[], worktrees: Worktrees): Fixture[] {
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

export type Fixture = {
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

export const FIXTURES: Fixture[] = [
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
export const SELECTED: Tab = { type: "session", server: local, sessionId: "ses_guide" }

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

export type ProjectColors = keyof typeof PROJECT_COLORS

export const PROJECT_COLOR_KEYS: ProjectColors[] = ["none", "distinct", "warm", "cool", "same"]

export const PROJECT_COLOR_LABELS = {
  none: "No colour",
  distinct: "Blue, green, orange",
  warm: "Warm",
  cool: "Cool",
  same: "All the same",
}

export function playgroundFetch(fixtures: Fixture[], colors: ProjectColors): typeof fetch {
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

export type Scale = "space" | "font" | "weight" | "color" | "radius"

/** A token on its scale, or a px value the code uses outside the scale (`text-[13px]`, `gap-[3px]`). */
export function tokenOptions(scale: Scale, ships: string) {
  const tokens = (() => {
    if (scale === "space") return [...SPACE_STEPS]

    if (scale === "font") return [...FONT_SIZES.keys()]

    if (scale === "weight") return [...WEIGHTS.keys()]

    if (scale === "color") return [...COLORS]

    return [...RADII.keys()]
  })()

  return tokens.includes(ships) ? tokens : [ships, ...tokens]
}

export function tokenLabel(scale: Scale, option: string) {
  if (option.endsWith("px")) return `${option} · custom`

  if (scale === "space") return `${option} · ${Number(option) * 4}px`

  if (scale === "font") return `${option} · ${FONT_SIZES.get(option)?.px}px`

  if (scale === "radius") return `${option} · ${RADII.get(option)}px`

  return option
}

export function tokenCss(scale: Scale, option: string) {
  if (option.endsWith("px")) return option

  if (scale === "space") return option === "0" ? "0px" : `calc(var(--spacing) * ${option})`

  if (scale === "font") return `var(${FONT_SIZES.get(option)?.token})`

  if (scale === "weight") return `var(${WEIGHTS.get(option)})`

  if (scale === "color") return `var(--v2-text-text-${option})`

  return `var(--radius-${option})`
}

/** How the token reads in code, for the agent. */
export function tokenCode(scale: Scale, option: string) {
  if (option.endsWith("px")) return `${option} (arbitrary)`

  if (scale === "space") return `spacing ${option} (${Number(option) * 4}px, Tailwind step ${option})`

  if (scale === "font") return `${FONT_SIZES.get(option)?.token} (\`text-${option}\`)`

  if (scale === "weight") return `${WEIGHTS.get(option)} (\`font-${option}\`)`

  if (scale === "color") return `--v2-text-text-${option} (\`text-v2-text-text-${option}\`)`

  return `--radius-${option} (\`rounded-${option}\`)`
}

export type Knob = {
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

export const SIDEBAR_KNOBS: Knob[] = [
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
]

export const HEADERS = { web: "Web", mac: "macOS window" } as const

export type Header = keyof typeof HEADERS

export const HEADER_KEYS: Header[] = ["web", "mac"]

export const WIDTHS = ["200", "240", "280", "320", "360"] as const

export const HEIGHTS = ["560", "680", "760", "900"] as const

/** What a preview shows around the sidebar. */
export type Frame = { width: number; height: number; header: Header; hints: boolean }

const shipsLabel = (labels: Record<string, string>, ships: string) =>
  Object.fromEntries(Object.entries(labels).map(([key, label]) => [key, key === ships ? `${label} (ships)` : label]))

export type ArgExtra = {
  options?: readonly string[]
  control?: { type: "select"; labels: Record<string, string> }
  description?: string
}

export const arg = (category: string, name: string, extra: ArgExtra = {}) => ({ name, table: { category }, ...extra })

export const choiceArg = <T extends string>(
  category: string,
  name: string,
  options: readonly T[],
  labels: Record<string, string>,
  ships?: T,
) => arg(category, name, { options, control: { type: "select", labels: ships ? shipsLabel(labels, ships) : labels } })

/** An arg as one of its options, or the fallback when the Lab hands over something else. */
export function pick<T extends string>(value: LabArgs[string], options: readonly T[], fallback: T): T {
  return options.find((option) => option === value) ?? fallback
}

export const flag = (value: LabArgs[string]) => value === true

export const styleValue = (args: LabArgs, knob: Knob) => {
  return pick(args[`style.${knob.id}`], tokenOptions(knob.scale, knob.ships), knob.ships)
}

export const changedKnobs = (knobs: Knob[], args: LabArgs) =>
  knobs.filter((knob) => styleValue(args, knob) !== knob.ships)

export function knobCss(knobs: Knob[], args: LabArgs, important: boolean) {
  return changedKnobs(knobs, args)
    .map((knob) => {
      const body = Object.entries(knob.declare(tokenCss(knob.scale, styleValue(args, knob))))
        .map(([property, value]) => `  ${property}: ${value}${important ? " !important" : ""};`)
        .join("\n")

      return `${knob.selectors.map((selector) => (selector === "&" ? SCOPE : `${SCOPE} ${selector}`)).join(",\n")} {\n${body}\n}`
    })
    .join("\n\n")
}

export const BUTTON =
  "h-7 shrink-0 whitespace-nowrap rounded-[6px] border border-v2-border-border-base px-2.5 text-[12px] text-v2-text-text-base hover:bg-v2-overlay-simple-overlay-hover disabled:opacity-40"

/** Each knob as a Lab control, under its group, with the shipped value marked. */
export const knobArgTypes = (knobs: Knob[]) =>
  Object.fromEntries(
    knobs.map((knob) => {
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
  )

export const knobArgs = (knobs: Knob[]) => Object.fromEntries(knobs.map((knob) => [`style.${knob.id}`, knob.ships]))

/** The preview controls both playgrounds share. */
export const PREVIEW_ARG_TYPES = {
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
}

export const PREVIEW_ARGS: LabArgs = { width: "240", height: "760", header: "web", hints: false }

export const readFrame = (args: LabArgs): Frame => ({
  width: Number(pick(args.width, WIDTHS, "240")),
  height: Number(pick(args.height, HEIGHTS, "760")),
  header: pick(args.header, HEADER_KEYS, "web"),
  hints: flag(args.hints),
})

/** What "Copy for agent" writes about the knobs that changed. */
export function knobReport(knobs: Knob[], args: LabArgs) {
  const changed = changedKnobs(knobs, args)

  if (changed.length === 0) return ""

  return [
    "Spacing and type (shipped → new). Use the token named on the right, not a px value:",
    ...changed.map(
      (knob) =>
        `- ${knob.group} / ${knob.label}: ${tokenCode(knob.scale, knob.ships)} → ${tokenCode(knob.scale, styleValue(args, knob))}. In ${knob.source}`,
    ),
    "",
    "The playground applied them with this CSS; put each value in the source above rather than adding the CSS:",
    "```css",
    knobCss(knobs, args, false),
    "```",
  ].join("\n")
}

/** The bar above the previews: how much changed, Copy for agent, and a way to start the previews over. */
export function Toolbar(props: { changes: number; text: string; onRestart: () => void }) {
  const [copied, setCopied] = createSignal(false)

  const copy = async () => {
    await navigator.clipboard.writeText(props.text)
    setCopied(true)
    setTimeout(() => setCopied(false), 1500)
  }

  return (
    <>
      <div class="sticky top-0 z-20 flex shrink-0 flex-wrap items-center gap-3 border-b border-v2-border-border-muted bg-v2-background-bg-base px-6 py-3">
        <span class="whitespace-nowrap text-[13px] font-medium text-v2-text-text-base">
          {props.changes === 0 ? "No changes from what ships" : `${props.changes} changed from what ships`}
        </span>
        <button type="button" class={BUTTON} disabled={props.changes === 0} onClick={() => void copy()}>
          {copied() ? "Copied" : "Copy for agent"}
        </button>
        <button type="button" class={BUTTON} onClick={() => props.onRestart()}>
          Start the previews over
        </button>
      </div>
      <Show when={props.text}>
        <details class="shrink-0 border-b border-v2-border-border-muted px-6 py-3">
          <summary class="cursor-pointer text-v2-text-text-base">What Copy for agent writes</summary>
          <pre class="mt-2 overflow-x-auto whitespace-pre-wrap font-mono text-[11px] leading-4 text-v2-text-text-muted">
            {props.text}
          </pre>
        </details>
      </Show>
    </>
  )
}

/** The groups "A group you made" seeds: two sessions in Checkout launch, one in Icon refresh. */
export const GROUPS: NavigationGroups = {
  groups: [
    { id: "launch", name: "Checkout launch", color: "blue" },
    { id: "icons", name: "Icon refresh", color: "green" },
  ],
  membership: {
    [navigationKey(local, "ses_approval")]: "launch",
    [navigationKey(local, "ses_landing")]: "launch",
    [navigationKey(local, "ses_icons")]: "icons",
  },
  order: [],
}

/** The app's stored state a preview window starts from. */
export type Seed = {
  windowID: string
  navigation: Partial<NavigationSettings>
  tabs: Tab[]
  pins: boolean
  groups: boolean
  fixtures: Fixture[]
  /** Tabs mode's collapsed groups, by group id. */
  collapsed?: Record<string, boolean>
}

/** One preview: its own window and app runtime over the fixture servers, as the app would open it. */
export function PlaygroundWindow(props: {
  label: string
  seed: Seed
  servers: boolean
  colors: ProjectColors
  children: () => JSX.Element
}) {
  const storage = createMemoryStorage()

  const key = (id: string) => navigationKey(local, `ses_${id}`)

  const windowStorage = storage(`opencode.window.${props.seed.windowID}.dat`)

  storage().setItem(
    "settings.v3",
    JSON.stringify({ navigation: { ...DEFAULT_NAVIGATION, enabled: true, seeded: true, ...props.seed.navigation } }),
  )
  windowStorage.setItem("tabs", JSON.stringify(props.seed.tabs))
  windowStorage.setItem("navigation.tabs", JSON.stringify({ collapsed: props.seed.collapsed ?? {} }))
  storage("opencode.global.dat").setItem(
    "navigation.pins",
    JSON.stringify({
      items: props.seed.pins ? [{ type: "session", server: local, sessionId: "ses_restore" }] : [],
      collapsed: {},
    }),
  )
  storage("opencode.global.dat").setItem(
    "navigation.groups",
    JSON.stringify(props.seed.groups ? GROUPS : { groups: [], membership: {}, order: [] }),
  )
  storage("opencode.global.dat").setItem(
    "session.preferences",
    JSON.stringify({
      hidden: [],
      muted: props.seed.fixtures.flatMap((fixture) => (fixture.muted ? [key(fixture.id)] : [])),
      hiddenUntilReply: {},
    }),
  )

  const platform: Platform = {
    platform: "desktop",
    windowID: props.seed.windowID,
    openDirectoryPickerDialog: async () => null,
    openExternal() {},
    notify: async () => {},
    restart: async () => {},
    storage,
    fetch: playgroundFetch(props.seed.fixtures, props.colors),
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
            <DialogLabRuntime platform={platform} servers={props.servers ? [LAB_SERVER, BUILD_SERVER] : [LAB_SERVER]}>
              <SettingsSurfaceProvider>{props.children()}</SettingsSurfaceProvider>
            </DialogLabRuntime>
          )}
        />
      </MemoryRouter>
    </section>
  )
}

/**
 * The shell's sidebar markup from `shell.tsx` and the header from `titlebar.tsx`, open at the frame's width. `action`
 * is what the header holds beside the toggle on the web; `children` is the rest of the sidebar.
 */
export function SidebarFrame(props: {
  frame: Frame
  action?: () => JSX.Element
  children: JSX.Element
  after?: JSX.Element
}) {
  const mac = () => props.frame.header === "mac"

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
            class="absolute inset-y-0 end-0 contain-strict [overflow-clip-margin:var(--sidebar-divider-bleed,0px)] will-change-[opacity] flex min-h-0 flex-col bg-v2-background-bg-deep ps-[var(--sidebar-inset-start)] pe-[var(--sidebar-inset-end)] pb-[var(--shell-bottom-inset,8px)] pt-[var(--shell-top-inset,8px)]"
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
                <Show when={!mac() && props.action} fallback={<div class="flex-1" />}>
                  <div class="min-w-0 flex-1">{props.action?.()}</div>
                </Show>
                <SidebarToggle handoff="out" />
              </div>
              {props.children}
            </div>
          </div>
        </div>
      </aside>
      {props.after}
    </div>
  )
}
