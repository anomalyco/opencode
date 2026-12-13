import type { SessionInfo } from "@opencode/client/promise"
import { Button } from "@opencode/ui/button"
import { useDialog, useDialogLayer } from "@opencode/ui/context/dialog"
import { Dialog, DialogFooter, DialogHeader, DialogTitleGroup } from "@opencode/ui/dialog"
import { Icon } from "@opencode/ui/icon"
import { IconButton } from "@opencode/ui/icon-button"
import { Menu } from "@opencode/ui/menu"
import { Tooltip } from "@opencode/ui/tooltip"
import { makeEventListener } from "@solid-primitives/event-listener"
import { useQueryClient } from "@tanstack/solid-query"
import {
  batch,
  createContext,
  createEffect,
  createMemo,
  createSignal,
  on,
  onCleanup,
  Show,
  untrack,
  useContext,
  type Accessor,
  type ParentProps,
} from "solid-js"
import { useLanguage } from "@/runtime/i18n/language"
import { ServerConnection } from "@/runtime/server/registry"
import { useGlobal } from "@/runtime/server/runtime"
import { useSessionTitleRegenerator } from "@/session/commands/regenerate-title"
import { sessionTreeIDs } from "@/session/requests/session-request-tree"
import { projectSettingsKey, useSettings } from "@/settings/model"
import { errorMessage } from "@/shell/layout/helpers"
import { sessionStatus } from "@/shell/layout/project-avatar-state"
import { showToast } from "@/shell/notifications/toast"
import { tabKey, useTabs, type Tab } from "@/shell/tabs/tabs"
import { notifySessionTabsRemoved } from "./session-events"
import {
  INITIAL_SIDEBAR_SELECTION_STATE,
  selectSidebarDeleteRoots,
  selectSidebarSelected,
  selectSidebarSelectionActive,
  selectSidebarSelectionKeys,
  transitionSidebarSelection,
  type SidebarSelectionEvent,
} from "./sidebar-selection-machine"

const IS_MAC = typeof navigator !== "undefined" && /(Mac|iPod|iPhone|iPad)/.test(navigator.platform)

export function isSidebarSelectionMod(event: { metaKey: boolean; ctrlKey: boolean }) {
  return IS_MAC ? event.metaKey : event.ctrlKey
}

export function isSidebarSelectionModifier(event: { shiftKey: boolean; metaKey: boolean; ctrlKey: boolean }) {
  return event.shiftKey || isSidebarSelectionMod(event)
}

export function isMacContextClick(event: { ctrlKey: boolean }) {
  return IS_MAC && event.ctrlKey
}

export type SidebarSelectablePin = {
  readonly pinned: () => boolean
  readonly pin: () => void
  readonly unpin: () => void
}

export type SidebarSelectableSession = {
  readonly server: ServerConnection.Key
  readonly session: SessionInfo
  readonly archived?: boolean
}

export type SidebarSelectableHandlers = {
  readonly key: string
  readonly tab?: () => Tab | undefined
  /** Overrides the session's own archived state, for rows whose list treats them as archived. */
  readonly archived?: boolean
  /** False when the row's list refuses to archive or restore it, such as a subagent. */
  readonly canArchive?: boolean
  readonly onArchive?: () => Promise<void> | void
  readonly onUnarchive?: () => Promise<void> | void
  readonly onMarkRead?: (read: boolean) => void
  readonly onDelete?: () => Promise<void> | void
  readonly pin?: SidebarSelectablePin
  readonly onHide?: () => void
  readonly canMute?: boolean
}

export type SidebarSelectableItem = {
  readonly key: string
  readonly active: () => boolean
  readonly session?: () => SidebarSelectableSession | undefined
  readonly tab?: () => Tab | undefined
  readonly archive?: () => (() => Promise<void> | void) | undefined
  readonly unarchive?: () => (() => Promise<void> | void) | undefined
  readonly archivable?: () => boolean
  readonly markRead?: () => ((read: boolean) => void) | undefined
  readonly remove?: () => (() => Promise<void> | void) | undefined
  readonly pin?: () => SidebarSelectablePin | undefined
  readonly hide?: () => (() => void) | undefined
  readonly canMute?: () => boolean
}

