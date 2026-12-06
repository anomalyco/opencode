import {
  batch,
  createComputed,
  createEffect,
  createMemo,
  createSignal,
  getOwner,
  on,
  onCleanup,
  runWithOwner,
  untrack,
  type Accessor,
} from "solid-js"
import { createStore, produce, type Store } from "solid-js/store"
import type { Schema } from "effect"
import { useDialog } from "@opencode/ui/context/dialog"
import { useTheme } from "@opencode/ui/theme/context"
import { toaster } from "@opencode/ui/toast"
import { writeClipboard } from "@opencode/session-ui/copy"
import { base64Encode } from "@opencode/util/encode"
import { uuid } from "@opencode/util/uuid"
import {
  type App,
  type Layout,
  type MountedSession,
  type NotifyOptions,
  type NotifyResult,
  type PanelSidebar,
  type PanelState,
  type ServerRef,
  type SessionRef,
  type SessionScreen,
  type ShellTab,
  type Storage,
  type StorageScope,
  type Tabs,
} from "@opencode/plugin/gui"
import { BuiltinPanel, BuiltinPromptGate, type BuiltinOpenOptions, type BuiltinStoreFrom, type BuiltinStoreOptions } from "@opencode/plugin/gui/builtin"
import { usePlatform } from "@/runtime/platform/platform"
import { startDragOut } from "@/runtime/platform/drag-out"
import { same } from "@/runtime/persistence/equality"
import { Persist, persisted, removePersisted } from "@/runtime/persistence/storage"
import { useGlobal, type ServerCtx } from "@/runtime/server/runtime"
import { ServerConnection, useServers } from "@/runtime/server/registry"
import { isServerIncompatible } from "@/runtime/server/health-machine"
import { useDirectoryPicker } from "@/workspaces/selection/picker"
import { SessionRouteKey, SessionStateKey, type ServerScope } from "@/runtime/server/scope"
import { findSessionTab, sessionRegionKey, tabKey, useTabs, type Tab } from "@/shell/tabs/tabs"
import { openNotificationSession } from "@/shell/notifications/notification"
import { playSoundById } from "@/shell/notifications/sound"
import { showToast } from "@/shell/notifications/toast"
import { useCurrentRoute, useLayout } from "@/shell/state/layout"
import { sessionPaneTab, sessionTabPane, type SessionPane } from "@/shell/state/session-tabs"
import { terminalFontFamily, useSettings } from "@/settings/model"
import { useSettingsSurface } from "@/settings/surface"
import { fitsSidePane } from "@/session/session-panel-width"
import { formatKeybindParts, useCommand } from "@/shell/commands/command"
import { createMediaQuery } from "@solid-primitives/media"
import { useIsRouting, useLocation } from "@solidjs/router"
import { useLanguage } from "@/runtime/i18n/language"
import {
  createHostApiAttachState,
  selectAttachAttempt,
  selectAttached,
  selectDraining,
  transitionHostApiAttach,
  type HostApiAttachEvent,
} from "./attach-machine"
import { closedEntry, createClosedTabs } from "./closed-tabs"
import { panelsMoving } from "@/shell/panel-motion"
import { createEmbeds } from "./embeds"
import {
  createMobileViewState,
  createProjectRequestState,
  createSideRegionState,
  selectMobileView,
  selectPanelState,
  selectWaitingProjectServer,
  transitionMobileView,
  transitionProjectRequest,
  transitionSideRegion,
  type MobileViewEvent,
  type ProjectRequestEvent,
  type SideRegionEvent,
} from "./host-layout-machine"
import { usePluginHost, type HostApiFactories } from "./host"
import { createLocatedWrites } from "./located"
import { settlePromptGates } from "./prompt-gate"
import { createSessionPanelMenu } from "./panel-menu"
import type { Region } from "./panels"
import {
  deferredHandle,
  globalStoreTarget,
  persistedHandle,
  renamedFrom,
  renamedStoreName,
  storeImports,
  storeName,
} from "./stores"
import { ui } from "./ui"

type Attached = {
  sessions: Accessor<readonly SessionRef[]>
  current: Accessor<MountedSession | undefined>
  tabs: Tabs
  screen: Accessor<SessionScreen | undefined>
  scope: (server: string) => ServerScope
  /** Records a session-scoped store so layout pruning drops it with the session. */
  scoped: (name: string) => void
  layout: Omit<Layout, "narrow" | "settings" | "project" | "draft" | "command" | "stored" | "side" | "open"> & {
    open(key: string, session: SessionRef, options?: BuiltinOpenOptions): void
    stored(plugin: string, session: SessionRef): readonly string[]
    /** `width` and `resize` take the panel's host key, `${plugin}:${panel id}`. */
    side: Layout["side"]
  }
  settings: (page?: string) => void
  project: (server: string, title: string) => void
  draft: Layout["draft"]
  command: (id: string) => void
  run: (id: string) => boolean
  notify: (plugin: string, options: NotifyOptions) => Promise<NotifyResult>
  font: Accessor<string>
  mode: Accessor<"light" | "dark">
  routing: Accessor<boolean>
  path: Accessor<string>
  keybind: (command: string) => readonly string[]
  matches: (command: string, event: KeyboardEvent) => boolean
  servers: Accessor<readonly string[]>
  server: (id: string) => ServerRef | undefined
}

/**
 * HostApis the host owns. Session and layout attach once the app interface mounts; until then their reads return
 * their documented defaults and their writes wait, then apply in call order.
 */
