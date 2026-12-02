import { createMemoryHistory, MemoryRouter, Route } from "@solidjs/router"
import { createMemo, Show } from "solid-js"
import { createStore } from "solid-js/store"
import { Icon } from "@opencode/ui/icon"
import { IconButton } from "@opencode/ui/icon-button"
import { DialogLabRuntime, LAB_PROJECTS, LAB_SERVER } from "@/lab/dialog-runtime"
import { useLanguage } from "@/runtime/i18n/language"
import { ServerConnection } from "@/runtime/server/registry"
import {
  DEFAULT_NAVIGATION,
  draftKey,
  navigationKey,
  type DraftRow,
  type GroupBy,
  type ListView,
  type NavDraft,
  type NavigationGroup,
  type NavServer,
  type NavSession,
  type RowDetails,
  type RowKey,
  type Section,
  type SectionHeading,
  type SessionRow,
  type Status,
} from "./contract"
import { NavigationList } from "./list"

type Preset = "compact" | "detailed" | "status" | "project" | "subagents" | "shelf" | "empty" | "noMatch"

type Args = { preset: Preset; details: RowDetails; width: number; height: number }

const now = Date.UTC(2026, 10, 3, 12)

const minute = 60_000

const local = ServerConnection.key(LAB_SERVER)

const build = ServerConnection.Key.make("lab-build")

const servers: NavServer[] = [
  { key: local, name: "This computer" },
  { key: build, name: "Build server" },
]

const projects = Object.fromEntries(LAB_PROJECTS.map((project) => [project.id, project]))

const groups: NavigationGroup[] = [
  { id: "release", name: "Release", color: "blue" },
  { id: "docs", name: "Docs pass", color: "green" },
]