type SelectedSessionTarget = {
  readonly id: string
  readonly server: ServerConnection.Key
  readonly session: SessionInfo
  readonly archived: boolean
  readonly items: SidebarSelectableItem[]
}

type SidebarSelectionSummary = {
  readonly count: number
  readonly sessions: readonly SelectedSessionTarget[]
  readonly archivable: readonly SelectedSessionTarget[]
  readonly unarchivable: readonly SelectedSessionTarget[]
  readonly regenerable: readonly SelectedSessionTarget[]
  readonly regeneratingAll: boolean
  readonly unread: readonly SelectedSessionTarget[]
  readonly markUnreadTargets: readonly SelectedSessionTarget[]
  readonly pinTargets: readonly SelectedSessionTarget[]
  readonly allPinned: boolean
  readonly muteTargets: readonly SelectedSessionTarget[]
  readonly allMuted: boolean
  readonly hideItems: readonly SidebarSelectableItem[]
  readonly tabs: readonly Tab[]
}

export type SidebarSelectionContextValue = {
  readonly enabled: Accessor<boolean>
  readonly register: (item: SidebarSelectableItem) => () => void
  readonly active: Accessor<boolean>
  readonly count: Accessor<number>
  readonly isSelected: (key: string) => boolean
  readonly isBulkMenu: (key: string) => boolean
  readonly handlePointerDown: (key: string, event: MouseEvent) => boolean
  readonly handleClick: (key: string, event: MouseEvent) => boolean
  readonly prepareContextMenu: (key: string) => void
  readonly clear: () => void
  readonly summary: Accessor<SidebarSelectionSummary>
  readonly archiveSelected: () => void
  readonly unarchiveSelected: () => void
  readonly regenerateSelectedTitles: () => void
  readonly markSelectedRead: () => void
  readonly markSelectedUnread: () => void
  readonly togglePinSelected: () => void
  readonly toggleMuteSelected: () => void
  readonly hideSelected: () => void
  readonly closeSelectedTabs: () => void
  readonly confirmDeleteSelected: () => void
}

const SidebarSelectionContext = createContext<SidebarSelectionContextValue>()

export function useSidebarSelection() {
  return useContext(SidebarSelectionContext)
}

/** The registry item for a row that describes itself with `SidebarSelectableHandlers`. */
export function sidebarSelectableItem(input: {
  readonly key: string
  readonly active: () => boolean
  readonly handlers: () => SidebarSelectableHandlers | undefined
  readonly session: () => Omit<SidebarSelectableSession, "archived"> | undefined
}): SidebarSelectableItem {
  return {
    key: input.key,
    active: input.active,
    session: () => {
      const current = input.session()

      return current ? { ...current, archived: input.handlers()?.archived } : undefined
    },
    tab: () => input.handlers()?.tab?.(),
    archive: () => input.handlers()?.onArchive,
    unarchive: () => input.handlers()?.onUnarchive,
    archivable: () => input.handlers()?.canArchive !== false,
    markRead: () => input.handlers()?.onMarkRead,
    remove: () => input.handlers()?.onDelete,
    pin: () => input.handlers()?.pin,
    hide: () => input.handlers()?.onHide,
    canMute: () => !!input.handlers()?.canMute,
  }
}

/** The `sidebar_multi_select` flag at each server's default location: on while any listed server reports it. */
export function createSidebarMultiSelectEnabled() {
  const global = useGlobal()

  const contexts = () =>
    global.servers.list().flatMap((conn) => global.serverCtx(ServerConnection.key(conn)) ?? [])

  createEffect(() => contexts().forEach((ctx) => void ctx.data.location.flags.sync().catch(() => undefined)))

  return () => contexts().some((ctx) => ctx.data.location.flag("sidebar_multi_select"))
}

