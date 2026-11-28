import { createStore, produce, reconcile } from "solid-js/store"
import { Predicate, Schema, SchemaGetter } from "effect"
import { batch, createEffect, createMemo, createSignal, onCleanup, onMount, untrack, type Accessor } from "solid-js"
import { useLocation } from "@solidjs/router"
import { createSimpleContext } from "@opencode/ui/context"
import { makeEventListener } from "@solid-primitives/event-listener"
import { ServerConnection, useServers } from "@/runtime/server/registry"
import { usePlatform } from "@/runtime/platform/platform"
import type { Project } from "@/runtime/server/types"
import { Persist, persisted, removePersisted } from "@/runtime/persistence/storage"
import { Persistence } from "@/runtime/persistence/schema"
import { TabStorage } from "@/shell/tabs/schema"
import { createScrollPersistence, type SessionScroll } from "./scroll"
import type { ClosedSideTab } from "@/runtime/plugin/closed-tabs"
import { SessionStateKey } from "@/runtime/server/scope"
import { createSessionKeyReader, ensureSessionKey, pruneSessionKeys } from "./helpers"
import { requireServerKey } from "@/shell/routes/session"
import {
  appendSessionTab,
  closeSessionTab,
  moveSessionTab,
  openSessionTab,
  paneTargetMatches,
  placeSessionTabs,
  previewSessionTab,
  type SessionPane,
  type SessionTabs,
  type SessionTabState,
} from "./session-tabs"
import {
  createLayoutIntentState,
  navigationPending,
  selectNavigationIntent,
  selectPaneTarget,
  transitionLayoutIntent,
  type LayoutIntentEffect,
  type LayoutIntentEvent,
} from "./intent-machine"
import {
  canPruneSessions,
  INITIAL_SCOPED_SESSION_STATE,
  selectActiveSessionKey,
  transitionScopedSession,
  type ScopedSessionEffect,
  type ScopedSessionEvent,
} from "./scoped-machine"

const DEFAULT_SIDEBAR_WIDTH = 344

const DEFAULT_FILE_TREE_WIDTH = 200

const DEFAULT_SESSION_WIDTH = 600

const DEFAULT_DOCK_HEIGHT = 280

export type LocalProject = Partial<Project> & { worktree: string }

export type HomeProjectSelection = typeof layoutSchema.Type.home.selection

export type TabRegions = {
  sideOpened: Accessor<boolean>
  setSideOpened(opened: boolean): void
  bottomOpened: Accessor<boolean>
  setBottomOpened(opened: boolean): void
  sessionWidth: Accessor<number | undefined>
  setSessionWidth(width: number): void
  bottomHeight: Accessor<number | undefined>
  setBottomHeight(height: number): void
  splitRatio: Accessor<number | undefined>
  setSplitRatio(ratio: number): void
}

export type LayoutRoute =
  | { type: "home" }
  | { type: "automations" }
  | { type: "settings" }
  | { type: "connect" }
  | { type: "components" }
  | { type: "draft"; draftID: string }
  | { type: "session"; sessionId: string; server: ServerConnection.Key }

export const currentRoute = (pathname: string, search: string): LayoutRoute => {
  const parts = pathname.split("/").filter(Boolean)

  if (parts.length === 0) return { type: "home" }

  if (parts[0] === "automations") return { type: "automations" }

  if (parts[0] === "settings") return { type: "settings" }

  if (parts[0] === "connect") return { type: "connect" }

  if (parts[0] === "components") return { type: "components" }

  if (parts[0] === "new-session") {
    const draftID = new URLSearchParams(search).get("draftId")

    if (!draftID) return { type: "home" }

    return { type: "draft", draftID }
  }

  if (parts[0] === "server" && parts[2] === "session" && parts[3]) {
    return {
      type: "session",
      sessionId: parts[3],
      server: requireServerKey(parts[1]),
    }
  }

  throw new Error("Unrecognised route!")
}

export const useCurrentRoute = () => {
  const location = useLocation()

  return createMemo(() => currentRoute(location.pathname, location.search))
}

const sessionTabsSchema = Persistence.struct({
  all: Persistence.array(Schema.String),
  active: Persistence.optional(Schema.String),
  panes: Persistence.optional(Persistence.record(Schema.Literals(["split", "bottom"]))),
  selected: Persistence.optional(
    Persistence.struct({
      side: Persistence.optional(Schema.String),
      split: Persistence.optional(Schema.String),
      bottom: Persistence.optional(Schema.String),
    }),
  ),
})

