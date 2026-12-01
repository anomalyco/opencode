import type { SessionInfo } from "@opencode/client/promise"
import type { MountedSession, SessionScreen } from "@opencode/plugin/gui"
import { Icon } from "@opencode/ui/icon"
import { Menu } from "@opencode/ui/menu"
import { Tooltip } from "@opencode/ui/tooltip"
import {
  displayName,
  getProjectAvatarGenerated,
  getProjectAvatarSource,
  getProjectAvatarVariant,
  ProjectAvatar,
} from "@opencode/ui/project-avatar"
import { useNavigate } from "@solidjs/router"
import {
  createContext,
  createMemo,
  For,
  Show,
  useContext,
  type ComponentProps,
  type JSX,
  type ParentProps,
} from "solid-js"
import { createStore } from "solid-js/store"
import { PluginSlot } from "@/runtime/plugin/render"
import { containsDirectory, getFilename, sameDirectory } from "@opencode/util/path"
import { useServer } from "@/runtime/server/current"
import { ServerConnection, useServers } from "@/runtime/server/registry"
import { ServerLabel } from "@/servers/registry/label"
import { fileManagerApp } from "@/home/projects/file-manager"
import { useProjectBrowser } from "@/home/projects/browse"
import { useLanguage } from "@/runtime/i18n/language"
import { usePlatform } from "@/runtime/platform/platform"
import { errorMessage } from "@/shell/layout/helpers"
import { useLayout, type LocalProject } from "@/shell/state/layout"
import { useProjectNavigation } from "@/shell/project-navigation"
import { tabKey, useTabs } from "@/shell/tabs/tabs"
import { useSettingsSurface } from "@/settings/surface"
import { pathKey } from "@/workspaces/path-key"
import { isProjectDirectory, workspaceDirectories } from "@/workspaces/paths"
import { sessionHref } from "@/shell/routes/session"
import { showToast } from "@/shell/notifications/toast"
import { sessionTitle } from "./title"
import { SessionHeaderSeparator } from "./header/separator"
import { createSessionHeaderFit } from "./header/fit"
import { SessionWorkingIndicator } from "./header/session-working-indicator"
import { CollapsedSidebarToggleSpace } from "@/shell/sidebar-toggle"
import "./session-identity-header.css"

const SessionHeaderCollapse = createContext<() => number>(() => 0)

export function SessionTitleHeader(props: ParentProps<{ separateFade?: boolean }>) {
  return (
    <>
      {/* The bottom inset reserves room for the fade without covering rows stuck below the bar. */}
      <div data-session-title class="pointer-events-none sticky top-0 z-30 w-full pb-4">
        <div class="pointer-events-auto flex items-center bg-v2-background-bg-base pe-[var(--session-header-inset-end,12px)] ps-2.5">
          <CollapsedSidebarToggleSpace />
          <div class="min-w-0 flex-1">{props.children}</div>
        </div>
      </div>
      <Show when={!props.separateFade}>
        <SessionHeaderFade />
      </Show>
    </>
  )
}

export function SessionHeaderFade() {
  // Stuck timeline headers stack above this fade, so it only fades content scrolling under the bar.
  return (
    <div
      aria-hidden="true"
      class="session-header-fade pointer-events-none sticky z-[5] -mt-4 h-4 w-full bg-[linear-gradient(to_bottom,var(--v2-background-bg-base),transparent)]"
    />
  )
}

export function SessionHeaderLayout(
  props: ParentProps<{
    title: string | undefined
    location: JSX.Element
    /** Receives the fit: `compact` while the title needs the room the actions' details take. */
    actions?: (fit: { readonly compact: boolean }) => JSX.Element
  }>,
) {
  const fit = createSessionHeaderFit()

  return (
    <SessionHeaderCollapse.Provider value={() => fit.collapse}>
      <div ref={fit.ref} class="session-header-layout" data-location-collapse={fit.collapse}>
        <div class="session-header-location">{props.location}</div>
        <div class="session-header-title">
          <span class="session-header-title-measure" aria-hidden="true">
            <span>{props.title}</span>
          </span>
          {props.children}
        </div>
        <Show when={props.actions}>{(actions) => <div class="session-header-actions">{actions()(fit)}</div>}</Show>
      </div>
    </SessionHeaderCollapse.Provider>
  )
}

