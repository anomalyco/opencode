import { createEffect, createSignal, on, onCleanup, untrack } from "solid-js"
import { useLanguage } from "@/runtime/i18n/language"
import { useGlobal } from "@/runtime/server/runtime"
import { useSettings } from "@/settings/model"
import type { InboxEntry } from "@/shell/titlebar/inbox-model"
import {
  AUTO_ARCHIVE_INTERVAL,
  autoArchiveDays,
  navigationKey,
  type ArchiveKeep,
  type ListView,
  type NavigationSettings,
  type NavigationKey,
  type NavSession,
  type RowKey,
} from "./model"
import { createOpenSessions } from "./open-sessions"
import type { NavigationSource } from "./source"

const DAY = 24 * 60 * 60 * 1000

/**
 * Roots inactive for longer than the Auto-archive setting. A root and everything below it is one unit: it stays while
 * any of it needs you, runs, or is pinned, open or selected, and its latest activity anywhere counts as the root's.
 */
export function autoArchiveCandidates(
  sessions: NavSession[],
  settings: Pick<NavigationSettings, "autoArchive">,
  now: number,
  keep: ArchiveKeep,
) {
  const days = autoArchiveDays(settings.autoArchive)

  if (days === undefined) return []

  const cutoff = now - days * DAY

  const kept = new Set<RowKey>([...keep.pins, ...keep.open, ...(keep.selected ? [keep.selected] : [])])

  const children = Map.groupBy(
    sessions.filter((session) => session.parentID !== undefined),
    (session) => navigationKey(session.server, session.parentID ?? ""),
  )

  return sessions.flatMap((root) => {
    if (root.parentID !== undefined || root.archived) return []

    const idle = family(root, children).every(
      (session) =>
        session.activity < cutoff &&
        session.status !== "approval" &&
        session.status !== "question" &&
        session.status !== "working" &&
        !kept.has(session.key),
    )

    return idle ? [root.key] : []
  })
}

/** What to select when `key` leaves the list: the next row not nested under it, else the one before. */
export function nextAfterRemoval(view: ListView, key: RowKey): RowKey | undefined {
  const index = view.order.indexOf(key)

  if (index === -1) return undefined

  const depths = rowDepths(view)

  const depth = depths.get(key) ?? 0

  const after = view.order.slice(index + 1).find((item) => (depths.get(item) ?? 0) <= depth)

  return after ?? view.order[index - 1]
}

/** Auto-archive runs one pass at a time; a request during a pass runs one more pass after it. */
export type AutoArchiveRun = "idle" | "running" | "queued"

export type AutoArchiveEvent = "requested" | "finished"

export function transitionAutoArchive(state: AutoArchiveRun, event: AutoArchiveEvent): AutoArchiveRun {
  if (event === "requested") return state === "idle" ? "running" : "queued"

  if (state === "queued") return "running"

  if (state === "running") return "idle"

  return state
}

type ArchiveAnnouncement =
  | "navigation.announce.archived"
  | "navigation.announce.restored"
  | "navigation.announce.hidden"

/**
 * Archive, Restore and Hide until reply for New navigation over the Inbox's paths (`SessionInbox.archive` and
 * `unarchive`, the same request as `session.archive`, and the session preferences). Removing the selected session, or
 * one holding the selected subagent, selects the next row first, so the view never falls back to tab order. Restore
 * also shows a hidden session again. Each success is announced.
 */
export function createNavigationArchive(input: {
  source: NavigationSource
  /** The Inbox entry for a session key, as `NavigationSessions` builds it. */
  entryOf: (key: NavigationKey) => InboxEntry | undefined
  view: () => ListView
  select: (key: RowKey) => void
  announce: (text: string) => void
}) {
  const language = useLanguage()

  const global = useGlobal()

  return navigationArchive({
    sessions: input.source.sessions,
    selected: input.source.selected,
    view: input.view,
    entryOf: input.entryOf,
    archive: input.source.inbox.archive,
    unarchive: input.source.inbox.unarchive,
    hideUntilReply: global.sessionPreferences.hideUntilReply,
    showAgain: global.sessionPreferences.showAgain,
    select: input.select,
    announce: input.announce,
    t: (key, params) => language.t(key, params),
  })
}