export function createHostApis() {
  const platform = usePlatform()
  const dialog = useDialog()
  const language = useLanguage()
  // The session screen's breakpoint, negated, so no fractional width is both narrow and desktop.
  const desktop = createMediaQuery("(min-width: 768px)")
  const narrow = () => !desktop()
  const systemDark = createMediaQuery("(prefers-color-scheme: dark)")
  // A plain signal: the interface holds live functions and SDK clients, which a store would wrap in proxies.
  const [attachState, setAttachState] = createSignal(createHostApiAttachState<Attached>())
  // A memo, so readers rerun when the interface mounts or detaches, not on every queued write.
  const attached = createMemo(() => selectAttached(attachState()))
  const removed = new Set<(value: { server: string; directory: string }) => void>()
  const memory = new Map<string, ReturnType<Storage["memory"]>>()
  const current = () => attached()
  // Removals of a session's store wait for its location, as layout writes do.
  const located = createLocatedWrites()

  const dispatchAttach = (event: HostApiAttachEvent<Attached>) => {
    const next = transitionHostApiAttach(untrack(attachState), event)

    setAttachState(next.state)
    next.effects.forEach((effect) => {
      if (effect.type === "schedule.drain") return queueMicrotask(() => drain(effect.attempt))

      if (effect.type === "drop") return effect.items.forEach((item) => item.onDrop?.())

      // Promise.try runs each write synchronously and isolates a throw, such as an unlisted server, from the later ones.
      void Promise.try(() => effect.run(effect.attached)).catch((cause: unknown) => console.error("[plugin]", cause))
    })

    return next.queued
  }

  // Each step takes the next write off the queue before running it, so a throw cannot stall the writes behind it.
  const drain = (attempt: number) =>
    batch(() => {
      while (selectDraining(untrack(attachState), attempt)) dispatchAttach({ type: "drain.next", attempt })
    })

  // Runs a write now when the interface is mounted and nothing waits before it; otherwise once it mounts. Returns a
  // cancel for a write that waits; `onDrop` runs instead of the write when it is dropped.
  const write = (run: (value: Attached) => void, onDrop?: () => void) => {
    const id = dispatchAttach({ type: "write", run, onDrop })

    return () => {
      if (id !== undefined) dispatchAttach({ type: "cancel", id })
    }
  }

  // Writes still waiting when the plugin root goes away are dropped.
  if (getOwner()) onCleanup(() => dispatchAttach({ type: "disposed" }))

  const embeds = createEmbeds({
    bridge: platform.plugins,
    zoom: () => platform.webviewZoom?.() ?? 1,
    dialog: () => !!dialog.active,
    moving: panelsMoving,
  })

  // A server or session store's key needs the server's scope, which the mounted interface provides.
  const target = (
    plugin: string,
    key: string,
    scope: Exclude<StorageScope, "global">,
    from: BuiltinStoreFrom | readonly BuiltinStoreFrom[] | undefined,
    builtin: boolean,
    connected: Attached,
  ) => {
    const name = storeName(plugin, key)
    const renamed = renamedStoreName(plugin, key)
    // Only a built-in stored values before the rename.
    const older = (at: { readonly storage?: string; readonly key: string }) => (builtin ? [renamedFrom(at)] : [])

    if ("session" in scope) {
      const location = scope.session.location

      if (!location) throw new Error("Session storage requires a session location")
      // Pruning a session drops its value under both names.
      connected.scoped(name)
      connected.scoped(renamed)
      const server = connected.scope(scope.session.server.id)
      const directory = base64Encode(location.directory)
      const session = SessionStateKey.from(server, SessionRouteKey.fromRoute(directory, scope.session.id))
      const at = (store: string) => Persist.serverSession(server, directory, scope.session.id, store)

      return { ...at(name), copyFrom: [...older(at(renamed)), ...storeImports(from, session)] }
    }

    const server = connected.scope(scope.server)
    const directory = scope.directory

    const at = (store: string) =>
      directory === undefined
        ? Persist.serverGlobal(server, store)
        : Persist.serverWorkspace(server, base64Encode(directory), store)

    return { ...at(name), copyFrom: [...older(at(renamed)), ...storeImports(from)] }
  }

  const apis: HostApiFactories = {
    storage: (plugin, owner, _context, _register, builtin) => ({
      store<S extends Schema.ConstraintCodec<object, unknown>>(key: string, options: BuiltinStoreOptions<S>) {
        const open = (at: Parameters<typeof persisted>[0]) => {
          const pair = persisted(at, options.schema, options.initial, platform)

          return persistedHandle({ store: pair[0], set: pair[1], init: pair[3].promise })
        }

        const scope = options.scope

        // Persistence owns effects and resources; code after an await in setup has no owner.
        return runWithOwner(getOwner() ?? owner, () => {
          if (!scope || scope === "global") return open(globalStoreTarget(plugin, key, options.from, builtin))

          const scoped = (connected: Attached | undefined) =>
            connected && open(target(plugin, key, scope, options.from, builtin, connected))

          // A server store opens once the interface mounts. A session store also waits for the session's location, and
          // opens again in a new directory; the store a run opened disposes with the next run.
          if (!("session" in scope)) return deferredHandle(createMemo(on(attached, scoped)))

          const directory = createMemo(() => scope.session.location?.directory)

          return deferredHandle(
            createMemo(
              on([attached, directory], ([connected, value]) => (value === undefined ? undefined : scoped(connected))),
            ),
          )
        })!
      },
      memory<T extends object>(key: string, options: { readonly initial: T }) {
        const name = `${plugin}.${key}`
        const existing = memory.get(name)

        if (existing) {
          // SAFETY: a memory key is one plugin's store, which that plugin always opens with the same shape.
          return existing as readonly [Store<T>, (mutation: (draft: T) => void) => void]
        }

        const [store, setStore] = createStore(options.initial)
        const value = [store, (mutation: (draft: T) => void) => setStore(produce(mutation))] as const

        memory.set(name, value)

        return value
      },
      remove(key, options) {
        const scope = options?.scope

        if (!scope || scope === "global")
          return removePersisted(globalStoreTarget(plugin, key, options?.from, builtin), platform)

        const run = (connected: Attached) =>
          removePersisted(target(plugin, key, scope, options?.from, builtin, connected), platform)

        // A session's store is found through its location: the removal waits for it, behind the session's earlier
        // held removals, as layout writes do.
        write((connected) => {
          if (!("session" in scope) || (scope.session.location && !located.pending(scope.session.key)))
            return run(connected)
          located.hold(scope.session, () => write(run))
        })
      },
    }),
    system: () => ({
      async copy(text) {
        if (platform.writeClipboardText) return platform.writeClipboardText(text)

        if (!(await writeClipboard(text))) throw new Error(language.t("common.requestFailed"))
      },
      async save(file) {
        if (platform.saveFile) return platform.saveFile({ defaultPath: file.name }, file.content)
        const url = URL.createObjectURL(new Blob([file.content], { type: "application/octet-stream" }))
        const link = document.createElement("a")
        link.href = url
        link.download = file.name
        link.click()
        URL.revokeObjectURL(url)

        return true
      },
      openExternal(url) {
        if (/^(?:https?:\/\/|mailto:)/i.test(url) && URL.canParse(url)) platform.openExternal(url)
      },
    }),
    desktop: () =>
      platform.platform === "desktop"
        ? {
            os: platform.os ?? "linux",
            zoom: () => platform.webviewZoom?.() ?? 1,
            launch: (path, app) => platform.openPath?.(path, app) ?? Promise.resolve(),
            reveal: (path) => platform.revealPath?.(path) ?? Promise.resolve(false),
            installed: (app) => platform.checkAppExists?.(app) ?? Promise.resolve(false),
            forceFocus: (enabled) => platform.setForceFocus?.(enabled) ?? Promise.resolve(),
            dragOut: (event, path) => startDragOut(platform, event, path),
            async pick(options) {
              if (options?.directory) {
                const picked = await platform.openDirectoryPickerDialog({
                  title: options.title,
                  multiple: options.multiple,
                })

                return picked === null ? [] : [picked].flat()
              }

              if (!platform.openFilePathPickerDialog) throw new Error("The file picker is unavailable")

              return (
                (await platform.openFilePathPickerDialog({
                  title: options?.title,
                  multiple: options?.multiple,
                  extensions: options?.extensions && [...options.extensions],
                })) ?? []
              )
            },
          }
        : undefined,
    app: () => ({
      name: "opencode",
      version: platform.version ?? "",
      // SAFETY: the build sets VITE_OPENCODE_CHANNEL to one of the release channels, or leaves it unset locally.
      channel: (import.meta.env.VITE_OPENCODE_CHANNEL ?? "local") as App["channel"],
      platform: platform.platform,
      packaged: platform.plugins?.packaged ?? false,
    }),
    locale: () => ({
      locale: language.intl,
      direction: language.direction,
      setDirection: language.setDirection,
    }),
    // Before the interface mounts, the default mono font and the system's color scheme.
    appearance: () => ({
      font: () => current()?.font() ?? terminalFontFamily(undefined),
      mode: () => current()?.mode() ?? (systemDark() ? "dark" : "light"),
    }),
    router: () => ({
      routing: () => current()?.routing() ?? false,
      path: () => current()?.path() ?? "",
    }),
    keybinds: () => ({
      keybind: (command) => current()?.keybind(command) ?? [],
      keys: (bind) => formatKeybindParts(bind, language.t),
      matches: (command, event) => current()?.matches(command, event) ?? false,
    }),
    servers: () => ({
      list: () => current()?.servers() ?? [],
      get: (id) => current()?.server(id),
    }),
    workspaces: (_plugin, _owner, _context, register) => ({
      on(_event, handler) {
        removed.add(handler)

        return register(() => {
          removed.delete(handler)
        })
      },
    }),
    sessions: () => ({
      list: () => current()?.sessions() ?? [],
      current: () => current()?.current(),
    }),
    // Before the interface mounts, no tabs are listed and writes wait for it.
    tabs: () => ({
      list: () => current()?.tabs.list() ?? [],
      open: (session, options) => write((value) => value.tabs.open(session, options)),
      focus: (key) => write((value) => value.tabs.focus(key)),
      move: (key, index) => write((value) => value.tabs.move(key, index)),
      close: (key) => write((value) => value.tabs.close(key)),
    }),
    toast: (_plugin, owner, _context, register) => ({
      show(options) {
        const id = showToast({
          title: options.title,
          description: options.description,
          variant: options.variant,
          icon: options.icon,
          duration: options.duration,
          persistent: options.persistent,
          actions: options.actions?.map((action) => ({
            label: action.label,
            // Promise.try isolates a throw, so the toast still closes.
            onClick: () =>
              void Promise.try(() => action.run()).catch((cause: unknown) => console.error("[plugin]", cause)),
          })),
        })

        const dismiss = () => void toaster.dismiss(id)

        // Under the plugin's root owner, so the toast closes with the plugin, not with the component that showed it.
        return { dismiss: runWithOwner(owner, () => register(dismiss)) ?? dismiss }
      },
    }),
    // The user's notification settings live in the app interface, so a notification waits for it to mount. One that
    // the plugin going away or the host dropping it ends first resolves as not shown.
    attention: (plugin, _owner, context) => ({
      notify: (options) =>
        new Promise((resolve) => {
          const skip = () => {
            context.signal.removeEventListener("abort", abort)
            resolve({ notification: false, sound: false })
          }

          const abort = () => {
            cancel()
            skip()
          }

          if (context.signal.aborted) return skip()
          context.signal.addEventListener("abort", abort, { once: true })

          const cancel = write((value) => {
            if (context.signal.aborted) return skip()
            context.signal.removeEventListener("abort", abort)
            void value.notify(plugin, options).then(resolve)
          }, skip)
        }),
    }),
    // No command is registered before the interface mounts.
    commands: () => ({ run: (id) => untrack(attached)?.run(id) ?? false }),
    screen: () => ({
      current: () => {
        const attached = current()

        return attached?.current() ? attached.screen() : undefined
      },
    }),
    // Before the interface mounts, reads return what an empty layout holds and writes wait for it.
    layout: (plugin) => ({
      narrow,
      fitsSide: () => fitsSidePane(document.querySelector("[data-pane-row]")?.getBoundingClientRect().width ?? 0),
      ready: () => current()?.layout.ready() ?? false,
      open: (key, session, options) => write((value) => value.layout.open(key, session, options)),
      close: (key, session) => write((value) => value.layout.close(key, session)),
      toggle: (key, session) => write((value) => value.layout.toggle(key, session)),
      hide: (key, session) => write((value) => value.layout.hide(key, session)),
      state: (key, session) => current()?.layout.state(key, session) ?? "closed",
      stored: (session) => current()?.layout.stored(plugin, session) ?? [],
      side: {
        opened: (session) => current()?.layout.side.opened(session) ?? false,
        toggle: (session) => write((value) => value.layout.side.toggle(session)),
        menu: () => current()?.layout.side.menu() ?? [],
        width: (panel) => current()?.layout.side.width(`${plugin}:${panel}`),
        resize: (panel, width) => write((value) => value.layout.side.resize(`${plugin}:${panel}`, width)),
      },
      sidebar: { opened: () => current()?.layout.sidebar.opened() ?? true },
      scroll: {
        get: (session, key) => current()?.layout.scroll.get(session, key),
        set: (session, key, value) => write((connected) => connected.layout.scroll.set(session, key, value)),
      },
      settings: (page) => write((value) => value.settings(page)),
      project: (server, title) => write((value) => value.project(server, title)),
      draft: (input) => write((value) => value.draft(input)),
      command: (id) => write((value) => value.command(id)),
    }),
    embeds: () => embeds,
    ui: () => ui,
  }

  return {
    apis,
    /**
     * Runs `run` now while the app interface is mounted and no write waits; otherwise after the interface's first
     * render, behind the writes made before it. The returned function cancels a run that still waits.
     */
    whenMounted: (run: () => void) => write(() => run()),
    /** Writes that wait, and writes made during the interface's first render, run after that render in call order. */
    attach(value: Attached) {
      dispatchAttach({ type: "attach", attached: value })
      const attempt = selectAttachAttempt(untrack(attachState))

      return () => void dispatchAttach({ type: "detach", attempt })
    },
    workspaceRemoved(value: { server: string; directory: string }) {
      removed.forEach((handler) => handler(value))
    },
  }
}