/** Toggling `enabled` never remounts the rows; while it is off they behave as they do without multi-select. */
export function SidebarSelectionProvider(props: ParentProps<{ mode: string; enabled: boolean }>) {
  const global = useGlobal()
  const language = useLanguage()
  const settings = useSettings()
  const tabs = useTabs()
  const dialog = useDialog()
  const queryClient = useQueryClient()
  const titleRegenerator = useSessionTitleRegenerator()

  const [state, setState] = createSignal(INITIAL_SIDEBAR_SELECTION_STATE)
  const [registryVersion, setRegistryVersion] = createSignal(0)
  const items = new Map<string, SidebarSelectableItem>()
  let container: HTMLDivElement | undefined
  let pruneQueued = false
  let disposed = false

  onCleanup(() => {
    disposed = true
  })

  const dispatch = (event: SidebarSelectionEvent) => {
    const previous = untrack(state)
    const next = transitionSidebarSelection(previous, event)

    if (next !== previous) setState(next)
  }

  const clear = () => dispatch({ type: "clear" })

  const schedulePrune = () => {
    if (pruneQueued) return
    pruneQueued = true
    queueMicrotask(() => {
      pruneQueued = false

      if (disposed) return

      if (!selectSidebarSelectionActive(untrack(state))) return
      dispatch({ type: "prune", availableKeys: new Set(items.keys()) })
      setRegistryVersion((version) => version + 1)
    })
  }

  createEffect(on(() => props.mode, clear, { defer: true }))
  createEffect(on(() => props.enabled, clear, { defer: true }))

  createEffect(() => {
    if (!selectSidebarSelectionActive(state())) return

    onCleanup(
      makeEventListener(window, "keydown", (event) => {
        if (event.key !== "Escape" || event.defaultPrevented) return

        if (dialog.active) return

        if (document.querySelector('[data-component="menu-v2-content"]')) return
        event.preventDefault()
        clear()
      }),
    )
  })

  const register = (item: SidebarSelectableItem) => {
    items.set(item.key, item)

    if (untrack(() => selectSidebarSelectionActive(state()))) setRegistryVersion((version) => version + 1)

    return () => {
      if (items.get(item.key) !== item) return
      items.delete(item.key)

      if (!selectSidebarSelectionActive(untrack(state))) return
      // Defer pruning past the current reactive flush so rows that re-register in place stay selected.
      schedulePrune()
    }
  }

  const orderedKeys = () => {
    if (!container) return [...items.keys()]
    const seen = new Set<string>()
    const result: string[] = []

    container.querySelectorAll<HTMLElement>("[data-sidebar-select-key]").forEach((element) => {
      const key = element.dataset.sidebarSelectKey

      if (!key || seen.has(key) || !items.has(key)) return
      seen.add(key)
      result.push(key)
    })

    return result
  }

  const activeKey = (ordered: readonly string[]) => ordered.find((key) => items.get(key)?.active())

  const applyModifierSelect = (key: string, event: { shiftKey: boolean; metaKey: boolean; ctrlKey: boolean }) => {
    const ordered = orderedKeys()
    const mod = isSidebarSelectionMod(event)

    if (event.shiftKey) {
      dispatch({
        type: "range",
        key,
        orderedKeys: ordered,
        activeKey: activeKey(ordered),
        additive: mod,
      })

      return
    }

    if (mod) dispatch({ type: "toggle", key, orderedKeys: ordered })
  }

  const handlePointerDown = (key: string, event: MouseEvent) => {
    if (!props.enabled || event.button !== 0) return false

    if (!isSidebarSelectionModifier(event)) return false
    event.preventDefault()
    event.stopPropagation()
    applyModifierSelect(key, event)

    return true
  }

  const handleClick = (key: string, event: MouseEvent) => {
    if (!props.enabled || !isSidebarSelectionModifier(event)) return false
    event.preventDefault()
    event.stopPropagation()
    applyModifierSelect(key, event)

    return true
  }

  const prepareContextMenu = (key: string) => {
    if (!selectSidebarSelected(untrack(state), key)) clear()
  }

  const summary = createMemo<SidebarSelectionSummary>(() => {
    registryVersion()
    const keys = selectSidebarSelectionKeys(state())

    if (keys.length === 0) {
      return {
        count: 0,
        sessions: [],
        archivable: [],
        unarchivable: [],
        regenerable: [],
        regeneratingAll: false,
        unread: [],
        markUnreadTargets: [],
        pinTargets: [],
        allPinned: false,
        muteTargets: [],
        allMuted: false,
        hideItems: [],
        tabs: [],
      }
    }

    const sessionsById = new Map<string, SelectedSessionTarget>()
    const tabsByKey = new Map<string, Tab>()
    const hideItems: SidebarSelectableItem[] = []
    let standaloneTabCount = 0

    keys.forEach((key) => {
      const item = items.get(key)

      if (!item) return

      const tab = item.tab?.()

      if (tab) tabsByKey.set(tabKey(tab), tab)

      if (item.hide?.()) hideItems.push(item)

      const info = item.session?.()

      if (!info) {
        if (tab) standaloneTabCount += 1

        return
      }

      const id = `${info.server}\u0000${info.session.id}`
      const existing = sessionsById.get(id)

      if (existing) {
        existing.items.push(item)

        return
      }

      const live = global.serverCtx(info.server)?.data.session.get(info.session.id) ?? info.session
      const archived = info.archived ?? live.time.archived !== undefined

      sessionsById.set(id, {
        id,
        server: info.server,
        session: live,
        archived,
        items: [item],
      })
    })

    const sessions = [...sessionsById.values()]

    const archiveTargets = sessions.filter((target) => target.items.every((item) => item.archivable?.() !== false))

    const archivable = archiveTargets.filter((target) => !target.archived)
    const unarchivable = archiveTargets.filter((target) => target.archived)
    const regenerable = sessions.filter((target) => !target.session.parentID && !!global.serverCtx(target.server))

    const regeneratingAll =
      regenerable.length > 0 &&
      regenerable.every((target) =>
        titleRegenerator.regenerating({ server: target.server, sessionID: target.session.id }),
      )

    const unread: SelectedSessionTarget[] = []
    const markUnreadTargets: SelectedSessionTarget[] = []

    sessions.forEach((target) => {
      const ctx = global.serverCtx(target.server)

      if (!ctx || !ctx.notification.session.ready()) return

      const autoApprove = settings.permissions.autoApproves(projectSettingsKey(ctx.sdk.scope, target.session.projectID))

      const status = sessionStatus(ctx, target.session.id, {
        root: !target.session.parentID,
        autoApprove,
        snapshot: target.session,
      })

      if (status === "running" || status === "input") return

      if (status === "unread") {
        unread.push(target)

        return
      }

      if (target.session.time.idle !== undefined) markUnreadTargets.push(target)
    })

    const pinTargets = sessions.filter((target) => target.items.some((item) => !!item.pin?.()))

    const allPinned =
      pinTargets.length > 0 && pinTargets.every((target) => target.items.some((item) => !!item.pin?.()?.pinned()))

    const muteTargets = sessions.filter((target) => target.items.some((item) => !!item.canMute?.()))

    const allMuted =
      muteTargets.length > 0 &&
      muteTargets.every((target) => global.sessionPreferences.muted(target.server, target.session.id))

    return {
      count: sessions.length + standaloneTabCount,
      sessions,
      archivable,
      unarchivable,
      regenerable,
      regeneratingAll,
      unread,
      markUnreadTargets,
      pinTargets,
      allPinned,
      muteTargets,
      allMuted,
      hideItems,
      tabs: [...tabsByKey.values()],
    }
  })

  const invalidateSessionLists = (server: ServerConnection.Key) => {
    const conn = global.servers.list().find((entry) => ServerConnection.key(entry) === server)

    if (!conn) return

    for (const queryKey of ["home-sessions", "inbox-sessions", "inbox-archived-sessions"]) {
      void queryClient.invalidateQueries({ queryKey: [queryKey, conn], exact: true })
    }
  }

  const archiveSelected = () => {
    const targets = untrack(() => summary().archivable)

    if (targets.length === 0) return
    clear()

    void Promise.allSettled(
      targets.map(async (target) => {
        const custom = target.items.map((item) => item.archive?.()).find((fn) => fn !== undefined)

        if (custom) {
          await custom()

          return
        }

        const ctx = global.serverCtx(target.server)

        if (!ctx) return
        const conn = global.servers.list().find((entry) => ServerConnection.key(entry) === target.server)

        await ctx.sdk.api.session.update({ sessionID: target.session.id, archived: true })

        if (conn) {
          queryClient.setQueryData<SessionInfo[]>(["home-sessions", conn], (sessions) =>
            sessions?.filter((entry) => entry.id !== target.session.id),
          )
        }

        invalidateSessionLists(target.server)
        notifySessionTabsRemoved({
          server: target.server,
          directory: target.session.location.directory,
          sessionIDs: [target.session.id],
        })
      }),
    ).then((results) => {
      const rejected = results.find((result): result is PromiseRejectedResult => result.status === "rejected")

      if (!rejected) return
      showToast({
        title: language.t("common.requestFailed"),
        description: errorMessage(rejected.reason, language.t("common.requestFailed")),
      })
    })
  }

  const unarchiveSelected = () => {
    const targets = untrack(() => summary().unarchivable)

    if (targets.length === 0) return
    clear()

    void Promise.allSettled(
      targets.map(async (target) => {
        const custom = target.items.map((item) => item.unarchive?.()).find((fn) => fn !== undefined)

        if (custom) {
          await custom()

          return
        }

        const ctx = global.serverCtx(target.server)

        if (!ctx) return
        await ctx.sdk.api.session.update({ sessionID: target.session.id, archived: false })
        invalidateSessionLists(target.server)
      }),
    ).then((results) => {
      const rejected = results.find((result): result is PromiseRejectedResult => result.status === "rejected")

      if (!rejected) return
      showToast({
        title: language.t("common.requestFailed"),
        description: errorMessage(rejected.reason, language.t("common.requestFailed")),
      })
    })
  }

  const regenerateSelectedTitles = () => {
    const targets = untrack(() => summary().regenerable)

    if (targets.length === 0) return
    targets.forEach((target) => {
      const key = { server: target.server, sessionID: target.session.id, previousTitle: target.session.title }

      if (!titleRegenerator.regenerating(key)) titleRegenerator.regenerate(key)
    })
  }

  const markSelectedRead = () => {
    const targets = untrack(() => summary().unread)

    if (targets.length === 0) return
    batch(() => {
      targets.forEach((target) => {
        const custom = target.items.map((item) => item.markRead?.()).find((fn) => fn !== undefined)

        if (custom) return custom(true)

        const ctx = global.serverCtx(target.server)

        if (!ctx) return

        if (!ctx.data.session.get(target.session.id)) ctx.data.session.remember(target.session)
        ctx.notification.session.markRead(target.session.id)
      })
    })
  }

  const markSelectedUnread = () => {
    const targets = untrack(() => summary().markUnreadTargets)

    if (targets.length === 0) return
    batch(() => {
      targets.forEach((target) => {
        const custom = target.items.map((item) => item.markRead?.()).find((fn) => fn !== undefined)

        if (custom) return custom(false)

        const ctx = global.serverCtx(target.server)

        if (!ctx) return

        if (!ctx.data.session.get(target.session.id)) ctx.data.session.remember(target.session)
        ctx.notification.session.markUnread(target.session.id)
      })
    })
  }

  const togglePinSelected = () => {
    const current = untrack(summary)

    if (current.pinTargets.length === 0) return
    clear()
    batch(() => {
      current.pinTargets.forEach((target) => {
        const pin = target.items.map((item) => item.pin?.()).find((entry) => entry !== undefined)

        if (!pin) return

        if (current.allPinned) {
          pin.unpin()

          return
        }

        if (!pin.pinned()) pin.pin()
      })
    })
  }

  const toggleMuteSelected = () => {
    const current = untrack(summary)

    if (current.muteTargets.length === 0) return
    const nextMuted = !current.allMuted
    batch(() => {
      current.muteTargets.forEach((target) => {
        global.sessionPreferences.update("muted", target.server, target.session.id, nextMuted)
      })
    })
  }

  const hideSelected = () => {
    const targets = untrack(() => summary().hideItems)

    if (targets.length === 0) return
    clear()
    batch(() => {
      targets.forEach((item) => item.hide?.()?.())
    })
  }

  const closeSelectedTabs = () => {
    const selectedTabs = untrack(() => summary().tabs)

    if (selectedTabs.length === 0) return
    clear()
    tabs.closeTabs(selectedTabs.map(tabKey))
  }

  const deleteTargets = (targets: readonly SelectedSessionTarget[]) => {
    clear()

    const roots = selectSidebarDeleteRoots(
      targets,
      (server, sessionID) => global.serverCtx(server)?.data.session.get(sessionID)?.parentID,
    )

    void Promise.allSettled(
      roots.map(async (target) => {
        const custom = target.items.map((item) => item.remove?.()).find((fn) => fn !== undefined)

        if (custom) {
          await custom()

          return
        }

        const ctx = global.serverCtx(target.server)

        if (!ctx) return
        const ids = sessionTreeIDs(ctx.data.session.list(), target.session.id)
        const conn = global.servers.list().find((entry) => ServerConnection.key(entry) === target.server)

        if (conn) {
          queryClient.setQueryData<SessionInfo[]>(["home-sessions", conn], (sessions) =>
            sessions?.filter((entry) => !ids.includes(entry.id)),
          )
        }

        await ctx.data.session.remove(target.session.id)
        notifySessionTabsRemoved({
          server: target.server,
          directory: target.session.location.directory,
          sessionIDs: ids,
        })
        invalidateSessionLists(target.server)
      }),
    ).then((results) => {
      const rejected = results.find((result): result is PromiseRejectedResult => result.status === "rejected")

      if (!rejected) return
      showToast({
        title: language.t("session.delete.failed.title"),
        description: errorMessage(rejected.reason, language.t("session.delete.failed.title")),
      })
    })
  }

  const confirmDeleteSelected = () => {
    const targets = untrack(() => summary().sessions)

    if (targets.length === 0) return
    void dialog.show(() => (
      <BulkDeleteSessionsDialog count={targets.length} onConfirm={() => deleteTargets(targets)} />
    ))
  }

  const value: SidebarSelectionContextValue = {
    enabled: () => props.enabled,
    register,
    active: () => selectSidebarSelectionActive(state()),
    count: () => summary().count,
    isSelected: (key) => selectSidebarSelected(state(), key),
    isBulkMenu: (key) => summary().count > 1 && selectSidebarSelected(state(), key),
    handlePointerDown,
    handleClick,
    prepareContextMenu,
    clear,
    summary,
    archiveSelected,
    unarchiveSelected,
    regenerateSelectedTitles,
    markSelectedRead,
    markSelectedUnread,
    togglePinSelected,
    toggleMuteSelected,
    hideSelected,
    closeSelectedTabs,
    confirmDeleteSelected,
  }

  return (
    <SidebarSelectionContext.Provider value={value}>
      <div ref={container} class="flex min-h-0 flex-1 flex-col gap-1">
        {props.children}
      </div>
    </SidebarSelectionContext.Provider>
  )
}