/** `createNavigationArchive` over explicit stores, so it runs without the providers. */
export function navigationArchive<Entry>(input: {
  sessions: () => NavSession[]
  selected: () => RowKey | undefined
  view: () => ListView
  entryOf: (key: NavigationKey) => Entry | undefined
  /** Resolves false after reporting the failure. */
  archive: (entry: Entry) => Promise<boolean>
  unarchive: (entry: Entry) => Promise<boolean>
  hideUntilReply: (server: string, id: string, activity: number) => void
  showAgain: (server: string, id: string) => void
  select: (key: RowKey) => void
  announce: (text: string) => void
  t: (key: ArchiveAnnouncement, params: { title: string }) => string
}) {
  const find = (key: NavigationKey) => input.sessions().find((item) => item.key === key)

  // Read before the session leaves the view.
  const nextOf = (key: NavigationKey) =>
    holds(input.sessions(), key, input.selected()) ? nextAfterRemoval(input.view(), key) : undefined

  const archiveSession = async (key: NavigationKey) => {
    const session = find(key)

    const entry = input.entryOf(key)

    if (!session || session.parentID !== undefined || !entry) return false

    const next = nextOf(key)

    if (!(await input.archive(entry))) return false

    if (next) input.select(next)
    input.announce(input.t("navigation.announce.archived", { title: session.title }))

    return true
  }

  const restoreSession = async (key: NavigationKey) => {
    const session = find(key)

    if (!session) return false

    if (session.archived) {
      const entry = input.entryOf(key)

      if (session.parentID !== undefined || !entry) return false

      if (!(await input.unarchive(entry))) return false
    }

    input.showAgain(session.server, session.id)
    input.announce(input.t("navigation.announce.restored", { title: session.title }))

    return true
  }

  const hideSession = (key: NavigationKey) => {
    const session = find(key)

    if (!session) return false

    const next = nextOf(key)

    input.hideUntilReply(session.server, session.id, session.activity)

    if (next) input.select(next)
    input.announce(input.t("navigation.announce.hidden", { title: session.title }))

    return true
  }

  return { archiveSession, restoreSession, hideSession }
}

/**
 * Auto-archive while New navigation is on: once the Inbox index has loaded, again every `AUTO_ARCHIVE_INTERVAL`, and
 * at once when the setting changes. Takes `autoArchiveCandidates` through the Inbox's archive path, keeping what is
 * open in any window or browser tab, and announces how many it took.
 */
export function createAutoArchive(input: {
  source: NavigationSource
  entryOf: (key: NavigationKey) => InboxEntry | undefined
  announce: (text: string) => void
}) {
  const settings = useSettings()
  const language = useLanguage()

  const [run, setRun] = createSignal<AutoArchiveRun>("idle")

  const [tick, setTick] = createSignal(0)

  const timer = setInterval(() => setTick((value) => value + 1), AUTO_ARCHIVE_INTERVAL)
  onCleanup(() => clearInterval(timer))

  const open = createOpenSessions({
    open: () => {
      const selected = input.source.selected()

      return selected ? [...input.source.open(), selected] : input.source.open()
    },
    tick,
  })

  const pass = async () => {
    const value = settings.navigation.get().autoArchive

    const now = Date.now()

    const keys = autoArchiveCandidates(input.source.sessions(), { autoArchive: value }, now, {
      pins: input.source.pins(),
      open: [...input.source.open(), ...open.elsewhere(now)],
      selected: input.source.selected(),
    })

    const entries = keys.flatMap((key) => {
      const entry = input.entryOf(key)

      return entry ? [entry] : []
    })

    const count = (await Promise.all(entries.map((entry) => input.source.inbox.archive(entry)))).filter(Boolean).length

    if (count > 0)
      input.announce(
        language.plural("navigation.announce.autoArchived", count, { count, days: autoArchiveDays(value) ?? 0 }),
      )
  }

  const dispatch = (event: AutoArchiveEvent) => {
    const previous = run()

    const next = transitionAutoArchive(previous, event)

    if (next === previous) return
    setRun(next)

    if (next !== "running") return
    void pass().finally(() => dispatch("finished"))
  }

  createEffect(
    on(
      [
        () =>
          settings.general.newNavigation() &&
          settings.navigation.get().mode === "sessions" &&
          !input.source.inbox.loading() &&
          open.ready(),
        () => settings.navigation.get().autoArchive,
        tick,
      ],
      ([ready, value]) => {
        if (!ready || value === "never") return
        untrack(() => dispatch("requested"))
      },
    ),
  )
}

function family(root: NavSession, children: Map<NavigationKey, NavSession[]>) {
  const seen = new Set<NavigationKey>()

  const walk = (session: NavSession): NavSession[] => {
    if (seen.has(session.key)) return []
    seen.add(session.key)

    return [session, ...(children.get(session.key) ?? []).flatMap(walk)]
  }

  return walk(root)
}

function rowDepths(view: ListView) {
  return new Map(
    view.sections.flatMap((section) =>
      section.rows.map((row): [RowKey, number] => [row.key, row.kind === "session" ? row.depth : 0]),
    ),
  )
}

// The selected row is the removed session or sits in its family, so the selection has to move.
function holds(sessions: NavSession[], key: NavigationKey, selected: RowKey | undefined) {
  if (!selected) return false

  if (selected === key) return true

  const byKey = new Map(sessions.map((session) => [session.key, session]))

  const seen = new Set<NavigationKey>()

  const climb = (current: NavSession | undefined): boolean => {
    if (!current?.parentID || seen.has(current.key)) return false
    seen.add(current.key)

    const parent = navigationKey(current.server, current.parentID)

    return parent === key || climb(byKey.get(parent))
  }

  return climb(byKey.get(selected))
}