/**
 * Where the session runs: the project and its worktree. Opens a card with the server, the full path and the location's
 * actions.
 */
export function SessionLocation(props: {
  project?: Omit<LocalProject, "expanded">
  directory?: string
  /** Child sessions show only the project; their lineage follows. */
  compact?: boolean
  /** Adds the separator before the title or lineage that follows. */
  trailing?: boolean
  /** Available after the owning session screen mounts; loading headers show location details only. */
  context?: { session: MountedSession; screen: SessionScreen }
}) {
  const server = useServer()
  const servers = useServers()
  const language = useLanguage()
  const platform = usePlatform()
  const layout = useLayout()
  const settingsSurface = useSettingsSurface()
  const projectNavigation = useProjectNavigation()
  const browse = useProjectBrowser()
  const navigate = useNavigate()
  const collapse = useContext(SessionHeaderCollapse)
  const [store, setStore] = createStore({ open: false })

  const project = createMemo(() =>
    props.project?.id === "global" && props.directory && !sameDirectory(props.project.worktree, props.directory)
      ? undefined
      : props.project,
  )

  const projectName = createMemo(() =>
    displayName(project() ?? { worktree: props.directory ?? props.project?.worktree ?? "" }),
  )

  const worktree = createMemo(() => {
    const current = project()
    const directory = props.directory

    if (!current || !directory) return
    const root = workspaceDirectories(current).find((item) => containsDirectory(item, directory))

    return root ? getFilename(root) : undefined
  })

  const git = () => !!project()?.vcs

  const label = createMemo(() => [projectName(), worktree()].filter(Boolean).join(" / "))

  const branch = () =>
    props.directory ? server.ctx.data.location.vcs.info({ directory: props.directory })?.branch.current : undefined

  const baseBranch = () => {
    const current = project()

    return current ? server.ctx.data.location.vcs.info({ directory: current.worktree })?.branch.current : undefined
  }

  // Revealing a path only makes sense on the machine the app runs on.
  const canReveal = () =>
    platform.platform === "desktop" && !!platform.revealPath && servers.current(server.conn) && !!props.directory

  const onOpenChange = (open: boolean) => {
    setStore("open", open)

    if (!open || !props.directory || !git()) return
    void server.ctx.data.location.vcs.sync({ directory: props.directory }).catch(() => undefined)

    const current = project()

    if (current && current.worktree !== props.directory)
      void server.ctx.data.location.vcs.sync({ directory: current.worktree }).catch(() => undefined)
  }

  const copyText = async (text: string) => {
    try {
      await (platform.writeClipboardText?.(text) ?? navigator.clipboard.writeText(text))
      showToast({
        variant: "success",
        icon: "circle-check",
        title: language.t("common.copied"),
        description: text,
      })
    } catch (cause) {
      showToast({
        variant: "error",
        title: language.t("common.requestFailed"),
        description: errorMessage(cause, language.t("common.requestFailed")),
      })
    }
  }

  const reveal = () => {
    const directory = props.directory

    if (!canReveal() || !platform.revealPath || !directory) return
    void platform.revealPath(directory).catch((cause: unknown) =>
      showToast({
        variant: "error",
        title: language.t("common.requestFailed"),
        description: errorMessage(cause, language.t("common.requestFailed")),
      }),
    )
  }

  const openProject = () => {
    const current = project()

    if (!current) return

    if (projectNavigation()) return browse({ server: server.key, directory: current.worktree })

    server.ctx.projects.touch(current.worktree)
    layout.home.setSelection({ server: server.key, directory: current.worktree })
    navigate("/")
  }

  const openProjectSettings = () => {
    const current = project()

    if (!current) return
    settingsSurface.openProject({ server: ServerConnection.key(server.conn), project: current.worktree })
  }

  const workspace = () => (
    <SessionLocationDetail icon={worktree() ? "outline-worktree" : "monitor"}>
      {worktree() ?? language.t("session.new.workspace.local")}
    </SessionLocationDetail>
  )

  return (
    <>
      {/* The shift lines the card's icons and labels up with the trigger's: 2px card + 8px row padding vs the trigger's 6px. */}
      <Menu placement="bottom-start" gutter={4} shift={-4} modal={false} onOpenChange={onOpenChange}>
        <Tooltip
          placement="bottom"
          value={<bdi dir="auto">{label()}</bdi>}
          class="session-location-tooltip flex min-w-0 max-w-full"
          forceOpen={collapse() === 0 ? false : undefined}
        >
          <Menu.Trigger
            data-slot="session-location-trigger"
            aria-label={label()}
            class="relative flex h-7 min-w-0 max-w-full shrink items-center gap-2 overflow-hidden rounded-[6px] px-1.5 text-start text-[13px] font-normal leading-[var(--line-height-compact)] tracking-[-0.04px] text-v2-text-text-muted transition-[background-color,color] hover:bg-v2-overlay-simple-overlay-hover hover:text-v2-text-text-base data-[expanded]:bg-v2-overlay-simple-overlay-hover data-[expanded]:text-v2-text-text-base"
          >
            <ProjectAvatar
              class="shrink-0"
              aria-hidden="true"
              fallback={projectName()}
              src={getProjectAvatarSource(project()?.id, project()?.icon)}
              variant={getProjectAvatarVariant(project()?.icon?.color)}
              generated={getProjectAvatarGenerated(
                project() ?? (props.directory ? { worktree: props.directory } : undefined),
              )}
            />
            <bdi dir="auto" data-slot="session-location-project" class="session-location-label min-w-0 truncate">
              {projectName()}
            </bdi>
            <Show when={!props.compact && worktree()}>
              {(name) => (
                <>
                  <SessionHeaderSeparator gap={0} before={0} after={0} />
                  <Icon
                    name="outline-worktree"
                    class="session-location-worktree-icon shrink-0 text-v2-icon-icon-muted"
                  />
                  <bdi dir="auto" data-slot="session-location-worktree" class="session-location-label min-w-0 truncate">
                    {name()}
                  </bdi>
                </>
              )}
            </Show>
          </Menu.Trigger>
        </Tooltip>
        <Menu.Portal>
          <Menu.Content
            data-slot="session-location-card"
            class="w-[320px] max-w-[calc(100vw-16px)]"
            aria-label={projectName()}
          >
            <Menu.Item class="min-w-0" disabled={!project()} onSelect={openProject}>
              <ProjectAvatar
                class="shrink-0"
                aria-hidden="true"
                fallback={projectName()}
                src={getProjectAvatarSource(project()?.id, project()?.icon)}
                variant={getProjectAvatarVariant(project()?.icon?.color)}
                generated={getProjectAvatarGenerated(
                  project() ?? (props.directory ? { worktree: props.directory } : undefined),
                )}
              />
              <bdi dir="auto" class="min-w-0 truncate font-[530]">
                {projectName()}
              </bdi>
            </Menu.Item>
            <Show when={worktree() || git()}>
              <Show when={props.context} fallback={workspace()}>
                {(context) => (
                  <PluginSlot
                    at="session.location.workspace"
                    fallback={workspace()}
                    input={{
                      get session() {
                        return context().session
                      },
                      get screen() {
                        return context().screen
                      },
                      get shown() {
                        return store.open
                      },
                      get label() {
                        return worktree() ?? language.t("session.new.workspace.local")
                      },
                      get icon() {
                        return worktree() ? "outline-worktree" : "monitor"
                      },
                    }}
                  />
                )}
              </Show>
            </Show>
            <Show when={git()}>
              <Show
                when={branch()}
                fallback={
                  <SessionLocationDetail icon="branch">
                    <span class="flex min-w-0 items-center gap-1.5">
                      <span class="shrink-0 whitespace-nowrap">{language.t("session.location.noBranch")}</span>
                      <Show when={baseBranch()}>
                        {(base) => (
                          <>
                            <span class="text-v2-text-text-muted">·</span>
                            <span class="truncate text-v2-text-text-faint">
                              {language.t("session.summary.basedOn", { branch: base() })}
                            </span>
                          </>
                        )}
                      </Show>
                    </span>
                  </SessionLocationDetail>
                }
              >
                {(name) => (
                  <Menu.Sub gutter={4} overflowPadding={16} overlap>
                    <Menu.SubTrigger class="[&_[data-slot=menu-v2-item-chevron]]:text-v2-icon-icon-muted">
                      <Icon name="branch" class="shrink-0 text-v2-icon-icon-muted" />
                      <bdi dir="auto" class="min-w-0 truncate">
                        {name()}
                      </bdi>
                    </Menu.SubTrigger>
                    <Menu.Portal>
                      <Menu.SubContent class="w-max min-w-[172px] max-w-[calc(100vw-32px)]" aria-label={name()}>
                        <Menu.Item onSelect={() => void copyText(name())}>
                          <Icon name="copy" class="text-v2-icon-icon-muted" />
                          {language.t("session.location.copyBranch")}
                        </Menu.Item>
                        <Show when={props.context}>
                          {(context) => (
                            <PluginSlot
                              at="session.location.branch.menu"
                              input={{
                                get session() {
                                  return context().session
                                },
                                get screen() {
                                  return context().screen
                                },
                                get shown() {
                                  return store.open
                                },
                              }}
                            />
                          )}
                        </Show>
                      </Menu.SubContent>
                    </Menu.Portal>
                  </Menu.Sub>
                )}
              </Show>
            </Show>
            <Show when={props.context}>
              {(context) => (
                <PluginSlot
                  at="session.location.menu"
                  input={{
                    get session() {
                      return context().session
                    },
                    get screen() {
                      return context().screen
                    },
                    get shown() {
                      return store.open
                    },
                  }}
                />
              )}
            </Show>
            <Menu.Separator />
            {/* The only server, on this computer, needs no name. */}
            <Show when={servers.list.length > 1 || !servers.current(server.conn)}>
              <SessionLocationDetail icon="server">
                <ServerLabel server={server.conn} hint />
              </SessionLocationDetail>
            </Show>
            <Show when={props.directory}>
              {(directory) => (
                <Menu.Sub gutter={4} overflowPadding={16} overlap>
                  <Menu.SubTrigger
                    data-slot="session-location-path"
                    class="[&_[data-slot=menu-v2-item-chevron]]:text-v2-icon-icon-muted"
                    // The split spans are flex items, which the accessible name would join with a space.
                    aria-label={directory()}
                  >
                    <Icon name="folder" class="shrink-0 text-v2-icon-icon-muted" />
                    {/* Truncates in the middle: the parent folders shrink, the last folder stays whole. */}
                    <bdi dir="ltr" class="flex min-w-0 select-text whitespace-nowrap">
                      <span class="min-w-0 truncate">{directory().slice(0, lastSeparator(directory()))}</span>
                      <span class="max-w-full shrink-0 truncate">{directory().slice(lastSeparator(directory()))}</span>
                    </bdi>
                  </Menu.SubTrigger>
                  <Menu.Portal>
                    <Menu.SubContent class="w-max max-w-[calc(100vw-32px)]" aria-label={directory()}>
                      <Menu.Item onSelect={() => void copyText(directory())}>
                        <Icon name="copy" class="text-v2-icon-icon-muted" />
                        {language.t("session.location.copyPath")}
                      </Menu.Item>
                      <Show when={canReveal()}>
                        <Menu.Item onSelect={reveal}>
                          <Icon name="outline-arrow-up-right" class="text-v2-icon-icon-muted" />
                          {language.t(fileManagerApp(platform.os ?? "unknown").actionLabel)}
                        </Menu.Item>
                      </Show>
                      <Show when={props.context}>
                        {(context) => (
                          <PluginSlot
                            at="session.location.path.menu"
                            input={{
                              get session() {
                                return context().session
                              },
                              get screen() {
                                return context().screen
                              },
                              get shown() {
                                return store.open
                              },
                            }}
                          />
                        )}
                      </Show>
                    </Menu.SubContent>
                  </Menu.Portal>
                </Menu.Sub>
              )}
            </Show>
            <Menu.Separator />
            <Menu.Item disabled={!project()} onSelect={openProjectSettings}>
              <Icon name="settings-gear" class="text-v2-icon-icon-muted" />
              {language.t("project.settings.title")}
            </Menu.Item>
          </Menu.Content>
        </Menu.Portal>
      </Menu>
      <Show when={props.trailing}>
        {/* A child's lineage follows, whose buttons pad 6px; a title pads 4px. */}
        <SessionHeaderSeparator gap={8} before={6} after={props.compact ? 6 : 4} />
      </Show>
    </>
  )
}