const closedTabSchema = Schema.Struct({
  key: Schema.String,
  title: Schema.String,
  icon: Schema.optional(Schema.String),
  file: Schema.optional(Schema.String),
  detail: Schema.optional(Schema.String),
  data: Schema.optional(Schema.String),
  pane: Schema.optional(Schema.Literals(["side", "split", "bottom"])),
  index: Schema.optional(Schema.Int.check(Schema.isGreaterThanOrEqualTo(0))),
  closed: Schema.Finite,
})

export const timelineScrollSchema = Schema.Struct({
  rowKey: Schema.String,
  offsetPx: Schema.Finite,
  following: Schema.Boolean,
})

export type TimelineScroll = typeof timelineScrollSchema.Type

const sessionViewSchema = Persistence.struct({
  scroll: Persistence.record(Schema.Struct({ x: Schema.Finite, y: Schema.Finite })),
  // Side tabs the user closed, newest first, for the new tab view's "Recently closed".
  closed: Persistence.optional(Persistence.array(closedTabSchema)),
  // Review state from before plugins. A plugin copies each session's entry out once; nothing writes these
  // any more, and they stay so layout rewrites cannot drop a session's entry before it is copied.
  reviewOpen: Schema.optional(Persistence.array(Schema.String)),
  reviewMode: Schema.optional(Schema.Literals(["git", "branch", "turn"])),
  reviewFile: Schema.optional(Schema.String),
  // Chat timeline scroll position, persisted when the user leaves a session and restored on return.
  timelineScroll: Schema.optional(timelineScrollSchema),
})

export const layoutSchema = Persistence.struct({
  sidebar: Persistence.struct({
    opened: Schema.Boolean,
    width: Schema.Finite,
    workspaces: Persistence.record(Schema.Boolean),
    workspacesDefault: Schema.Boolean,
  }),
  // The dock and side region state moved to per-tab regions; these fields stay so stored layouts keep decoding.
  terminal: Persistence.struct({ height: Schema.Finite, opened: Schema.Boolean }),
  review: Persistence.struct({
    panelOpened: Schema.Boolean,
    // Owned by the review plugin, which copies it out once; kept so layout rewrites cannot drop it first.
    diffStyle: Schema.optional(Schema.Literals(["unified", "split"])),
  }),
  fileTree: Persistence.struct({
    opened: Schema.Boolean,
    width: Schema.Finite,
    // The file plugin owns the tree's tab now. The stored field stays so the migration below
    // keeps telling current layouts from ones saved before the tab existed.
    tab: Schema.Literals(["changes", "all"]),
  }),
  session: Persistence.struct({ width: Schema.Finite }),
  // The side region's width per panel (`${plugin}:${panel id}`) that sizes itself, app-wide.
  panelWidths: Schema.optional(Persistence.record(Schema.Finite)),
  mobileSidebar: Persistence.struct({ opened: Schema.Boolean }),
  sessionTabs: Persistence.record(Persistence.fallback(sessionTabsSchema, () => ({ all: [] }))),
  sessionView: Persistence.record(Persistence.fallback(sessionViewSchema, () => ({ scroll: {} }))),
  home: Persistence.struct({
    selection: Persistence.struct({
      server: Schema.optional(TabStorage.ServerKey),
      directory: Schema.optional(Schema.String),
    }),
  }),
})

