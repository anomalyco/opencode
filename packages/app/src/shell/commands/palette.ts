import { getFilename } from "@opencode/util/path"
import type { Project } from "@/runtime/server/types"
import type { SessionInfo } from "@opencode/client/promise"
import { useDialog } from "@opencode/ui/context/dialog"
import { createMemo, createSignal, onCleanup, startTransition, untrack, useContext, type Accessor } from "solid-js"
import { parseSessionID } from "@opencode/util/session-mention"
import { commandPaletteOptions, useCommand, type CommandOption } from "@/shell/commands/command"
import { FileContext } from "@/workspaces/files/model"
import { useGlobal, type ServerCtx } from "@/runtime/server/runtime"
import { isServerFailed } from "@/runtime/server/health-machine"
import { useLanguage } from "@/runtime/i18n/language"
import type { LocalProject } from "@/shell/state/layout"
import { ServerConnection, useServers } from "@/runtime/server/registry"
import { useTabs } from "@/shell/tabs/tabs"
import { displayName } from "@opencode/ui/project-avatar"
import { projectForSession } from "@/shell/layout/helpers"
import { mergeRootSessionIndex } from "@/runtime/server/session-index"
import { usePluginHost } from "@/runtime/plugin/host"
import { usePluginAttachment } from "@/runtime/plugin/host-apis"
import { createSettingsPaletteEntries } from "@/settings/palette"
import type { SettingsSearchResult } from "@/settings/search-results"
import {
  INITIAL_PALETTE_HIGHLIGHT_STATE,
  transitionPaletteHighlight,
  type PaletteHighlightEvent,
} from "./highlight-machine"
import {
  INITIAL_SESSION_SOURCE_STATE,
  PALETTE_SESSION_DEBOUNCE_MS,
  transitionSessionSource,
  type SessionSourceEffect,
  type SessionSourceEvent,
} from "./search-machine"

export type CommandPaletteEntry = {
  id: string
  type: "command" | "file" | "session" | "setting"
  title: string
  description?: string
  keywords?: string
  keybind?: string
  category: string
  option?: CommandOption
  path?: string
  directory?: string
  sessionID?: string
  server?: ServerConnection.Key
  project?: LocalProject
  archived?: number
  updated?: number
  setting?: SettingsSearchResult
}

const ENTRY_LIMIT = 5

// The palette opens with these host commands. Featured plugin commands list before the view toggles.
const COMMON_COMMAND_IDS = ["session.new", "workspace.new", "session.previous", "session.next"] as const

const COMMON_VIEW_COMMAND_IDS = ["review.toggle"] as const

export function uniqueCommandPaletteEntries(items: CommandPaletteEntry[]) {
  const seen = new Set<string>()

  return items.filter((item) => {
    if (seen.has(item.id)) return false
    seen.add(item.id)

    return true
  })
}

export function createCommandPaletteFileEntry(path: string, category: string): CommandPaletteEntry {
  return {
    id: "file:" + path,
    type: "file",
    title: path,
    category,
    path,
  }
}

/** Previews the highlighted command and reverts the preview unless the palette commits to that command. */
export function createPaletteHighlight() {
  let state = INITIAL_PALETTE_HIGHLIGHT_STATE
  let highlighted: CommandPaletteEntry | undefined
  let revert: (() => void) | void

  const dispatch = (event: PaletteHighlightEvent) => {
    const next = transitionPaletteHighlight(state, event)
    state = next.state
    next.effects.forEach((effect) => {
      if (effect.type === "preview.apply") {
        revert = highlighted?.option?.onHighlight?.()

        return
      }

      const cleanup = revert
      revert = undefined
      cleanup?.()
    })
  }

  onCleanup(() => dispatch({ type: "disposed" }))

  return {
    highlight(item: CommandPaletteEntry | undefined) {
      highlighted = item
      dispatch({
        type: "highlight.changed",
        entryID: item?.id,
        previewable: item?.type === "command" && !!item.option?.onHighlight,
      })
    },
    select(item: CommandPaletteEntry) {
      dispatch({ type: "entry.selected", entryID: item.id })
    },
  }
}

