import type { ServerConnection } from "@/runtime/server/registry"
import { TAB_GROUP_COLORS, type TabGroupColor } from "@/shell/titlebar/tab-groups"

export const NAVIGATION_MODES = ["tabs", "sessions"] as const

export type NavigationMode = (typeof NAVIGATION_MODES)[number]

export const TAB_POSITIONS = ["top", "side"] as const

export type TabPosition = (typeof TAB_POSITIONS)[number]

/** Sessions list grouping. Groups you make always show first, whatever this says; tabs only use those. */
export const GROUP_BYS = ["none", "status", "project", "server", "date"] as const

export type GroupBy = (typeof GROUP_BYS)[number]

/** Group by choices to offer: Server only once there are two servers to group by. */
export const groupBysFor = (servers: number) =>
  servers > 1 ? [...GROUP_BYS] : GROUP_BYS.filter((value) => value !== "server")

/** The grouping the list uses. Server with one server reads as None, and the saved choice returns with a second server. */
export const effectiveGroupBy = (groupBy: GroupBy, servers: number): GroupBy =>
  groupBy === "server" && servers < 2 ? "none" : groupBy

/** Compact is the one-line `TabNavItem`; Detailed renders `DEFAULT_ROW_LAYOUT`; Custom renders `rowLayout`. */
export const ROW_DETAILS = ["compact", "detailed", "custom"] as const

export type RowDetails = (typeof ROW_DETAILS)[number]

/**
 * How far back the list, or each headed group, reaches before Show more: the last 24 hours, 7 or 30 days, everything,
 * or `showDays` days. The open session, sessions that need you and running ones always show.
 */
export const SHOW_WINDOWS = ["day", "week", "month", "all", "custom"] as const

export type ShowWindow = (typeof SHOW_WINDOWS)[number]

/** The days a Custom window can reach back, and its value before you set one. */
export const SHOW_DAYS = { min: 1, max: 365, default: 14 } as const

/** Inline row buttons, always rendered in this order. */
export const ROW_ACTIONS = ["markRead", "hideUntilReply", "pin", "archive"] as const

export type RowAction = (typeof ROW_ACTIONS)[number]

/** Two actions still leave room for a title in a 280px sidebar. */

export const AUTO_ARCHIVES = ["never", "7", "30"] as const

export type AutoArchive = (typeof AUTO_ARCHIVES)[number]

/** What a Detailed or Custom row can show. Title is required; status is always a mark in the time slot, not an item. */
export const ROW_ITEMS = ["title", "time", "projectName", "branch", "worktree", "server", "subagents"] as const

export type RowItem = (typeof ROW_ITEMS)[number]

export const LANES = ["line1", "line2", "line3", "hidden"] as const

export type Lane = (typeof LANES)[number]

/**
 * Items with a choice of form. Branch, worktree and server show as an icon alone or as an icon and a name, and below
 * 200 px always as icons. The project name shows as its avatar, the avatar and name, or the name only.
 */
export const FORM_ITEMS = ["branch", "worktree", "server", "projectName"] as const

export type FormItem = (typeof FORM_ITEMS)[number]

export const ITEM_FORMS = ["icon", "name", "text"] as const

/** The forms the project name offers: its avatar alone, with the name ("name"), or the name alone ("text"). */
export const PROJECT_FORMS = ["icon", "name", "text"] as const

export type ItemForm = (typeof ITEM_FORMS)[number]

export type RowLayout = {
  line1: RowItem[]
  line2: RowItem[]
  /** The server's line by default. */
  line3: RowItem[]
  hidden: RowItem[]
  forms: Record<FormItem, ItemForm>
}

/** Detailed rows: title and time, then project, worktree and branch, then the server on a line of its own. */
export const DEFAULT_ROW_LAYOUT: RowLayout = {
  line1: ["title", "time"],
  line2: ["projectName", "worktree", "branch"],
  line3: ["server"],
  hidden: ["subagents"],
  forms: { branch: "name", worktree: "icon", server: "name", projectName: "name" },
}

/** A Custom layout before you change it: Detailed's lines, with the branch as an icon whose name is its tooltip. */
export const DEFAULT_CUSTOM_LAYOUT: RowLayout = {
  ...DEFAULT_ROW_LAYOUT,
  forms: { ...DEFAULT_ROW_LAYOUT.forms, branch: "icon" },
}

/** Persisted under `settings.v3` → `navigation`. Read with `settings.navigation.get()`, write with `.set(partial)`. */
export type NavigationSettings = {
  /** The experiment switch. Read the effective value with `settings.general.newNavigation()`. */
  enabled: boolean
  /** First-enable seeding (`seedNavigation`) has run. It never runs again. */
  seeded: boolean
  mode: NavigationMode
  tabPosition: TabPosition
  groupBy: GroupBy
  rowDetails: RowDetails
  /** The Custom layout; absent until the layout editor saves one. */
  rowLayout?: RowLayout
  show: ShowWindow
  /** The Custom window, in days. */
  showDays: number
  /** In `ROW_ACTIONS` order. The settings accessor normalizes stored values. */
  rowActions: RowAction[]
  /** On: children nest under their parent. Off: children are hidden and the root carries their requests. */
  subagents: boolean
  /** List archived and hidden sessions at the end. */
  archived: boolean
  /** Running sessions in a bottom shelf instead of in place. */
  runningAtBottom: boolean
  autoArchive: AutoArchive
}