export type HostApis = ReturnType<typeof createHostApis>

export { PluginAttachmentProvider, usePluginAttachment } from "./attachment"

/** Builds the session and layout attachment before readiness; its `attach` connects HostApis as the routes render. */
export function createPluginAttachment(apis: HostApis) {
  const global = useGlobal()
  const tabs = useTabs()
  const layout = useLayout()
  const route = useCurrentRoute()
  const settings = useSettings()
  const surface = useSettingsSurface()
  const host = usePluginHost()
  const command = useCommand()
  const location = useLocation()
  const platform = usePlatform()
  const theme = useTheme()
  const menu = createSessionPanelMenu()
  const desktop = createMediaQuery("(min-width: 768px)")
  const narrow = () => !desktop()
  // The mounted session screen, from its first render, and its object for the session it routes once it has mounted;
  // one screen is mounted at a time.
  const [screen, setScreen] = createSignal<SessionScreen>()
  const [routedView, setRoutedView] = createSignal<Accessor<MountedSession>>()
  const refs = new Map<string, SessionRef>()

  const connection = (id: string) => global.servers.list().find((item) => ServerConnection.key(item) === id)
  const servers = useServers()

  // One ref per server id. A restarted server (e.g. an updated WSL server) gets a new controller under the same id,
  // so the ref follows the live controller instead of the one it was created with.
  const owner = getOwner()
  const serverRefs = new Map<string, ServerRef>()

  const server = (id: string): ServerRef | undefined => {
    if (!connection(id)) return
    const existing = serverRefs.get(id)

    if (existing) return existing
    const key = ServerConnection.Key.make(id)
    const first = global.serverCtx(key)

    // A server that rejected our credentials before this window used it has no controller to hand out yet.
    if (!first) return

    // The SDK types `client` and `data` as always present, so while the server signs in again the ref keeps the last
    // controller; `connected` reads the live one.
    const live = runWithOwner(owner, () =>
      createMemo<ServerCtx>((previous) => global.serverCtx(key) ?? previous, first),
    )!

    // What the app's server list already says, without a controller.
    const listed = () => connection(id) ?? live().sdk.server

    const ref: ServerRef = {
      id,
      get name() {
        return servers.label(listed()) || id
      },
      get url() {
        return live().sdk.url
      },
      get password() {
        return live().sdk.http.password
      },
      get client() {
        return live().sdk.api
      },
      get data() {
        return live().data
      },
      get local() {
        return servers.local(listed())
      },
      get builtin() {
        return ServerConnection.builtin(listed())
      },
      get compatible() {
        return !isServerIncompatible(global.servers.health[key])
      },
      get connected() {
        return global.serverCtx(key)?.sdk.connection.status() === "connected"
      },
    }

    serverRefs.set(id, ref)

    return ref
  }

  const sessions = createMemo(() => {
    const owned = new Set(tabs.store.filter((tab) => tab.type === "session").map(tabKey))
    Array.from(refs).forEach(([key, ref]) => {
      if (!owned.has(ref.tab)) refs.delete(key)
    })
    tabs.store.forEach((tab) => {
      if (tab.type !== "session") return
      const target = server(tab.server)

      if (!target) return
      Array.from(new Set([tab.sessionId, tab.routeSessionId ?? tab.sessionId])).forEach((id) => {
        const key = `${tab.server}\n${id}`

        if (refs.has(key)) return
        refs.set(key, {
          key,
          id,
          tab: tabKey(tab),
          server: target,
          get pending() {
            return target.data.session.creating(id)
          },
          get location() {
            return target.data.session.get(id)?.location
          },
        })
      })
    })

    return Array.from(refs.values())
  })

  const routed = createMemo(() => {
    const value = route()

    return value.type === "session" ? `${value.server}\n${value.sessionId}` : undefined
  })

  const current = createMemo(() => {
    const key = routed()
    const view = routedView()?.()

    return key && view?.key === key ? view : undefined
  })

  const scope = (id: string) => {
    if (!connection(id)) throw new Error(`Server ${id} is unavailable`)

    return servers.scope(ServerConnection.Key.make(id))
  }

  // The ref outlives the route that made it, so its root comes from the tab that owns it rather than its routed ID.
  const panelSessionID = (session: SessionRef) => {
    const tab = tabs.store.find((item) => tabKey(item) === session.tab)

    return tab?.type === "session" ? tab.sessionId : session.id
  }

  // The registry's scope is pure: an unlisted server's sessions (e.g. a stopped WSL server, whose tabs stay open) keep
  // their key, and no server controller starts for it. A child session the tab routes to shares its root session's
  // panels, so both go by the root's key.
  const stateKey = (session: SessionRef) => {
    const location = session.location

    if (!location) return

    return SessionStateKey.from(
      servers.scope(ServerConnection.Key.make(session.server.id)),
      SessionRouteKey.fromRoute(base64Encode(location.directory), panelSessionID(session)),
    )
  }

  // Each session's layout key, kept while its location is unknown (e.g. after the server re-authenticates).
  const stateKeys = createMemo<ReadonlyMap<string, string>>(
    (previous) =>
      new Map(
        sessions().flatMap((session) => {
          const value = stateKey(session) ?? previous.get(session.key)

          return value ? [[session.key, value] as const] : []
        }),
      ),
    new Map(),
  )

  // The strip is stored per directory, so a session that moves copies its strip to its new key: its tabs look the same
  // before and after the move. Synchronous, so no region renders the new key before the copy lands. A layout write
  // before desktop layout storage loads would stop it loading, so `lastKeys` keeps each session's first key until then.
  const lastKeys = new Map<string, string>()
  createComputed(() => {
    const next = stateKeys()
    Array.from(lastKeys.keys()).forEach((key) => {
      if (!next.has(key)) lastKeys.delete(key)
    })
    next.forEach((to, key) => {
      if (!lastKeys.has(key)) lastKeys.set(key, to)
    })

    if (!layout.ready()) return
    next.forEach((to, key) => {
      const from = lastKeys.get(key)

      if (!from || from === to) return
      layout.panel.copy(from, to)
      lastKeys.set(key, to)
    })
  })

  const shellTab = (session: SessionRef) =>
    findSessionTab(tabs.store, ServerConnection.Key.make(session.server.id), session.id)

  // The Inbox layout opens sessions without a shell tab, so state uses the key the session's tab would have.
  const regionOwner = (session: SessionRef) => {
    const tab = shellTab(session)

    return tab
      ? tabKey(tab)
      : sessionRegionKey(ServerConnection.Key.make(session.server.id), session.id)
  }

  // A side region effect is keyed by session, which may have no tab.
  const regionOwnerOf = (session: string) => {
    const index = session.indexOf("\n")

    if (index === -1) return

    return sessionRegionKey(ServerConnection.Key.make(session.slice(0, index)), session.slice(index + 1))
  }

  const sideOpened = (session: SessionRef) => !!tabs.region(regionOwner(session), "side")

  // The side and split panes show with the side region; the bottom pane until the user hides it.
  const paneOpened = (session: SessionRef, pane: SessionPane) =>
    pane === "bottom" ? tabs.region(regionOwner(session), "bottom", true) : sideOpened(session)

  // Shows the pane a stored tab landed in.
  const reveal = (session: SessionRef, value: string, key: string) =>
    tabs.setRegion(
      regionOwner(session),
      sessionTabPane(layout.panel.state(value), key) === "bottom" ? "bottom" : "side",
      true,
    )

  // The keys a session tab's sessions go by: the session it shows and the one it routes.
  const tabSessions = (tab: Tab) =>
    tab.type === "session"
      ? [`${tab.server}\n${tab.sessionId}`, `${tab.server}\n${tab.routeSessionId ?? tab.sessionId}`]
      : []

  // Who each open side region belongs to: the panel whose `Layout.toggle` opened it, or the user. Read straight from
  // the shell tabs, so a session missing from `sessions()` (e.g. while its server signs in again) keeps its owner.
  const sideRegion = { state: createSideRegionState() }

  const dispatchSide = (event: SideRegionEvent) => {
    const next = transitionSideRegion(sideRegion.state, event)

    sideRegion.state = next.state
    next.effects.forEach((effect) => {
      const tab = tabs.store.find((item) => tabSessions(item).includes(effect.session))

      tabs.setRegion(tab ? tabKey(tab) : regionOwnerOf(effect.session), "side", false)
    })
  }

  createComputed(() => {
    const opened = new Set(tabs.store.flatMap((tab) => (tabs.region(tabKey(tab), "side") ? tabSessions(tab) : [])))
    const current = route()

    // A tabless session is not in the tab store, but the region it opened lives under the key its tab would have.
    if (current.type === "session" && tabs.region(sessionRegionKey(current.server, current.sessionId), "side"))
      opened.add(`${current.server}\n${current.sessionId}`)

    untrack(() => dispatchSide({ type: "sync", opened }))
  })

  // Keys are `${plugin}:${tab id}`.
  const provider = (key: string) => {
    const plugin = key.slice(0, key.indexOf(":"))

    return host.items(BuiltinPanel).find((item) => item.plugin === plugin)
  }

  const mountedSession = (session: SessionRef) => {
    const view = current()

    return view?.key === session.key ? view : undefined
  }

  // The narrow-screen view belongs to the routed, mounted session for one routing visit, and reads as the conversation
  // once another visit starts. A view selected for a session that is not routed (e.g. a file link that opens Files on
  // another session) belongs to the next visit only when the navigation that follows routes that session.
  const [mobileState, setMobileState] = createSignal(createMobileViewState())
  let mobileTimer: ReturnType<typeof setTimeout> | undefined

  const dispatchMobile = (event: MobileViewEvent) => {
    const next = transitionMobileView(untrack(mobileState), event)

    setMobileState(next.state)
    next.effects.forEach((effect) => {
      if (effect.type === "cancel.expire") return clearTimeout(mobileTimer)
      mobileTimer = setTimeout(() => dispatchMobile({ type: "expire", attempt: effect.attempt }), effect.timeoutMs)
    })
  }

  createComputed(on(routed, (key) => dispatchMobile({ type: "route.changed", routed: key }), { defer: true }))

  const mobileView = createMemo(() => selectMobileView(mobileState(), current()?.key))

  const selectMobile = (session: SessionRef, view: string) =>
    dispatchMobile({ type: "select", session: session.key, view, routed: untrack(routed) })

  // The side tabs a mounted session lists right now, plus `adding` as if it were stored; unmounted sessions have none.
  const listed = (session: SessionRef, value: string, adding?: string) => {
    const view = mountedSession(session)
    const currentScreen = screen()

    if (!view || !currentScreen) return []
    const all = layout.panel.state(value).all
    const stored = adding && !all.includes(adding) ? [...all, adding] : all

    return untrack(() =>
      host
        .items(BuiltinPanel)
        .filter((item) => item.value.region === "side")
        .flatMap((item) => {
          const prefix = `${item.plugin}:`
          const open = stored.flatMap((key) => (key.startsWith(prefix) ? [key.slice(prefix.length)] : []))

          return item.value
            .list({
              get session() {
                return mountedSession(session) ?? view
              },
              screen: currentScreen,
              open,
            })
            .map((tab) => ({ key: `${prefix}${tab.id}`, tab }))
        }),
    )
  }

  // Writes made before a session's location is known wait for it rather than being dropped. A session's writes run in
  // call order: one made while earlier ones wait, or by one of them, joins the end.
  const located = createLocatedWrites()

  const withLocated = (session: SessionRef, run: (value: string) => void) =>
    located.hold(session, () => {
      const value = stateKey(session)

      if (value) run(value)
    })

  // Kept per session beside its strip, so the new tab view still lists them after a reload.
  const closed = createClosedTabs({
    list(session) {
      const value = stateKey(session)

      return value ? layout.panel.closed(value) : []
    },
    write(session, entries) {
      const value = stateKey(session)

      if (value) layout.panel.setClosed(value, entries)
    },
  })

  // Opens a tab in the session's located strip `value`, and records whether that opened the side region for it.
  const openAt = (
    key: string,
    session: SessionRef,
    value: string,
    options: BuiltinOpenOptions | undefined,
    via: "open" | "toggle",
  ) => {
    const wasOpen = sideOpened(session)

    batch(() => {
      place(key, session, value, options)
      dispatchSide({
        type: "panel.opened",
        session: session.key,
        key,
        via,
        placement: options?.tab ?? "open",
        wasOpen,
        nowOpen: sideOpened(session),
      })
    })
  }

  // Opening the tab a pane already selects changes no selection, so a New tab view over it would stay. The region
  // hears of the open before the write, while the pane's selection is still the one on screen, and replaces that view
  // as a tab that becomes the selection does.
  const uncover = (session: SessionRef, key: string) => {
    if (mountedSession(session)) region()?.opening(key)
  }

  const place = (key: string, session: SessionRef, value: string, options: BuiltinOpenOptions | undefined) => {
    const item = provider(key)
    const placement = options?.tab ?? "open"

    // An append adds the tab quietly: no selection, no region change, no preview replacement.
    if (placement === "append") return layout.panel.append(value, key, options?.after)

    // A select keeps the narrow-screen view, as a background open does, and shows the tab's pane too.
    if (placement === "select")
      return batch(() => {
        uncover(session, key)
        layout.panel.append(value, key, options?.after)
        layout.panel.focus(value, key)
        reveal(session, value, key)
      })
    // Lists the opened tab too, so its own fields apply before it is stored. The next preview replaces a transient tab.
    const known = listed(session, value, key)
    const transient = new Set(known.flatMap((entry) => (entry.tab.transient ? [entry.key] : [])))
    const first = known.some((entry) => entry.key === key && entry.tab.first)
    batch(() => {
      if (narrow() && !options?.background) {
        if (item?.value.mobile) selectMobile(session, `${item.plugin}:${item.value.id}`)

        // A tab its panel does not list, or a transient one, stays unstored: the open only selects the panel's view.
        if (mountedSession(session) && !known.some((entry) => entry.key === key && !entry.tab.transient)) return
      }

      uncover(session, key)

      // Pinned tabs are listed without being stored; opening one only selects it.
      if (known.some((entry) => entry.key === key && entry.tab.pinned)) layout.panel.focus(value, key)
      else if (placement === "preview") layout.panel.preview(value, key, transient)
      else layout.panel.open(value, key, transient, first)

      // A background open keeps the narrow-screen view, but its tab still shows once the window is wide.
      if (!narrow() || options?.background) reveal(session, value, key)
    })
  }

  const open = (key: string, session: SessionRef, options?: BuiltinOpenOptions) =>
    withLocated(session, (value) => openAt(key, session, value, options, "open"))

  const closeAt = (key: string, session: SessionRef, value: string) => {
    const item = provider(key)
    const tab = listed(session, value).find((entry) => entry.key === key)?.tab
    const all = layout.panel.state(value).all
    const view = mountedSession(session)
    const currentScreen = screen()

    const entry =
      view &&
      tab &&
      currentScreen &&
      item &&
      closedEntry(key, item.value, { tab, session: view, screen: currentScreen })

    if (entry) closed.push(session, entry)
    batch(() => {
      layout.panel.close(value, key)

      // Closing the last tab closes the side region, which opens with a new tab next time.
      if (all.length === 1 && all[0] === key) tabs.setRegion(regionOwner(session), "side", false)
    })

    if (view && tab && currentScreen) item?.value.close?.({ tab, session: view, screen: currentScreen })
  }

  const close = (key: string, session: SessionRef) => withLocated(session, (value) => closeAt(key, session, value))

  // The routed session's side region, which knows the fallback selection the stored state lacks.
  const [region, setRegion] = createSignal<Region>()
  // The session screen's inner sidebar preference, which its side panels share.
  const [sidebar, setSidebar] = createSignal<PanelSidebar>()

  const opened = createMemo(
    () => Array.from(new Set((region()?.entries() ?? []).flatMap((entry) => entry.tab.file ?? []))),
    [],
    { equals: same },
  )

  const state = (key: string, session: SessionRef): PanelState => {
    const value = stateKey(session)

    if (!value) return "closed"
    const panel = layout.panel.state(value)
    const mounted = mountedSession(session) ? region() : undefined
    const pane = mounted ? mounted.paneOf(key) : sessionTabPane(panel, key)
    const shown = mounted ? mounted.pane(pane).active() : sessionPaneTab(panel, pane)

    return selectPanelState({
      stored: panel.all.includes(key),
      selected: shown === key,
      covered: !!mounted?.newTab(pane),
      paneOpen: paneOpened(session, pane),
    })
  }

  const hide = (key: string, session: SessionRef) =>
    withLocated(session, (value) => {
      if (state(key, session) !== "visible") return
      const pane = mountedSession(session) ? region()?.paneOf(key) : sessionTabPane(layout.panel.state(value), key)
      tabs.setRegion(regionOwner(session), pane === "bottom" ? "bottom" : "side", false)
    })

  // An open-project request waits until its server is listed (e.g. an SSH server that just connected), for at most
  // `PROJECT_REQUEST_TTL_MS`; a newer request replaces it.
  const picker = useDirectoryPicker()
  const [projectState, setProjectState] = createSignal(createProjectRequestState())
  let projectTimer: ReturnType<typeof setTimeout> | undefined

  const listedServer = (id: string) => servers.list.find((conn) => ServerConnection.key(conn) === id)

  const dispatchProject = (event: ProjectRequestEvent) => {
    const next = transitionProjectRequest(untrack(projectState), event)

    setProjectState(next.state)
    next.effects.forEach((effect) => {
      if (effect.type === "cancel.expire") return clearTimeout(projectTimer)

      if (effect.type === "schedule.expire")
        return void (projectTimer = setTimeout(
          () => dispatchProject({ type: "expire", attempt: effect.attempt }),
          effect.timeoutMs,
        ))
      const server = untrack(() => listedServer(effect.server))

      if (!server) return
      untrack(() =>
        picker({
          server,
          title: effect.title,
          onSelect: (value) => {
            const directory = Array.isArray(value) ? value[0] : value

            if (!directory) return
            const key = ServerConnection.key(server)
            void global.serverCtx(key)?.projects.add(directory)
            void tabs.newDraft({ server: key, directory })
          },
        }),
      )
    })
  }

  createEffect(() => {
    const server = selectWaitingProjectServer(projectState())

    if (server && listedServer(server)) untrack(() => dispatchProject({ type: "server.listed", server }))
  })

  if (owner)
    onCleanup(() => {
      dispatchMobile({ type: "disposed" })
      dispatchProject({ type: "disposed" })
    })

  const toggle = (key: string, session: SessionRef) =>
    withLocated(session, (value) => {
      if (state(key, session) !== "visible") return openAt(key, session, value, undefined, "toggle")

      batch(() => {
        closeAt(key, session, value)
        dispatchSide({
          type: "panel.closed",
          session: session.key,
          key,
          empty: layout.panel.state(value).all.length === 0,
        })
      })
    })

  const setScroll = (session: SessionRef, key: string, next: { readonly x: number; readonly y: number }) =>
    withLocated(session, (value) => layout.panel.setScroll(value, key, next))

  // The tab the route shows: a session's, a draft's, or none (Home, Settings).
  const routedTab = () => {
    const value = route()

    if (value.type === "session") return findSessionTab(tabs.store, value.server, value.sessionId)

    if (value.type !== "draft") return

    return tabs.store.find((tab) => tab.type === "draft" && tab.draftID === value.draftID)
  }

  const shellTabs = createMemo((): readonly ShellTab[] => {
    const refs = new Map(sessions().map((ref) => [ref.key, ref]))
    const active = routedTab()

    return tabs.store.map((tab) => ({
      key: tabKey(tab),
      session: tab.type === "session" ? refs.get(`${tab.server}\n${tab.sessionId}`) : undefined,
      active: tab === active,
    }))
  })

  const findTab = (key: string) => tabs.store.find((tab) => tabKey(tab) === key)

  // Opens a session as the session list and the app's notifications do; an unlisted server opens nothing.
  const openSession: Tabs["open"] = (session, options) => {
    const conn = servers.list.find((item) => ServerConnection.key(item) === session.server)

    if (!conn) return
    const key = ServerConnection.key(conn)
    const shown = findSessionTab(tabs.store, key, session.id)

    // A tab that already routes the session, e.g. a subagent opened from its parent's tab, keeps its route.
    if (shown?.type === "session" && shown.routeSessionId === session.id) {
      if (options?.focus) tabs.select(shown)

      return
    }

    if (!options?.focus) return void tabs.addSessionTab({ server: key, sessionId: session.id })
    openNotificationSession(tabs, key, session.id)
  }

  const shell: Tabs = {
    list: shellTabs,
    open: openSession,
    focus(key) {
      const tab = findTab(key)

      if (tab) tabs.select(tab)
    },
    move(key, index) {
      const keys = tabs.store.map(tabKey).filter((item) => item !== key)

      if (keys.length === tabs.store.length) return
      const at = Math.min(Math.max(0, Math.trunc(index)), keys.length)
      tabs.reorder([...keys.slice(0, at), key, ...keys.slice(at)])
    },
    close(key) {
      const index = tabs.store.findIndex((tab) => tabKey(tab) === key)

      if (index !== -1) tabs.closeTab(index)
    },
  }

  // Runs a command as the palette does; a listed but disabled command does not run.
  const run = (id: string) => {
    const option = untrack(() => command.options.find((item) => item.id === id))

    if (!option?.onSelect || option.disabled) return false
    const select = option.onSelect
    void Promise.try(() => select("palette")).catch((cause: unknown) => console.error("[plugin]", cause))

    return true
  }

  // Follows the user's settings for the app's own notifications: Agent, or Errors for `error`. The coordinator shows a
  // keyed notification once across windows, and only while none of them has focus.
  const notify = async (plugin: string, options: NotifyOptions): Promise<NotifyResult> => {
    const error = options.variant === "error"

    const allowed = untrack(() => ({
      notification: error ? settings.notifications.errors() : settings.notifications.agent(),
      sound: options.sound !== false && (error ? settings.sounds.errorsEnabled() : settings.sounds.agentEnabled()),
      id: error ? settings.sounds.errors() : settings.sounds.agent(),
    }))

    const key = `plugin:${plugin}\0${options.id ?? uuid()}`
    const result = { notification: false, sound: false }
    const session = options.session

    if (session) {
      await global.sessionPreferences.ready.promise

      const root = global.serverCtx(ServerConnection.Key.make(session.server))?.data.session.root(session.id) ?? session.id

      if (
        global.sessionPreferences.muted(session.server, session.id) ||
        global.sessionPreferences.muted(session.server, root)
      )
        return result
    }

    await Promise.allSettled([
      allowed.sound &&
        global.notifications.sound(key, () => {
          result.sound = true

          return playSoundById(allowed.id)
        }),
      allowed.notification &&
        global.notifications.system(key, () => {
          result.notification = true

          return platform.notify(
            options.title,
            options.message,
            session && (() => openSession(session, { focus: true })),
          )
        }),
    ])

    return result
  }

  const mounted: Attached = {
    sessions,
    current,
    tabs: shell,
    run,
    notify,
    mode: theme.mode,
    screen,
    scope,
    scoped: layout.sessionState.track,
    project: (server, title) =>
      dispatchProject({ type: "request", server, title, listed: !!untrack(() => listedServer(server)) }),
    draft: (input) => {
      const server = servers.list.find((conn) => ServerConnection.key(conn) === input.server)

      if (server) void tabs.newDraft({ server: ServerConnection.key(server), directory: input.directory }, input.prompt)
    },
    command: (id) => void run(id),
    font: () => terminalFontFamily(settings.appearance.terminalFont()),
    routing: useIsRouting(),
    path: () => `${location.pathname}${location.search}`,
    keybind: command.keybindParts,
    matches: command.matches,
    servers: () => global.servers.list().map(ServerConnection.key),
    server,
    // SAFETY: a plugin names a page it contributed through `SettingsPage`, which settings lists as a plugin tab.
    settings: (page) => surface.open(page as Parameters<typeof surface.open>[0]),
    layout: {
      ready: layout.ready,
      open,
      close,
      toggle,
      hide,
      state,
      stored(plugin, session) {
        const value = stateKey(session)

        if (!value) return []
        const prefix = `${plugin}:`

        return layout.panel
          .state(value)
          .all.flatMap((key) => (key.startsWith(prefix) ? [key.slice(prefix.length)] : []))
      },
      side: {
        opened: sideOpened,
        toggle: (session) => tabs.setRegion(regionOwner(session), "side", !sideOpened(session)),
        menu,
        width: layout.panelWidth.get,
        resize: layout.panelWidth.set,
      },
      // Open is the stored preference's default, which holds until a session screen shows the preference.
      sidebar: { opened: () => sidebar()?.opened() ?? true },
      scroll: {
        get(session, key) {
          const value = stateKey(session)

          return value ? layout.panel.scroll(value, key) : undefined
        },
        set: setScroll,
      },
    },
  }

  return {
    /**
     * Mounts the interface for the HostApis; returns its detach. Called as the routes first render, which waits for
     * every plugin to settle, so writes and dialogs made before then apply after that render.
     */
    attach: () => apis.attach(mounted),
    /** The routed `MountedSession`. */
    current,
    /**
     * What a send to a session waits for before its request goes out: the `BuiltinPromptGate` of every plugin that
     * ships with the app, which prepares the session for its next step. A session no open tab owns has no gate.
     */
    ready(server: string, sessionID: string) {
      const session = untrack(sessions).find((item) => item.key === `${server}\n${sessionID}`)

      if (!session) return Promise.resolve()

      return settlePromptGates(untrack(() => host.items(BuiltinPromptGate)), host.builtin, session)
    },
    closed,
    /** Opens and selects a side tab by key, as a reopened closed tab comes back. */
    openTab: (key: string, session: SessionRef) => open(key, session, { tab: "select" }),
    region(value: Region) {
      setRegion(() => value)

      return () => {
        if (region() === value) setRegion(undefined)
      }
    },
    /** The session screen's inner sidebar preference, which `Layout.sidebar` reads. */
    sidebar(value: PanelSidebar) {
      setSidebar(() => value)

      return () => {
        if (sidebar() === value) setSidebar(undefined)
      }
    },
    /** Workspace files the routed session's side tabs show, in strip order, and the selected one. */
    files: {
      opened,
      active: () => region()?.selected()?.tab.file,
    },
    mobile: {
      current: mobileView,
      select(view: string) {
        const session = current()

        if (session) selectMobile(session, view)
      },
    },
    /** A screen started rendering: `Screen.current` returns it only while its session matches the route. */
    screen(value: SessionScreen) {
      setScreen(() => value)

      return () => {
        if (screen() === value) setScreen(undefined)
      }
    },
    /** A session screen mounted: `Sessions.current` reads its object for the routed session. */
    mount(view: Accessor<MountedSession>) {
      setRoutedView(() => view)

      return () => {
        if (routedView() === view) setRoutedView(undefined)
      }
    },
    /** Starts loading every plugin's declared session stores for a session the screen routes. */
    preload(view: MountedSession) {
      untrack(() => host.preload(view))
    },
  }
}