export function createCommandPaletteModel() {
  const command = useCommand()
  const language = useLanguage()
  const file = useContext(FileContext)
  const dialog = useDialog()
  const global = useGlobal()
  const appTabs = useTabs()
  const links = usePluginHost().links
  const attachment = usePluginAttachment()
  const settings = createSettingsPaletteEntries()
  const preview = createPaletteHighlight()

  const allowedCommands = createMemo(() => commandPaletteOptions(command.options))

  const commandEntries = createMemo(() => {
    const category = language.t("palette.group.commands")

    return allowedCommands().map((option) => createCommandPaletteCommandEntry(option, category))
  })

  const preferredCommandEntries = createMemo(() => {
    const all = allowedCommands()

    const ids = [
      ...COMMON_COMMAND_IDS,
      ...all.flatMap((option) => (option.featured ? [option.id] : [])),
      ...COMMON_VIEW_COMMAND_IDS,
    ]

    const order = new Map<string, number>(ids.map((id, index) => [id, index]))
    const picked = all.filter((option) => order.has(option.id))
    const base = picked.length ? picked : all.slice(0, ENTRY_LIMIT)
    const sorted = picked.length ? [...base].sort((a, b) => (order.get(a.id) ?? 0) - (order.get(b.id) ?? 0)) : base
    const category = language.t("palette.group.commands")

    return sorted.map((option) => createCommandPaletteCommandEntry(option, category))
  })

  const recentFileEntries = createMemo(() => {
    if (!file) return []
    const all = attachment.files.opened()
    const active = attachment.files.active()
    const order = active ? [active, ...all.filter((path) => path !== active)] : all
    const category = language.t("palette.group.files")

    return order.slice(0, ENTRY_LIMIT).map((path) => createCommandPaletteFileEntry(path, category))
  })

  const sessions = createAllServerSessionEntries()

  const select = (item: CommandPaletteEntry | undefined) => {
    if (!item) return
    preview.select(item)
    dialog.close()

    if (item.type === "command") {
      void item.option?.onSelect?.("palette")

      return
    }

    if (item.type === "session") {
      if (!item.sessionID || !item.server) return
      const sessionID = item.sessionID
      const server = item.server
      const directory = item.project?.worktree ?? item.directory

      if (directory) global.serverCtx(server)?.projects.touch(directory)
      void startTransition(() => {
        appTabs.select(appTabs.addSessionTab({ server, sessionId: sessionID }))
      })

      return
    }

    if (item.type === "setting") return settings.select(item)

    if (!item.path) return
    links.open({ href: item.path, exact: true, background: true, session: attachment.current() })
  }

  return {
    language,
    file,
    commandEntries,
    preferredCommandEntries,
    recentFileEntries,
    sessions,
    settings,
    highlight: preview.highlight,
    select,
    close: () => dialog.close(),
  }
}

export function createCommandPaletteCommandEntry(option: CommandOption, category: string): CommandPaletteEntry {
  return {
    id: "command:" + option.id,
    type: "command",
    title: option.title,
    description: option.description,
    keywords: option.keywords,
    keybind: option.keybind,
    category,
    option,
  }
}