/** What a never-seeded store reads as. Seeding replaces mode and the rest from the current layout on first enable. */
export const DEFAULT_NAVIGATION: NavigationSettings = {
  enabled: false,
  seeded: false,
  mode: "sessions",
  tabPosition: "side",
  groupBy: "none",
  rowDetails: "compact",
  show: "week",
  showDays: SHOW_DAYS.default,
  rowActions: ["archive"],
  subagents: false,
  archived: false,
  runningAtBottom: false,
  autoArchive: "never",
}

/** `${server}\0${id}`, the same shape `pinKey` in `shell/tabs/pins.ts` uses. */
export type NavigationKey = string

/** `draft:${draftID}`, the same as `tabKey` for drafts, so draft keys never collide with sessions. */
export type DraftKey = `draft:${string}`

export type RowKey = NavigationKey | DraftKey

export const navigationKey = (server: ServerConnection.Key | string, id: string): NavigationKey => `${server}\0${id}`

export const draftKey = (draftID: string): DraftKey => `draft:${draftID}`

/**
 * A session's own status: a request outranks a run, a run outranks unread, and mute silences unread. With Subagents
 * off, the view gives a root the oldest request waiting anywhere below it (`SessionRow.request`).
 */
export const STATUSES = ["approval", "question", "working", "failed", "unread", "idle"] as const

export type Status = (typeof STATUSES)[number]

export type RequestKind = Extract<Status, "approval" | "question">

/** One real session, flattened by `source.ts` from the session index, requests, busy state and notifications. */
export type NavSession = {
  key: NavigationKey
  id: string
  server: ServerConnection.Key
  title: string
  /** Undefined for a session outside any project. Unique per server only: compare with `server`. */
  projectID: string | undefined
  directory: string
  /** The worktree directory when it differs from the project's root. */
  worktree: string | undefined
  branch?: string
  /** A git checkout with no branch, at a commit (detached HEAD). */
  detached?: boolean
  /** The session that started this one (a subagent), by id on the same server. */
  parentID: string | undefined
  created: number
  /** The last agent activity: a reply, a request or a new run. Reading does not move it. Lists sort by it. */
  activity: number
  archived: boolean
  status: Status
  /** When the pending request arrived, while `status` is approval or question. */
  requestSince?: number
  /** When the current run started, while `status` is working. */
  runSince?: number
  muted: boolean
}

/** A draft tab: a new session not yet on a server. */
export type NavDraft = {
  key: DraftKey
  draftID: string
  server: ServerConnection.Key
  projectID: string | undefined
  directory: string
  /** The start of the draft's text. */
  preview: string
  updated: number
}

export type NavServer = { key: ServerConnection.Key; name: string }

export type NavProject = { server: ServerConnection.Key; id: string; name: string }

export const GROUP_COLORS = TAB_GROUP_COLORS

export type GroupColor = TabGroupColor

export type NavigationGroup = { id: string; name: string; color: GroupColor }

export type NavigationGroups = {
  groups: NavigationGroup[]
  /** Session key → group id. Membership lives on the session, so closing a tab keeps it. */
  membership: Record<NavigationKey, string>
  /** Manual order across every session (tab order inside groups). Missing keys go first. */
  order: NavigationKey[]
}

export const EMPTY_NAVIGATION_GROUPS: NavigationGroups = { groups: [], membership: {}, order: [] }

/** Window-local view state the list owns (not persisted settings). */
export type NavigationViewState = {
  /** Collapsed section ids. */
  collapsed: Record<string, boolean>
  /** Extra rows revealed per section id by Show more. */
  expanded: Record<string, number>
}

export type ViewInput = {
  sessions: NavSession[]
  drafts: NavDraft[]
  /** Pinned sessions in display order (flattened from `navigation.pins`). A pin is independent of its group. */
  pins: NavigationKey[]
  groups: NavigationGroups
  selected: RowKey | undefined
  /** Keys of the sessions and drafts open as tabs in this window, in tab order. Never decides what the list shows. */
  open: RowKey[]
  now: number
  /** The first day of the week for Group by Date, 0 for Sunday to 6 for Saturday. Defaults to Monday. */
  weekStart?: number
  /** In display order: Group by Server follows it. */
  servers: NavServer[]
  projects: NavProject[]
  view: NavigationViewState
  /** Hide until reply: every key present is hidden, so pass the record after `pruneReplied`. */
  hiddenUntilReply?: HiddenUntilReply
}

/** The request a row shows: its own, or with Subagents off, the oldest one waiting anywhere below it. */
export type FamilyRequest = { key: NavigationKey; kind: RequestKind; since: number }