function session(
  id: string,
  title: string,
  project: string,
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
    directory: projects[project]?.worktree ?? "/Users/alex",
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

const S = {
  restore: session("restore", "Restore workspace tabs", "prj_opencode", "idle", 5),
  approval: session("approval", "Fix the flaky sidebar e2e test", "prj_opencode", "approval", 2),
  landing: session("landing", "Landing page spacing", "prj_website", "working", 1, { branch: "landing-spacing" }),
  sync: session(
    "sync",
    "Investigate synchronization across distributed sessions and remote worktrees",
    "prj_opencode",
    "question",
    8,
    { server: build, worktree: "/Users/alex/work/opencode-sync", branch: "sync-worktrees" },
  ),
  guide: session("guide", "Review the keyboard navigation guide", "prj_docs", "unread", 20, { branch: undefined }),
  redirects: session("redirects", "Audit redirects", "prj_website", "failed", 180),
  search: session("search", "Search index refresh", "prj_docs", "idle", 1500, { muted: true }),
  icons: session("icons", "Project icons", "prj_opencode", "idle", 2900),
  examples: session("examples", "Update examples", "prj_docs", "idle", 4400, { server: build }),
  footer: session("footer", "Footer links", "prj_website", "idle", 6000),
  explore: session("explore", "Explore sidebar CSS", "prj_website", "working", 1, { parentID: "ses_landing" }),
  tests: session("tests", "Run the unit tests", "prj_website", "idle", 3, { parentID: "ses_landing" }),
  lint: session("lint", "Lint changed files", "prj_website", "approval", 2, { parentID: "ses_tests" }),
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

const row = (item: NavSession, extra: Partial<SessionRow> = {}): SessionRow => ({
  kind: "session",
  key: item.key,
  session: item,
  status: item.status,
  request: undefined,
  depth: 0,
  pinned: false,
  open: false,
  selected: false,
  group: undefined,
  surfaced: false,
  archived: false,
  ...extra,
})

const draftRow: DraftRow = { kind: "draft", key: draft.key, draft, open: true, selected: false }

type SectionFixture = {
  id: string
  kind: Section["kind"]
  heading?: SectionHeading
  rows: (SessionRow | DraftRow)[]
  /** Rows past this show after Show more. */
  limit?: number
}

const project = (id: string): SectionHeading => ({
  type: "project",
  server: local,
  projectID: id,
  name: projects[id]?.name ?? id,
})

const top: SectionFixture[] = [
  { id: "drafts", kind: "drafts", rows: [draftRow] },
  { id: "pinned", kind: "pinned", heading: { type: "pinned" }, rows: [row(S.restore, { pinned: true })] },
]

const fixtures: Record<Preset, SectionFixture[]> = {
  compact: [
    ...top,
    {
      id: "main",
      kind: "main",
      limit: 7,
      rows: [S.approval, S.landing, S.sync, S.guide, S.redirects, S.search, S.icons, S.examples, S.footer].map((item) =>
        row(item, { group: item === S.approval ? groups[0] : undefined }),
      ),
    },
  ],
  detailed: [],
  status: [
    ...top,
    {
      id: "status:attention",
      kind: "main",
      heading: { type: "status", status: "attention" },
      rows: [row(S.approval), row(S.sync)],
    },
    {
      id: "status:running",
      kind: "main",
      heading: { type: "status", status: "running" },
      rows: [row(S.landing)],
    },
    {
      id: "status:recent",
      kind: "main",
      heading: { type: "status", status: "recent" },
      limit: 4,
      rows: [S.guide, S.redirects, S.search, S.icons, S.examples, S.footer].map((item) => row(item)),
    },
  ],
  project: [
    ...top,
    {
      id: "project:opencode",
      kind: "main",
      heading: project("prj_opencode"),
      limit: 3,
      rows: [row(S.approval), row(S.sync), row(S.icons), row(S.restore, { pinned: true })],
    },
    { id: "project:docs", kind: "main", heading: project("prj_docs"), rows: [row(S.guide), row(S.search)] },
    {
      id: "project:website",
      kind: "main",
      heading: project("prj_website"),
      rows: [row(S.landing), row(S.redirects), row(S.footer)],
    },
    {
      id: "project:none",
      kind: "main",
      heading: { type: "project", server: local, projectID: undefined, name: "" },
      rows: [row(session("scratch", "Scratch notes", "", "idle", 300, { projectID: undefined }))],
    },
  ],
  subagents: [
    {
      id: "main",
      kind: "main",
      rows: [
        row(S.approval),
        row(S.landing),
        row(S.explore, { depth: 1 }),
        row(S.tests, { depth: 1, status: "approval" }),
        row(S.lint, { depth: 2 }),
        row(S.guide),
        row(S.redirects),
      ],
    },
  ],
  shelf: [
    ...top,
    { id: "main", kind: "main", rows: [S.approval, S.sync, S.guide, S.redirects, S.search].map((item) => row(item)) },
    {
      id: "working",
      kind: "working",
      heading: { type: "running" },
      rows: [row(S.landing), row(S.explore, { depth: 1 })],
    },
  ],
  empty: [],
  noMatch: [],
}

fixtures.detailed = fixtures.compact

/** Applies the page's local selection, collapse and Show more, as the view would. */
function listView(preset: Preset, state: LabState): ListView {
  const sections = fixtures[preset].map((fixture): Section => {
    const collapsible = !!fixture.heading && fixture.kind !== "working"

    const collapsed = collapsible && !!state.collapsed[fixture.id]

    const rows = fixture.rows.map((item) => ({ ...item, selected: item.key === state.selected }))

    const limit = state.expanded[fixture.id] ? rows.length : (fixture.limit ?? rows.length)

    const shown = collapsed ? rows.filter((item) => item.selected) : rows.slice(0, limit)

    const hidden = rows
      .filter((item) => !shown.includes(item))
      .flatMap((item) => (item.kind === "session" ? [item] : []))

    return {
      id: fixture.id,
      kind: fixture.kind,
      heading: fixture.heading,
      collapsible,
      collapsed,
      rows: shown,
      total: rows.length,
      more: collapsed ? 0 : rows.length - shown.length,
      hiddenMark: hidden.some((item) => item.status === "approval" || item.status === "question")
        ? "attention"
        : hidden.some((item) => item.status === "unread")
          ? "unread"
          : undefined,
    }
  })

  return {
    sections,
    order: sections.flatMap((section) => section.rows.map((item) => item.key)),
    empty: preset === "empty",
    filteredOut: preset === "noMatch",
  }
}

type LabState = {
  selected: RowKey | undefined
  collapsed: Record<string, boolean>
  expanded: Record<string, boolean>
  log: string
}

function NavigationListLab(props: Args) {
  const history = createMemoryHistory()

  return (
    <MemoryRouter history={history}>
      <Route
        path="*all"
        component={() => (
          <DialogLabRuntime>
            <Surface {...props} />
          </DialogLabRuntime>
        )}
      />
    </MemoryRouter>
  )
}

function Surface(props: Args) {
  const language = useLanguage()

  const [state, setState] = createStore<LabState>({
    selected: S.guide.key,
    collapsed: {},
    expanded: {},
    log: "",
  })

  const view = createMemo(() => listView(props.preset, state))

  const groupBy = (): GroupBy => {
    if (props.preset === "status") return "status"

    if (props.preset === "project") return "project"

    return "none"
  }

  const settings = () => ({
    ...DEFAULT_NAVIGATION,
    enabled: true,
    groupBy: groupBy(),
    rowDetails: props.preset === "detailed" ? "detailed" : props.details,
    subagents: props.preset === "subagents",
    runningAtBottom: props.preset === "shelf",
  })

  const log = (text: string) => setState("log", text)

  return (
    <div class="flex flex-col gap-3">
      <div
        data-slot="vertical-tabs-sidebar"
        class="flex min-h-0 flex-col overflow-hidden rounded-[6px] bg-v2-background-bg-deep pt-2 pb-[10px] ps-[11px] pe-[3px]"
        style={{
          width: `${props.width}px`,
          height: `${props.height}px`,
          "--sidebar-inset-start": "11px",
          "--sidebar-inset-end": "3px",
        }}
      >
        <NavigationList
          view={view()}
          settings={settings()}
          now={now}
          servers={servers}
          groups={groups}
          customize={
            <IconButton
              variant="ghost-muted"
              size="small"
              icon={<Icon name="sliders" />}
              aria-label={language.t("navigation.customize.title")}
              class="focus-visible:-outline-offset-2"
              onClick={() => log("Customize")}
            />
          }
          onOpen={(key) => setState("selected", key)}
          onToggleSection={(id) => setState("collapsed", id, (value) => !value)}
          onShowMore={(id) => setState("expanded", id, true)}
          onNewSession={() => log("New session")}
          onSearch={() => log("Search sessions")}
          onClearFilters={() => log("Clear filters")}
          onPin={(key, pinned) => log(`${pinned ? "Pin" : "Unpin"} ${key.split("\0")[1]}`)}
          onAssignGroup={(key, group) => log(`Group ${key.split("\0")[1]} → ${group ?? "none"}`)}
          onNewGroup={(key) => log(`New group with ${key.split("\0")[1]}`)}
          onRename={(key, title) => log(`Rename ${key.split("\0")[1]} → ${title}`)}
          onDelete={(key) => log(`Delete ${key.split("\0")[1]}`)}
          onCloseDraft={(key) => log(`Close ${key}`)}
        />
      </div>
      <Show when={state.log}>
        <span aria-live="polite" class="text-[12px] leading-4 text-v2-text-text-muted">
          {state.log}
        </span>
      </Show>
    </div>
  )
}

export default {
  title: "App/Navigation/Sessions list",
  id: "app-navigation-sessions-list",
  render: NavigationListLab,
  args: { preset: "compact", details: "compact", width: 280, height: 640 },
  argTypes: {
    preset: {
      control: "select",
      options: ["compact", "detailed", "status", "project", "subagents", "shelf", "empty", "noMatch"],
    },
    details: { control: "select", options: ["compact", "detailed"] },
    width: { control: { type: "range", min: 136, max: 480, step: 4 } },
    height: { control: { type: "range", min: 240, max: 900, step: 20 } },
  },
  parameters: {
    docs: {
      description: {
        component:
          "The New navigation Sessions list over static ListView fixtures. Click to select, collapse headed sections, Show more, and right-click for the row menu; menu actions are only logged.",
      },
    },
  },
}

export const Compact = {}

export const Detailed = { args: { preset: "detailed" } }

export const StatusGrouping = { args: { preset: "status", details: "detailed" } }

export const ProjectGrouping = { args: { preset: "project" } }

export const ProjectGroupingDetailed = { args: { preset: "project", details: "detailed" } }

export const Subagents = { args: { preset: "subagents" } }

export const SubagentsDetailed = { args: { preset: "subagents", details: "detailed" } }

export const RunningShelf = { args: { preset: "shelf", height: 480 } }

export const Narrow = { args: { preset: "detailed", width: 160 } }

export const Empty = { args: { preset: "empty" } }

export const NoMatch = { args: { preset: "noMatch" } }