export function SidebarBulkMenuItems() {
  const selection = useSidebarSelection()
  const language = useLanguage()

  return (
    <Show when={selection}>
      {(ctx) => {
        const info = () => ctx().summary()

        const hasLeading = () =>
          info().pinTargets.length > 0 || info().muteTargets.length > 0 || info().hideItems.length > 0

        return (
          <Menu.Group>
            <Menu.GroupLabel>{language.plural("sidebar.selection.count", info().count)}</Menu.GroupLabel>
            <Show when={info().pinTargets.length > 0}>
              <Menu.Item onSelect={ctx().togglePinSelected}>
                {language.t(info().allPinned ? "sidebar.recent.unpin" : "sidebar.recent.pin")}
              </Menu.Item>
            </Show>
            <Show when={info().muteTargets.length > 0}>
              <Menu.Item onSelect={ctx().toggleMuteSelected}>
                {language.t(info().allMuted ? "sidebar.recent.unmute" : "sidebar.recent.mute")}
              </Menu.Item>
            </Show>
            <Show when={info().hideItems.length > 0}>
              <Menu.Item onSelect={ctx().hideSelected}>{language.t("sidebar.recent.hide")}</Menu.Item>
            </Show>
            <Show when={hasLeading() && info().sessions.length > 0}>
              <Menu.Separator />
            </Show>
            <Show when={info().sessions.length > 0}>
              <Menu.Item
                disabled={info().regenerable.length === 0 || info().regeneratingAll}
                onSelect={ctx().regenerateSelectedTitles}
              >
                {language.t("sidebar.selection.regenerateTitles")}
              </Menu.Item>
              <Show when={info().unread.length > 0}>
                <Menu.Item onSelect={ctx().markSelectedRead}>{language.t("session.markRead")}</Menu.Item>
              </Show>
              <Show when={info().unread.length === 0 && info().markUnreadTargets.length > 0}>
                <Menu.Item onSelect={ctx().markSelectedUnread}>{language.t("session.markUnread")}</Menu.Item>
              </Show>
              <Show when={info().archivable.length > 0}>
                <Menu.Item onSelect={ctx().archiveSelected}>{language.t("common.archive")}</Menu.Item>
              </Show>
              <Show when={info().archivable.length === 0 && info().unarchivable.length > 0}>
                <Menu.Item onSelect={ctx().unarchiveSelected}>{language.t("sidebar.inbox.unarchive")}</Menu.Item>
              </Show>
            </Show>
            <Show when={info().tabs.length > 0}>
              <Show when={hasLeading() || info().sessions.length > 0}>
                <Menu.Separator />
              </Show>
              <Menu.Item onSelect={ctx().closeSelectedTabs}>
                {language.plural("sidebar.selection.closeTabs", info().tabs.length)}
              </Menu.Item>
            </Show>
            <Show when={info().sessions.length > 0}>
              <Menu.Separator />
              <Menu.Item onSelect={ctx().confirmDeleteSelected}>{language.t("common.delete")}…</Menu.Item>
            </Show>
          </Menu.Group>
        )
      }}
    </Show>
  )
}