export type SessionRow = {
  kind: "session"
  key: NavigationKey
  session: NavSession
  /** Family-level: the row's request kind when `request` is set, else the session's own status. */
  status: Status
  request: FamilyRequest | undefined
  /** Indent level: 0 for roots, one more per parent when subagents are nested. */
  depth: number
  pinned: boolean
  open: boolean
  selected: boolean
  group: NavigationGroup | undefined
  /** Archived or hidden, shown only because it needs you; it leaves again once answered. */
  surfaced: boolean
  /** Dimmed rows in the Archived section. */
  archived: boolean
  /** Running sessions among its descendants, for the "Running subagents" row item; undefined reads as 0. */
  runningChildren?: number
  /**
   * On the last row shown below a parent with more than `SUBAGENT_LIMIT` subagents: a View all row for it, at the
   * subagents' depth, follows this one. Several when parents above end on the same row.
   */
  more?: { parent: NavigationKey; count: number; depth: number }[]
}

export type DraftRow = { kind: "draft"; key: DraftKey; draft: NavDraft; open: boolean; selected: boolean }

export type Row = SessionRow | DraftRow

export type SectionKind = "pinned" | "drafts" | "group" | "main" | "working" | "archived"

/** Status grouping is the Inbox: Needs you (longest waiting first), Running (by start), then Recent. */
export const STATUS_SECTIONS = ["attention", "running", "recent"] as const

export type StatusSection = (typeof STATUS_SECTIONS)[number]

/**
 * Group by Date: calendar days by last activity, from local midnight, with the week starting where the locale says.
 * Empty ones don't show, so a Monday has no Earlier this week and the 1st no Earlier this month.
 */
export const DATE_SECTIONS = ["today", "yesterday", "week", "lastWeek", "month", "older"] as const

export type DateSection = (typeof DATE_SECTIONS)[number]

/**
 * What a section header says. The view stays free of copy; the list maps each to an i18n key (`navigation.section.*`)
 * or to the data's own name. Undefined for headerless sections (drafts, the ungrouped main list).
 */
export type SectionHeading =
  | { type: "pinned" }
  | { type: "status"; status: StatusSection }
  /** `projectID` undefined is "No project". `name` falls back to the project id. */
  | { type: "project"; server: ServerConnection.Key; projectID: string | undefined; name: string }
  | { type: "server"; server: ServerConnection.Key; name: string }
  | { type: "date"; date: DateSection }
  | { type: "group"; group: NavigationGroup }
  | { type: "running" }
  | { type: "archived" }

export type Section = {
  /** Stable id, also the key in `NavigationViewState.collapsed` and `.expanded`. */
  id: string
  kind: SectionKind
  heading: SectionHeading | undefined
  collapsible: boolean
  collapsed: boolean
  /** The rows to render. A collapsed section still renders its selected row. */
  rows: Row[]
  /** Rows held back by the limit; show "Show more" when above zero. */
  more: number
  /** What a collapsed section hides: a request outranks unread. */
  hiddenMark: "attention" | "unread" | "working" | undefined
  /** Every session the section holds, shown or not, by read state: its header menu marks them all read or unread. */
  unread: NavigationKey[]
  read: NavigationKey[]
  /** Running sessions the section holds; a collapsed Running tray says how many. */
  running: number
}

export type ListView = {
  sections: Section[]
  /** Every rendered row key in display order: keyboard navigation and ⌘1–9 follow it. */
  order: RowKey[]
  /** No session at all. */
  empty: boolean
}

/** The current layout, read once on first enable. Values as the settings accessors return them. */
export type SeedInput = {
  tabLayout: "horizontal" | "vertical" | "inbox"
  sidebarOrganize: "list" | "customize" | "recent" | "consolidated"
  tabGroups: boolean
  /** The Consolidated prototype's Tabs or List (`settings.appearance.navigation()`). */
  prototypeNavigation: "tabs" | "list"
  /** Its tab grouping (`settings.appearance.tabGrouping()`). */
  prototypeGrouping: "none" | "project" | "server"
  /** Customize's show-subagents choice, when that organization is active. */
  customizeSubagents: boolean
  current: NavigationSettings
}

/** How often auto-archive runs after its first run at start. */
export const AUTO_ARCHIVE_INTERVAL = 60 * 60 * 1000

/** Days without activity before auto-archive takes a session, or undefined for Never. */
export const autoArchiveDays = (value: AutoArchive) => (value === "never" ? undefined : Number(value))

/** What auto-archive never takes. */
export type ArchiveKeep = {
  pins: NavigationKey[]
  /** Keys open as tabs in any window or browser tab (`open-sessions.ts`). */
  open: RowKey[]
  selected: RowKey | undefined
}

/**
 * Session key → the session's own `activity` when it was hidden (server time, ms), so no client clock is compared with
 * server times. Stored under `session.preferences` → `hiddenUntilReply`.
 */
export type HiddenUntilReply = Record<NavigationKey, number>

/**
 * The most subagents a parent shows in the list. Only ones running, waiting on you or selected list; View all opens
 * the parent for every one. Ones that need you show past the limit.
 */
export const SUBAGENT_LIMIT = 3

/** Selects the next row that needs you, wrapping. Unlike `session.next.unseen`, it skips unread rows. */
export const NEXT_ATTENTION_COMMAND = { id: "session.next.attention", keybind: "alt+j" }