function SessionLocationDetail(props: ParentProps<{ icon: ComponentProps<typeof Icon>["name"] }>) {
  return (
    <div class="flex h-7 min-w-0 items-center gap-2 px-2 text-[13px] font-[440] leading-[var(--line-height-compact)] tracking-[-0.04px] text-v2-text-text-base">
      <Icon name={props.icon} class="shrink-0 text-v2-icon-icon-muted" />
      <span class="flex min-w-0 truncate">{props.children}</span>
    </div>
  )
}

function lastSeparator(path: string) {
  return Math.max(0, path.lastIndexOf("/"), path.lastIndexOf("\\"))
}

export function SessionAncestorTrail(props: {
  sessionID: string
  parentID: string
  parentTitle?: string
  trailing: boolean
}) {
  const server = useServer()
  const language = useLanguage()
  const open = useOpenSessionRoute()

  const ancestors = createMemo(() => {
    const path: { id: string; title: string; direct: boolean }[] = []
    const seen = new Set([props.sessionID])
    let id: string | undefined = props.parentID

    while (id && !seen.has(id)) {
      seen.add(id)
      const info = server.ctx.data.session.get(id)
      path.unshift({
        id,
        title:
          sessionTitle(info?.title ?? (id === props.parentID ? props.parentTitle : undefined)) ??
          language.t("session.tab.session"),
        direct: id === props.parentID,
      })
      id = info?.parentID
    }

    return path
  })

  return (
    <div class="flex min-w-0 max-w-full items-center">
      <div
        data-slot="session-title-ancestors"
        class="flex min-w-0 items-center overflow-x-auto whitespace-nowrap [scrollbar-width:none] [&::-webkit-scrollbar]:hidden"
      >
        <For each={ancestors()}>
          {(ancestor, index) => (
            <>
              <button
                type="button"
                data-slot={ancestor.direct ? "session-title-parent" : "session-title-ancestor"}
                data-session-id={ancestor.id}
                title={ancestor.title}
                class="h-7 max-w-[min(200px,40vw)] shrink-0 truncate rounded-[6px] px-1.5 text-[13px] font-[530] leading-4 tracking-[-0.04px] text-v2-text-text-faint transition-[background-color,color] hover:bg-v2-overlay-simple-overlay-hover hover:text-v2-text-text-muted"
                onClick={() => open(props.sessionID, ancestor.id)}
              >
                <bdi dir="auto">{ancestor.title}</bdi>
              </button>
              <Show when={index() < ancestors().length - 1}>
                <SessionHeaderSeparator gap={8} before={6} after={6} />
              </Show>
            </>
          )}
        </For>
      </div>
      <Show when={props.trailing}>
        <SessionHeaderSeparator gap={8} before={6} after={4} />
      </Show>
    </div>
  )
}