export function SidebarSelectionBar() {
  const selection = useSidebarSelection()
  const language = useLanguage()

  return (
    <Show when={selection && selection.count() > 0 ? selection : undefined}>
      {(ctx) => {
        const info = () => ctx().summary()

        return (
          <div
            data-slot="sidebar-selection-bar"
            role="toolbar"
            aria-label={language.plural("sidebar.selection.count", info().count)}
            class="mt-1 flex h-8 shrink-0 items-center gap-1 rounded-[8px] border border-v2-border-border-base bg-v2-background-bg-layer-01 ps-2.5 pe-1 [app-region:no-drag]"
          >
            <span class="min-w-0 flex-1 truncate text-[12px] leading-[var(--line-height-compact)] font-medium text-v2-text-text-base tabular-nums">
              {language.plural("sidebar.selection.count", info().count)}
            </span>
            <Show when={info().archivable.length > 0}>
              <Tooltip value={language.t("common.archive")} placement="top">
                <IconButton
                  icon={<Icon name="archive" />}
                  variant="ghost-muted"
                  size="small"
                  aria-label={language.t("common.archive")}
                  onClick={ctx().archiveSelected}
                />
              </Tooltip>
            </Show>
            <Show when={info().regenerable.length > 0}>
              <Tooltip value={language.t("sidebar.selection.regenerateTitles")} placement="top">
                <IconButton
                  icon={<Icon name="refresh" />}
                  variant="ghost-muted"
                  size="small"
                  disabled={info().regeneratingAll}
                  aria-label={language.t("sidebar.selection.regenerateTitles")}
                  onClick={ctx().regenerateSelectedTitles}
                />
              </Tooltip>
            </Show>
            <Menu gutter={6} modal={false} placement="top-end">
              <Menu.Trigger
                as={IconButton}
                variant="ghost-muted"
                size="small"
                icon={<Icon name="outline-dots" />}
                aria-label={language.t("sidebar.selection.more")}
              />
              <Menu.Portal>
                <Menu.Content>
                  <SidebarBulkMenuItems />
                </Menu.Content>
              </Menu.Portal>
            </Menu>
            <Tooltip value={language.t("sidebar.selection.clear")} placement="top">
              <IconButton
                icon={<Icon name="close" />}
                variant="ghost-muted"
                size="small"
                aria-label={language.t("sidebar.selection.clear")}
                onClick={ctx().clear}
              />
            </Tooltip>
          </div>
        )
      }}
    </Show>
  )
}

function BulkDeleteSessionsDialog(props: { count: number; onConfirm: () => void }) {
  const language = useLanguage()
  const dialog = useDialog()
  const layer = useDialogLayer()

  const close = () => dialog.close(layer?.id)

  const confirm = () => {
    if (dialog.closing) return
    close()
    props.onConfirm()
  }

  return (
    <Dialog fit>
      <DialogHeader hideClose>
        <DialogTitleGroup
          title={language.plural("sidebar.selection.delete.title", props.count)}
          description={language.plural("sidebar.selection.delete.confirm", props.count)}
        />
      </DialogHeader>
      <DialogFooter>
        <Button variant="ghost" autofocus disabled={dialog.closing} onClick={close}>
          {language.t("common.cancel")}
        </Button>
        <Button variant="danger" disabled={dialog.closing} onClick={confirm}>
          {language.plural("sidebar.selection.delete.button", props.count)}
        </Button>
      </DialogFooter>
    </Dialog>
  )
}