export const layoutPersistence = Persistence.migrate(
  layoutSchema,
  Persistence.legacy({
    sidebar: Persistence.optional(
      Persistence.legacy({
        workspaces: Persistence.optional(Schema.Union([Schema.Boolean, Schema.Record(Schema.String, Schema.Boolean)])),
        workspacesDefault: Persistence.optional(Schema.Boolean),
      }),
    ),
    review: Persistence.optional(Persistence.legacy({ panelOpened: Persistence.optional(Schema.Boolean) })),
    fileTree: Persistence.optional(
      Persistence.legacy({
        opened: Persistence.optional(Schema.Boolean),
        width: Persistence.optional(Schema.Finite),
        tab: Persistence.optional(Schema.Literals(["changes", "all"])),
      }),
    ),
    sessionTabs: layoutSchema.fields.sessionTabs,
    sessionView: layoutSchema.fields.sessionView,
  }).pipe(
    Schema.decode({
      decode: SchemaGetter.transform((value) => ({
        ...value,
        sidebar: Predicate.isBoolean(value.sidebar?.workspaces)
          ? { ...value.sidebar, workspaces: {}, workspacesDefault: value.sidebar.workspaces }
          : value.sidebar,
        // Only an existing review section inherits the old file-tree panel flag.
        review: value.review
          ? { ...value.review, panelOpened: value.review.panelOpened ?? value.fileTree?.opened }
          : value.review,
        fileTree:
          value.fileTree && !value.fileTree.tab
            ? {
                ...value.fileTree,
                opened: true,
                width: value.fileTree.width === 260 ? DEFAULT_FILE_TREE_WIDTH : value.fileTree.width,
                tab: "changes" as const,
              }
            : value.fileTree,
        sessionTabs: Object.fromEntries(
          Object.entries(value.sessionTabs)
            .filter(([key]) => SessionStateKey.is(key))
            .map(([key, tabs]) => [key, { ...tabs, all: [...new Set(tabs.all)] }]),
        ),
        sessionView: Object.fromEntries(Object.entries(value.sessionView).filter(([key]) => SessionStateKey.is(key))),
      })),
      encode: SchemaGetter.transform((value) => value),
    }),
  ),
)

export function initialLayout(server?: ServerConnection.Key): typeof layoutSchema.Type {
  return {
    sidebar: { opened: false, width: DEFAULT_SIDEBAR_WIDTH, workspaces: {}, workspacesDefault: false },
    terminal: { height: DEFAULT_DOCK_HEIGHT, opened: false },
    review: { panelOpened: false },
    fileTree: { opened: false, width: DEFAULT_FILE_TREE_WIDTH, tab: "changes" },
    session: { width: DEFAULT_SESSION_WIDTH },
    mobileSidebar: { opened: false },
    sessionTabs: {},
    sessionView: {},
    home: { selection: server ? { server } : {} },
  }
}