// Opens a related session in the tab showing `from`, and records its parent so the tab's route stays consistent.
// `reveal` names a tool call or shell the opened timeline scrolls to and expands.
export function useOpenSessionRoute() {
  const server = useServer()
  const tabs = useTabs()
  const navigate = useNavigate()

  return (from: string, id: string, reveal?: string) => {
    const tab = tabs.store.find(
      (item) =>
        item.type === "session" &&
        item.server === server.key &&
        (item.sessionId === from || item.routeSessionId === from),
    )

    if (tab?.type === "session") tabs.rememberSessionRoute(tab, id, server.ctx.data.session.get(id)?.parentID)
    navigate(sessionHref(server.key, id), reveal ? { state: { reveal } } : undefined)
  }
}

export function SessionIdentityHeader(props: { sessionID: string; session?: SessionInfo }) {
  const server = useServer()
  const tabs = useTabs()
  const language = useLanguage()
  const pending = createMemo(() => tabs.pendingSession(server.key, props.sessionID))

  const tab = createMemo(() =>
    tabs.store.find(
      (item) =>
        item.type === "session" &&
        item.server === server.key &&
        (item.sessionId === props.sessionID || item.routeSessionId === props.sessionID),
    ),
  )

  const info = createMemo(() => {
    const current = tab()

    return current ? tabs.info[tabKey(current)] : undefined
  })

  const parentID = createMemo(() => {
    if (props.session?.parentID) return props.session.parentID
    const current = tab()

    if (current?.type !== "session" || current.routeSessionId !== props.sessionID) return

    return current.routeParentId ?? current.sessionId
  })

  const parent = createMemo(() => {
    const id = parentID()

    return id ? server.ctx.data.session.get(id) : undefined
  })

  const parentTitle = createMemo(() => {
    const id = parentID()
    const current = tab()

    return sessionTitle(
      parent()?.title ?? (current?.type === "session" && current.sessionId === id ? info()?.title : undefined),
    )
  })

  const directory = createMemo(
    () =>
      props.session?.location.directory ??
      pending()?.view().directory ??
      pending()?.draft.directory ??
      info()?.directory,
  )

  const title = createMemo(() =>
    pending()
      ? language.t("session.tab.session")
      : sessionTitle(props.session?.title ?? (parentID() ? undefined : info()?.title)),
  )

  const project = createMemo(() => {
    if (props.session) return server.ctx.projects.forSession(props.session)
    const projects = server.ctx.projects.list()
    const value = directory()

    if (!value) return undefined
    const key = pathKey(value)

    return (
      projects.find(
        (item) => pathKey(item.worktree) === key || item.sandboxes?.some((sandbox) => pathKey(sandbox) === key),
      ) ?? server.ctx.sync.data.project.find((item) => isProjectDirectory(item, value))
    )
  })

  return (
    <Show when={title() || parentTitle()}>
      <SessionTitleHeader>
        <SessionHeaderLayout
          title={title()}
          location={
            <>
              <SessionLocation
                project={project()}
                directory={directory()}
                compact={!!parentID()}
                trailing={!!(title() || parentID())}
              />
              <Show when={parentID()}>
                {(id) => (
                  <SessionAncestorTrail
                    sessionID={props.sessionID}
                    parentID={id()}
                    parentTitle={parentTitle()}
                    trailing={!!title()}
                  />
                )}
              </Show>
            </>
          }
        >
          <SessionWorkingIndicator sessionID={props.sessionID} />
          <Show when={title()}>
            {(value) => (
              <h1
                data-slot={parentID() ? "session-title-child" : undefined}
                dir="auto"
                class="w-fit truncate rounded-[6px] px-1 py-1.5 text-[13px] font-[530] leading-4 tracking-[-0.04px] text-v2-text-text-base"
                classList={{ "max-w-[45%] shrink-0": !!parentID() }}
              >
                {value()}
              </h1>
            )}
          </Show>
        </SessionHeaderLayout>
      </SessionTitleHeader>
    </Show>
  )
}
