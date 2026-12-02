import { createEffect, createMemo, onCleanup, startTransition, type JSX } from "solid-js"
import { createStore } from "solid-js/store"
import { Schema } from "effect"
import { uuid } from "@opencode/util/uuid"
import { useLanguage } from "@/runtime/i18n/language"
import { Persistence } from "@/runtime/persistence/schema"
import { Persist, persisted } from "@/runtime/persistence/storage"
import { ServerConnection, useServers } from "@/runtime/server/registry"
import { useGlobal } from "@/runtime/server/runtime"
import { useSettingsDialog } from "@/settings/command"
import { useSettings } from "@/settings/model"
import { useTabs } from "@/shell/tabs/tabs"
import type { InboxEntry } from "@/shell/titlebar/inbox-model"
import { usePins } from "@/shell/titlebar/pinned-area"
import { nextManualGroupColor, nextManualGroupNumber } from "@/shell/titlebar/tab-groups"
import {
  draftKey,
  EMPTY_FILTERS,
  navigationKey,
  type NavigationFilters,
  type NavigationKey,
  type RowKey,
} from "./contract"
import { NavigationCustomizeMenu } from "./customize-menu"
import type { NavigationGroupsStore } from "./groups"
import { NavigationList } from "./list"
import { createNavigationSource } from "./source"
import { moreStep, navigationView } from "./view"

const SessionsViewSchema = Persistence.struct({
  collapsed: Persistence.record(Schema.Boolean),
  expanded: Persistence.record(Schema.Number),
})

/**
 * New navigation's Sessions mode over real sessions: the source and view feed the list, and its actions go to the
 * production paths (tabs, pins, the shared manual groups, the Inbox's rename and delete). Collapsed sections and Show
 * more are kept per window; filters reset on reload. Runs under the Pins provider.
 */
export function NavigationSessions(props: {
  groups: NavigationGroupsStore
  onNewSession: () => void
  onSearch: () => void
  /** The shell's own sidebar buttons, shown after Search. */
  actions?: JSX.Element
}) {
  const global = useGlobal()
  const servers = useServers()
  const settings = useSettings()
  const language = useLanguage()
  const tabs = useTabs()
  const pins = usePins()
  const source = createNavigationSource()
  const moreSettings = useSettingsDialog("general")

  const [state, setState] = persisted(Persist.window("navigation.sessions"), SessionsViewSchema, {
    collapsed: {},
    expanded: {},
  })

  const [local, setLocal] = createStore<{ filters: NavigationFilters }>({ filters: EMPTY_FILTERS })

  const view = createMemo(() =>
    navigationView(
      {
        sessions: source.sessions(),
        drafts: source.drafts(),
        pins: source.pins(),
        groups: props.groups.state(),
        selected: source.selected(),
        open: source.open(),
        now: source.now(),
        servers: source.servers(),
        projects: source.projects(),
        view: { filters: local.filters, collapsed: state.collapsed, expanded: state.expanded },
      },
      settings.navigation.get(),
    ),
  )

  // Index rows already are Inbox entries; subagents and older pins are built from the loaded session.
  const entryOf = (key: NavigationKey): InboxEntry | undefined => {
    const indexed = source.inbox.byKey().get(key)

    if (indexed) return indexed

    const item = source.sessions().find((session) => session.key === key)

    const ctx = item && global.serverCtx(item.server)

    const session = item && ctx?.data.session.get(item.id)

    const conn = item && servers.visible.find((value) => ServerConnection.key(value) === item.server)

    if (!item || !ctx || !session || !conn) return

    return { key, conn, server: item.server, ctx, session, status: "ready", since: undefined }
  }

  const refOf = (key: NavigationKey) => {
    const item = source.sessions().find((session) => session.key === key)

    return item && { server: item.server, sessionId: item.id }
  }

  const open = (key: RowKey) => {
    const draft = tabs.visible.find((tab) => tab.type === "draft" && draftKey(tab.draftID) === key)

    if (draft) return tabs.select(draft)

    const entry = entryOf(key)

    if (!entry) return

    void startTransition(() => {
      // Sessions mode lists sessions, not tabs: select the session as the inbox does, without adding a tab.
      tabs.select({ type: "session", server: entry.server, sessionId: entry.session.id })
      entry.ctx.projects.touch(
        entry.ctx.projects.forSession(entry.session)?.worktree ?? entry.session.location.directory,
      )
    })
  }

  const newGroup = (key: NavigationKey) => {
    const existing = props.groups.groups()

    const number = nextManualGroupNumber(existing, (value) =>
      language.t("navigation.tabGroup.unnamed", { number: value }),
    )

    props.groups.create(
      {
        id: uuid(),
        name: language.t("navigation.tabGroup.unnamed", { number }),
        color: nextManualGroupColor(existing),
      },
      [key],
    )
  }

  return (
    <NavigationList
      view={view()}
      settings={settings.navigation.get()}
      now={source.now()}
      servers={source.servers()}
      groups={props.groups.groups()}
      loading={source.inbox.loading()}
      actions={props.actions}
      customize={
        <NavigationCustomizeMenu
          filters={local.filters}
          onFilters={(filters) => setLocal("filters", filters)}
          onMoreSettings={moreSettings}
          projects={source.projects()}
          servers={source.servers()}
        />
      }
      onOpen={open}
      onToggleSection={(id) => setState("collapsed", id, !state.collapsed[id])}
      onShowMore={(id) => {
        const section = view().sections.find((item) => item.id === id)

        if (!section) return
        setState("expanded", id, (state.expanded[id] ?? 0) + moreStep(section.kind, settings.navigation.get()))
      }}
      onNewSession={props.onNewSession}
      onSearch={props.onSearch}
      onClearFilters={() => setLocal("filters", EMPTY_FILTERS)}
      onPin={(key, pinned) => {
        const ref = refOf(key)

        if (!ref) return

        if (pinned) return pins.pin(ref)
        pins.unpin(ref)
      }}
      onAssignGroup={(key, group) => props.groups.assign(key, group)}
      onNewGroup={newGroup}
      onRename={(key, title) => {
        const entry = entryOf(key)

        if (entry) void source.inbox.rename(entry, title)
      }}
      onDelete={(key) => {
        const entry = entryOf(key)

        if (entry) void source.inbox.remove(entry)
      }}
      onCloseDraft={(key) => {
        const index = tabs.store.findIndex((tab) => tab.type === "draft" && draftKey(tab.draftID) === key)

        if (index !== -1) tabs.closeTab(index)
      }}
    />
  )
}

/** Drops deleted sessions from the manual groups: on `session.deleted`, and for sessions a server reports missing. */
export function createNavigationGroupsPrune(groups: NavigationGroupsStore) {
  const global = useGlobal()
  const servers = useServers()
  const settings = useSettings()

  createEffect(() => {
    if (!settings.general.newNavigation()) return

    servers.visible.forEach((conn) => {
      const server = ServerConnection.key(conn)

      const data = global.serverCtx(server)?.data

      if (!data) return
      onCleanup(
        data.on("session.deleted", (event) => {
          const deleted = navigationKey(server, event.data.sessionID)

          groups.prune((key) => key !== deleted)
        }),
      )
    })
  })

  createEffect(() => {
    if (!settings.general.newNavigation() || !groups.ready()) return

    groups.prune((key) => {
      const parts = key.split("\0")

      return !global.serverCtx(ServerConnection.Key.make(parts[0] ?? ""))?.data.session.missing(parts[1] ?? "")
    })
  })
}