export function createServerSessionEntries(props: {
  server: ServerConnection.Key
  /** Typed searches also match archived sessions, marked `archived` so their rows dim. Recent rows never list them. */
  includeArchived?: boolean
  known?: () => SessionInfo[]
  /** Hides sessions deleted since they were loaded and adds a pending send's bump. */
  apply?: (sessions: SessionInfo[]) => SessionInfo[]
  projects: () => Project[]
  load: (search: string, signal: AbortSignal) => Promise<{ data: SessionInfo[] }>
  get: (sessionID: string, signal: AbortSignal) => Promise<SessionInfo>
  untitled: () => string
  category: () => string
  recentCategory: () => string
  recentLimit?: number
}) {
  const [sourceState, setSourceState] = createSignal(INITIAL_SESSION_SOURCE_STATE)

  const runs = new Map<
    number,
    {
      result: PromiseWithResolvers<CommandPaletteEntry[]>
      timer: ReturnType<typeof setTimeout>
      controller?: AbortController
      unlink?: () => void
    }
  >()

  // The server's list carries each step's `time.updated` bump. Like Home, keep the cached time until a run ends.
  // Sort after `apply` so a pending send's bump decides which sessions make the recent group.
  const known = createMemo(() => {
    const merged = mergeRootSessionIndex(props.known?.() ?? [], sourceState().loaded)

    return (props.apply?.(merged) ?? merged).toSorted((a, b) => b.time.updated - a.time.updated)
  })

  const dispatch = (event: SessionSourceEvent) =>
    untrack(() => {
      const previous = sourceState()
      const next = transitionSessionSource(previous, event)

      if (next.state !== previous) setSourceState(next.state)
      next.effects.forEach(run)
    })

  function run(effect: SessionSourceEffect) {
    if (effect.type === "debounce.start") {
      runs.set(effect.attempt, {
        result: Promise.withResolvers<CommandPaletteEntry[]>(),
        timer: setTimeout(() => dispatch({ type: "debounce.fired", attempt: effect.attempt }), effect.delayMs),
      })

      return
    }

    const current = runs.get(effect.attempt)

    if (!current) return

    if (effect.type === "fetch.start") {
      const controller = new AbortController()
      current.controller = controller
      const search = effect.query
      const exactID = parseSessionID(search)
      void Promise.all([
        Promise.try(() => props.load(search, controller.signal)).then(
          (result) => ({ items: result.data, failed: false }),
          () => ({ items: [], failed: true }),
        ),
        exactID
          ? Promise.try(() => props.get(exactID, controller.signal)).then(
              (result) => [result],
              () => [],
            )
          : Promise.resolve([]),
      ]).then(([listed, exact]) =>
        dispatch(
          listed.failed && exact.length === 0
            ? { type: "fetch.failed", attempt: effect.attempt, error: new Error("Session search failed") }
            : {
                type: "fetch.succeeded",
                attempt: effect.attempt,
                sessions: [
                  ...new Map([...exact, ...listed.items].map((session) => [session.id, session] as const)).values(),
                ],
              },
        ),
      )

      return
    }

    runs.delete(effect.attempt)
    clearTimeout(current.timer)
    current.unlink?.()

    if (effect.type === "attempt.cancel") {
      current.controller?.abort()
      current.result.resolve([])

      return
    }

    // The local collection owns the recent rows, including newly loaded ones.
    if (effect.type === "attempt.resolve")
      return current.result.resolve(effect.query ? entries([...effect.sessions], effect.query) : [])

    current.result.reject(effect.error)
  }

  onCleanup(() => dispatch({ type: "disposed" }))

  const entries = (sessions: SessionInfo[], search: string): CommandPaletteEntry[] => {
    const projects = props.projects()
    const category = search ? props.category() : props.recentCategory()

    return sessions.flatMap((session) => {
      if (session.time.archived && !(search && (props.includeArchived || parseSessionID(search) === session.id)))
        return []

      const project = projectForSession(session, projects)

      return [
        {
          id: `session:${props.server}:${session.id}`,
          type: "session" as const,
          title: session.title || props.untitled(),
          description: project ? displayName(project) : getFilename(session.location.directory),
          category,
          directory: session.location.directory,
          sessionID: session.id,
          server: props.server,
          project,
          archived: session.time.archived,
          updated: session.time.updated,
        },
      ]
    })
  }

  // A superseded or aborted search answers with no results.
  const search = (text: string, signal?: AbortSignal): Promise<CommandPaletteEntry[]> => {
    if (signal?.aborted) return Promise.resolve([])
    const query = text.trim()

    // Typed searches wait for a pause; empty queries and exact session IDs resolve right away.
    dispatch({
      type: "search.requested",
      query,
      delayMs: query && !parseSessionID(query) ? PALETTE_SESSION_DEBOUNCE_MS : 0,
    })
    const current = untrack(sourceState)
    const started = current.status === "debouncing" ? runs.get(current.attempt) : undefined

    if (current.status !== "debouncing" || !started) return Promise.resolve([])
    const attempt = current.attempt

    if (signal) {
      const abort = () => dispatch({ type: "search.aborted", attempt })
      signal.addEventListener("abort", abort, { once: true })
      started.unlink = () => signal.removeEventListener("abort", abort)
    }

    return started.result.promise
  }

  return Object.assign(search, {
    search,
    items(text: string) {
      const search = text.trim()

      if (!search)
        return entries(
          known()
            .filter((session) => !session.time.archived)
            .slice(0, props.recentLimit ?? ENTRY_LIMIT),
          search,
        )

      // The server matches titles, so narrow the loaded sessions before building entries for them. Building an entry
      // per known session on every keystroke is what made search slow once the loaded index grew.
      const value = search.toLowerCase()

      const matched = known()
        .filter(
          (session) =>
            (session.title || props.untitled()).toLowerCase().includes(value) ||
            session.id.toLowerCase().includes(value),
        )
        .slice(0, ENTRY_LIMIT * 10)

      return entries(matched, search)
    },
  })
}