export const { use: useLayout, provider: LayoutProvider } = createSimpleContext({
  name: "Layout",
  gate: false,
  /**
   * `open`: whether a layout key's session is open in a shell tab, from whoever mounts the provider under the shell
   * tabs. Undefined until those are known: the layout then forgets no session's state, as any may be an open one.
   */
  init: (props: { open: Accessor<((key: string) => boolean) | undefined> }) => {
    const servers = useServers()
    const platform = usePlatform()

    const [store, setStore, _, ready] = persisted(
      { ...Persist.global("layout"), previousKey: "layout.v6" },
      layoutPersistence,
      initialLayout(servers.list[0] ? ServerConnection.key(servers.list[0]) : undefined),
    )

    const [ephemeral, setEphemeral] = createStore<{
      sessionTabPreview: Record<string, string | undefined>
    }>({
      sessionTabPreview: {},
    })

    const route = useCurrentRoute()

    // One-shot work a shortcut or a pane's "+" menu leaves for the screen or tab it opens.
    const [intentState, setIntentState] = createSignal(createLayoutIntentState())
    let navTimer: ReturnType<typeof setTimeout> | undefined
    const paneTimers = new Map<string, ReturnType<typeof setTimeout>>()

    const dispatchIntent = (event: LayoutIntentEvent) => {
      const result = transitionLayoutIntent(untrack(intentState), event)
      setIntentState(result.state)
      result.effects.forEach(runIntentEffect)
    }

    // Whether `target`, mounting now, has a pending intent of `kind`; taking it clears it.
    const takeIntent = (kind: "home-search" | "draft-project-search", target: LayoutRoute) => {
      const intent = selectNavigationIntent(untrack(intentState), kind, target)

      if (!intent) return false
      dispatchIntent({ type: "navigation.taken", attempt: intent.attempt })

      return true
    }

    const runIntentEffect = (effect: LayoutIntentEffect) => {
      if (effect.type === "nav-timer.clear" || effect.type === "nav-timer.start") {
        clearTimeout(navTimer)
        navTimer =
          effect.type === "nav-timer.start"
            ? setTimeout(
                () => dispatchIntent({ type: "navigation.expired", attempt: effect.attempt }),
                effect.timeoutMs,
              )
            : undefined

        return
      }

      if (effect.type === "pane-timer.clear") {
        effect.sessions.forEach((session) => {
          clearTimeout(paneTimers.get(session))
          paneTimers.delete(session)
        })

        return
      }

      clearTimeout(paneTimers.get(effect.session))
      paneTimers.set(
        effect.session,
        setTimeout(() => {
          paneTimers.delete(effect.session)
          dispatchIntent({ type: "pane.expired", session: effect.session, attempt: effect.attempt })
        }, effect.timeoutMs),
      )
    }

    // Follows the route only while a shortcut's intent waits for one.
    createEffect(() => {
      if (!navigationPending(intentState())) return
      const current = route()
      untrack(() => dispatchIntent({ type: "route.synced", route: current }))
    })
    onCleanup(() => dispatchIntent({ type: "disposed" }))

    /** Writes a session's strip and selection, carrying pane placement over from the stored strip. */
    const writeTabs = (session: string, next: SessionTabs, preview?: { value: string | undefined }) =>
      untrack(() => {
        const previous = store.sessionTabs[session] ?? { all: [] }
        const target = selectPaneTarget(intentState(), session)
        const placed = placeSessionTabs(previous, next, target)

        batch(() => {
          setStore("sessionTabs", session, {
            all: placed.all,
            active: placed.active,
            panes: placed.panes,
            selected: placed.selected,
          })

          if (preview) setEphemeral("sessionTabPreview", session, preview.value)

          // A tab that opens again leaves "Recently closed".
          const closed = store.sessionView[session]?.closed

          if (closed?.some((entry) => placed.all.includes(entry.key)))
            setStore(
              "sessionView",
              session,
              "closed",
              closed.filter((entry) => !placed.all.includes(entry.key)),
            )
        })

        if (target && placed.all.some((tab) => !previous.all.includes(tab) && paneTargetMatches(target, tab)))
          dispatchIntent({ type: "pane.consumed", session, attempt: target.attempt })
      })

    const tabState = (session: string): SessionTabState => ({
      tabs: store.sessionTabs[session] ?? { all: [] },
      preview: ephemeral.sessionTabPreview[session],
    })

    const applyTabs = (session: string, next: SessionTabState) => writeTabs(session, next.tabs, { value: next.preview })

    // Names of other session-scoped stores, e.g. plugin storage, so pruning drops them with the layout state.
    const [scoped, setScoped, , scopedReady] = persisted(
      Persist.global("layout.scoped"),
      Persistence.array(Schema.String),
      [],
    )

    const MAX_SESSION_KEYS = 50

    // When each session key was last used.
    const used = new Map<string, number>()

    const [scopedState, setScopedState] = createSignal(INITIAL_SCOPED_SESSION_STATE)

    // Pruning reads the layout store, so a touch from inside a memo must not subscribe to it.
    const dispatchScoped = (event: ScopedSessionEvent) =>
      untrack(() => {
        const result = transitionScopedSession(scopedState(), event)
        setScopedState(result.state)
        result.effects.forEach(runScopedEffect)
      })

    const runScopedEffect = (effect: ScopedSessionEffect) => {
      if (effect.type === "session.prune") return prune(effect.keep)
      setScoped((names) => {
        const missing = effect.names.filter((name) => !names.includes(name))

        return missing.length ? [...names, ...missing] : names
      })
    }

    const dropSessionState = (keys: string[]) => {
      const names = ["prompt", "file-view", ...scoped]

      for (const key of keys) {
        const scope = SessionStateKey.scope(key)
        const parts = SessionStateKey.route(key).split("/")
        const dir = parts[0]
        const session = parts[1]

        if (!dir) continue

        for (const entry of names) {
          const target = session
            ? Persist.serverSession(scope, dir, session, entry)
            : Persist.serverWorkspace(scope, dir, entry)

          void removePersisted(target, platform)
        }
      }
    }

    function prune(keep?: string) {
      if (!canPruneSessions(untrack(scopedState))) return
      const open = untrack(props.open)

      // Which sessions are open is not known: any stored session may be one, so none is forgotten.
      if (!open) return

      const drop = pruneSessionKeys({
        keep,
        max: MAX_SESSION_KEYS,
        used,
        view: Object.keys(store.sessionView),
        tabs: Object.keys(store.sessionTabs),
        open,
      })

      if (drop.length === 0) return

      setStore(
        produce((draft) => {
          for (const key of drop) {
            delete draft.sessionView[key]
            delete draft.sessionTabs[key]
          }
        }),
      )

      scroll.drop(drop)
      dropSessionState(drop)
      setEphemeral(
        "sessionTabPreview",
        produce((draft) => {
          for (const key of drop) delete draft[key]
        }),
      )

      for (const key of drop) {
        used.delete(key)
      }

      dispatchIntent({ type: "sessions.pruned", keys: drop })
    }

    function touch(sessionKey: string) {
      used.set(sessionKey, Date.now())
      dispatchScoped({ type: "touch", sessionKey })
    }

    const scroll = createScrollPersistence({
      debounceMs: 250,
      getSnapshot: (sessionKey) => store.sessionView[sessionKey]?.scroll,
      onFlush: (sessionKey, next) => {
        const current = store.sessionView[sessionKey]
        const keep = selectActiveSessionKey(untrack(scopedState)) ?? sessionKey

        if (!current) {
          setStore("sessionView", sessionKey, { scroll: next })
          prune(keep)

          return
        }

        setStore("sessionView", sessionKey, "scroll", (prev) => ({ ...prev, ...next }))
        prune(keep)
      },
    })

    const ensureKey = (key: string) => ensureSessionKey(key, touch, (sessionKey) => scroll.seed(sessionKey))

    // The first prune waits for the shell tabs as well as the stored layout: it runs once the open sessions are known.
    createEffect(() => {
      if (ready() && scopedReady() && props.open()) untrack(() => dispatchScoped({ type: "hydrated" }))
    })
    onCleanup(() => dispatchScoped({ type: "disposed" }))

    onMount(() => {
      const flush = () => batch(() => scroll.flushAll())

      const handleVisibility = () => {
        if (document.visibilityState !== "hidden") return
        flush()
      }

      makeEventListener(window, "pagehide", flush)
      makeEventListener(document, "visibilitychange", handleVisibility)

      onCleanup(() => {
        scroll.dispose()
      })
    })

    return {
      route,
      ready,
      home: {
        selection: createMemo(() => store.home.selection),
        setSelection(selection: HomeProjectSelection) {
          setStore("home", "selection", reconcile(selection))
        },
        /** Opening Home with its shortcut focuses session search, so typing filters immediately. */
        searchFocus: {
          request() {
            dispatchIntent({ type: "home-search.requested", currentRoute: untrack(route) })
          },
          take() {
            return takeIntent("home-search", { type: "home" })
          },
        },
      },
      draft: {
        /** Search projects outside a draft opens a new draft, which then opens its project picker. */
        projectSearch: {
          request(draftID: string) {
            dispatchIntent({ type: "draft-search.requested", draftID, currentRoute: untrack(route) })
          },
          take(draftID: string) {
            return takeIntent("draft-project-search", { type: "draft", draftID })
          },
        },
      },
      sessionState: {
        /** Records a session-scoped store, so pruning a session's layout state drops it too. */
        track(name: string) {
          dispatchScoped({ type: "track", name })
        },
      },
      session: {
        width: createMemo(() => store.session?.width ?? DEFAULT_SESSION_WIDTH),
        resize(width: number) {
          if (!store.session) {
            setStore("session", { width })

            return
          }

          setStore("session", "width", width)
        },
      },
      /** The side region's width while a panel that sizes itself shows, keyed `${plugin}:${panel id}`. */
      panelWidth: {
        get: (panel: string) => store.panelWidths?.[panel],
        set(panel: string, width: number) {
          // A plugin passes this width; a non-finite one would fail the stored layout's decode.
          if (!Number.isFinite(width)) return

          if (!store.panelWidths) {
            setStore("panelWidths", { [panel]: width })

            return
          }

          setStore("panelWidths", panel, width)
        },
      },
      mobileSidebar: {
        opened: createMemo(() => store.mobileSidebar?.opened ?? false),
        hide() {
          setStore("mobileSidebar", "opened", false)
        },
        toggle() {
          setStore("mobileSidebar", "opened", (x) => !x)
        },
      },
      /** Chat timeline scroll position for any session, keyed by session key. */
      timelineScroll: {
        get(sessionKey: string) {
          return store.sessionView[sessionKey]?.timelineScroll
        },
        set(sessionKey: string, value: TimelineScroll) {
          used.set(sessionKey, Date.now())

          if (!store.sessionView[sessionKey]) {
            setStore("sessionView", sessionKey, { scroll: {}, timelineScroll: value })
            prune(selectActiveSessionKey(untrack(scopedState)) ?? sessionKey)

            return
          }

          setStore("sessionView", sessionKey, "timelineScroll", value)
        },
      },
      /** The side region of a shell tab, and the session panel width beside it. */
      view(sessionKey: string | Accessor<string>, regions: TabRegions) {
        const key = createSessionKeyReader(sessionKey, ensureKey)

        return {
          scroll(tab: string) {
            return scroll.scroll(key(), tab)
          },
          setScroll(tab: string, pos: SessionScroll) {
            scroll.setScroll(key(), tab, pos)
          },
          side: {
            opened: regions.sideOpened,
            toggle() {
              regions.setSideOpened(!regions.sideOpened())
            },
          },
          /** The pane under the session and the side region, shown while it holds tabs and the user has not hidden it. */
          bottom: {
            opened: regions.bottomOpened,
            setOpened: regions.setBottomOpened,
            height: createMemo(() => regions.bottomHeight() ?? DEFAULT_DOCK_HEIGHT),
            resize: regions.setBottomHeight,
          },
          /** The share of the side region's height the side pane takes while a pane is split below it. */
          split: {
            ratio: createMemo(() => regions.splitRatio() ?? 0.5),
            resize: regions.setSplitRatio,
          },
          session: {
            width: createMemo(() => regions.sessionWidth() ?? DEFAULT_SESSION_WIDTH),
            /** The user has dragged the divider, so the width is theirs rather than the default. */
            resized: createMemo(() => regions.sessionWidth() !== undefined),
            resize: regions.setSessionWidth,
          },
        }
      },
      /** Side panel tabs for any session key, mounted or not. Reads are reactive. */
      panel: {
        state(session: string) {
          return store.sessionTabs[session] ?? { all: [] }
        },
        open(session: string, tab: string, launchers?: ReadonlySet<string>, first?: boolean) {
          applyTabs(session, openSessionTab(tabState(session), tab, launchers, first))
        },
        preview(session: string, tab: string, launchers?: ReadonlySet<string>) {
          applyTabs(session, previewSessionTab(tabState(session), tab, launchers))
        },
        /** Adds a tab without selecting it or touching the preview: after `after` when given and stored, else at the end. */
        append(session: string, tab: string, after?: string) {
          const current = store.sessionTabs[session] ?? { all: [] }
          const next = appendSessionTab(current, tab, after)

          if (next !== current) writeTabs(session, next)
        },
        focus(session: string, tab: string) {
          writeTabs(session, { ...(store.sessionTabs[session] ?? { all: [] }), active: tab })
        },
        close(session: string, tab: string) {
          const current = store.sessionTabs[session]

          if (!current) return
          applyTabs(session, closeSessionTab(tabState(session), tab))
        },
        /**
         * Replaces `to`'s strip, panes, selection, preview tab and scroll offsets with copies of `from`'s, keeping
         * `from`; a key with nothing stored copies as empty. `to` counts as just used, then pruning runs as for any new
         * key.
         */
        copy(from: string, to: string) {
          const current = store.sessionTabs[from]
          used.set(to, Date.now())
          batch(() => {
            scroll.flush(from)
            setStore("sessionTabs", to, {
              all: [...(current?.all ?? [])],
              active: current?.active,
              panes: current?.panes ? { ...current.panes } : undefined,
              selected: current?.selected ? { ...current.selected } : undefined,
            })
            setEphemeral("sessionTabPreview", to, ephemeral.sessionTabPreview[from])
            scroll.drop([to])
            setStore("sessionView", to, {
              closed: store.sessionView[from]?.closed?.map((entry) => ({ ...entry })),
              scroll: Object.fromEntries(
                Object.entries(store.sessionView[from]?.scroll ?? {}).map(([key, value]) => [
                  key,
                  { x: value.x, y: value.y },
                ]),
              ),
            })
            prune(selectActiveSessionKey(untrack(scopedState)) ?? to)
          })
        },
        /** The side tabs closed in a session, newest first. Reactive. */
        closed(session: string): readonly ClosedSideTab[] {
          return store.sessionView[session]?.closed ?? []
        },
        setClosed(session: string, entries: readonly ClosedSideTab[]) {
          used.set(session, Date.now())

          if (store.sessionView[session]) return setStore("sessionView", session, "closed", [...entries])
          setStore("sessionView", session, { scroll: {}, closed: [...entries] })
          prune(selectActiveSessionKey(untrack(scopedState)) ?? session)
        },
        scroll(session: string, tab: string) {
          return scroll.scroll(session, tab)
        },
        setScroll(session: string, tab: string, pos: SessionScroll) {
          scroll.setScroll(session, tab, pos)
        },
      },
      tabs(sessionKey: string | Accessor<string>) {
        const key = createSessionKeyReader(sessionKey, ensureKey)
        const tabs = createMemo(() => store.sessionTabs[key()] ?? { all: [] })

        return {
          tabs,
          active: createMemo(() => tabs().active),
          all: createMemo(() => tabs().all),
          preview: createMemo(() => ephemeral.sessionTabPreview[key()]),
          setActive(tab: string | undefined) {
            const session = key()
            writeTabs(session, { ...(store.sessionTabs[session] ?? { all: [] }), active: tab })
          },
          setAll(all: string[]) {
            const session = key()
            const preview = untrack(() => ephemeral.sessionTabPreview[session])
            writeTabs(
              session,
              { ...(store.sessionTabs[session] ?? { all: [] }), all },
              preview && !all.includes(preview) ? { value: undefined } : undefined,
            )
          },
          /** Rewrites every stored key, the selected tab and the preview together; keys that collapse into one dedupe. */
          remap(rewrite: (tab: string) => string) {
            const session = key()
            const current = store.sessionTabs[session]

            if (!current) return
            const all = Array.from(new Set(current.all.map(rewrite)))
            const active = current.active === undefined ? undefined : rewrite(current.active)
            const preview = ephemeral.sessionTabPreview[session]
            // A preview that collapses into a kept tab becomes that kept tab: kept wins.
            const kept = new Set(current.all.filter((tab) => tab !== preview).map(rewrite))
            const renamed = preview === undefined ? undefined : rewrite(preview)
            const nextPreview = renamed !== undefined && kept.has(renamed) ? undefined : renamed
            const changed = all.length !== current.all.length || all.some((tab, index) => tab !== current.all[index])

            if (!changed && active === current.active && nextPreview === preview) return

            const panes = current.panes
              ? Object.fromEntries(Object.entries(current.panes).map(([tab, pane]) => [rewrite(tab), pane]))
              : undefined

            const selected = current.selected
              ? Object.fromEntries(
                  Object.entries(current.selected).flatMap(([pane, tab]) => (tab ? [[pane, rewrite(tab)]] : [])),
                )
              : undefined

            batch(() => {
              setStore("sessionTabs", session, { all, active, panes, selected })
              setEphemeral("sessionTabPreview", session, nextPreview)
            })
          },
          async open(tab: string) {
            const session = key()
            applyTabs(session, openSessionTab(tabState(session), tab))
          },
          previewTab(tab: string) {
            const session = key()
            applyTabs(session, previewSessionTab(tabState(session), tab))
          },
          close(tab: string) {
            const session = key()

            if (!store.sessionTabs[session]) return
            applyTabs(session, closeSessionTab(tabState(session), tab))
          },
          /** Moves a stored tab into `pane` before the tab `before`, or to the pane's end, and selects it. */
          move(tab: string, pane: SessionPane, before?: string) {
            const session = key()
            const current = store.sessionTabs[session]

            if (!current?.all.includes(tab)) return
            writeTabs(session, moveSessionTab(current, tab, pane, before))
          },
          /**
           * Opens the next new tab a pane's "+" menu creates in `pane`; with `plugin`, only that plugin's tab, and with
           * `index`, at that position in the strip.
           */
          target(pane: SessionPane, plugin?: string, index?: number) {
            dispatchIntent({ type: "pane.targeted", session: key(), pane, plugin, index })
          },
        }
      },
    }
  },
})