/**
 * Searches sessions across every online visible server. Each server gets its own search source so a slow or failing
 * server never holds back or hides another's results.
 */
export function createAllServerSessionEntries(props?: { includeArchived?: boolean; recentLimit?: number }) {
  const global = useGlobal()
  const language = useLanguage()
  const registry = useServers()
  const recentLimit = props?.recentLimit ?? ENTRY_LIMIT
  const includeArchived = !!props?.includeArchived

  const servers = registry.visible.filter((conn) => !isServerFailed(global.servers.health[ServerConnection.key(conn)]))

  const loaders = servers.flatMap((conn) => {
    const ctx = global.serverCtx(ServerConnection.key(conn))

    if (!ctx) return []

    const load = createServerSessionEntries({
      server: ServerConnection.key(conn),
      includeArchived,
      known: createKnownServerSessions(() => ctx),
      apply: ctx.data.session.apply,
      projects: ctx.projects.list,
      // Archiving bumps `time.updated`, so one list would let recently archived sessions crowd active matches out of
      // its limit. Active and archived matches are each their own page, and a failed archived page drops only them.
      load: (search, signal) =>
        includeArchived
          ? Promise.all([
              ctx.sdk.api.session.list({ parentID: null, search, archived: false, limit: 50 }, { signal }),
              ctx.sdk.api.session
                .list({ parentID: null, search, archived: true, limit: 50 }, { signal })
                .catch(() => ({ data: [] })),
            ]).then(([active, archived]) => ({ data: [...active.data, ...archived.data] }))
          : ctx.sdk.api.session.list({ parentID: null, search, archived: false, limit: 50 }, { signal }),
      get: (sessionID, signal) => ctx.sdk.api.session.get({ sessionID }, { signal }),
      untitled: () => language.t("command.session.new"),
      category: () => language.t("command.category.session"),
      recentCategory: () => language.t("palette.group.recentSessions"),
      recentLimit,
    })

    const tag = registry.tag(conn)

    const format = (entries: CommandPaletteEntry[]) =>
      !tag
        ? entries
        : entries.map((entry) => ({
            ...entry,
            description: entry.description
              ? language.t("palette.session.location", { project: entry.description, server: tag })
              : tag,
          }))

    return [
      {
        items: (query: string) => format(load.items(query)),
        search: (query: string, signal: AbortSignal) => load.search(query, signal).then(format),
      },
    ]
  })

  const items = (query: string) => {
    const entries = loaders
      .flatMap((loader) => loader.items(query))
      .toSorted((a, b) => (b.updated ?? 0) - (a.updated ?? 0))

    return query ? entries : entries.slice(0, recentLimit)
  }

  return {
    items,
    sources: loaders.map((loader) => loader.search),
  }
}

/** Sessions this client already has in its data store; the local list search narrows while the server answers. */
export function createKnownServerSessions(context: Accessor<ServerCtx | undefined>) {
  return () => {
    const server = context()

    if (!server) return []

    // Raw records: `apply` adds the send bump after the merge, so a projected time never reaches it as a server time.
    return server.data.session.known().filter((session) => !session.parentID && !session.time.archived)
  }
}
