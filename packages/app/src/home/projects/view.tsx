import { createMemo, For, type JSX, onCleanup, Show, splitProps } from "solid-js"
import { createStore } from "solid-js/store"
import { createResizeObserver } from "@solid-primitives/resize-observer"
import { Popover } from "@kobalte/core/popover"
import { createOverlayFocus } from "@opencode/ui/context/overlay-focus"
import {
  displayName,
  getProjectAvatarGenerated,
  getProjectAvatarSource,
  getProjectAvatarVariant,
  ProjectAvatar,
} from "@opencode/ui/project-avatar"
import { Icon } from "@opencode/ui/icon"
import { IconButton } from "@opencode/ui/icon-button"
import { Button } from "@opencode/ui/button"
import { Loader } from "@opencode/ui/loader"
import { Menu } from "@opencode/ui/menu"
import { Tooltip } from "@opencode/ui/tooltip"
import type { HomeProjectSelection, LocalProject } from "@/shell/state/layout"
import { ServerConnection } from "@/runtime/server/registry"
import { useLanguage } from "@/runtime/i18n/language"
import { ServerRowMenuView, serverMenuLabels } from "@/servers/registry/row-menu"
import { ServerHealthIndicator } from "@/servers/registry/row"
import {
  isServerFailed,
  isServerHealthy,
  isServerIncompatible,
  isServerUnauthorized,
  selectServerVersion,
  type ServerHealth,
} from "@/runtime/server/health-machine"
import { ProjectMenuItems } from "./menu"
import { CollapsedSidebarToggleSpace } from "@/shell/sidebar-toggle"
import "./view.css"

const HOME_PROJECT_NAV_LABEL = "min-w-0 flex-1 overflow-hidden text-ellipsis whitespace-nowrap"

const serverContextMenuID = (server: ServerConnection.Any) => `server:${ServerConnection.key(server)}`

// Plugin servers ask for sign-in themselves; an HTTP server that rejects its saved credentials needs a new
// pairing link or password.
const signInRequired = (server: ServerConnection.Any, health: ServerHealth | undefined) =>
  (server.type === "plugin" && server.status.type === "auth") ||
  (server.type === "http" && isServerUnauthorized(health))

const connecting = (server: ServerConnection.Any) => server.type === "plugin" && server.status.type === "starting"

const projectContextMenuID = (server: ServerConnection.Any, directory: string) =>
  `project:${ServerConnection.key(server)}:${directory}`

export type HomeProjectsViewProps = {
  dropdown?: boolean
  language: ReturnType<typeof useLanguage>
  servers: ServerConnection.Any[]
  projects: LocalProject[]
  selection: HomeProjectSelection
  serverHealth: (server: ServerConnection.Any) => ServerHealth | undefined
  serverLabel: (server: ServerConnection.Any) => string
  projectsForServer: (server: ServerConnection.Any) => LocalProject[]
  closedProjectsForServer: (server: ServerConnection.Any) => LocalProject[]
  collapsed: (server: ServerConnection.Any) => boolean
  canRevealProject: (server: ServerConnection.Any) => boolean
  hasUnread: (server: ServerConnection.Any, project: LocalProject) => boolean
  onWheel: (event: WheelEvent) => void
  onChooseProject: (server: ServerConnection.Any) => void
  onFocusServer: (server: ServerConnection.Any) => void
  onAuthenticateServer?: (server: ServerConnection.Any) => void
  onToggleCollapsed: (server: ServerConnection.Any) => void
  onEditServer: (server: ServerConnection.Http) => void
  canRemoveServer: (server: ServerConnection.Any) => boolean
  onRemoveServer: (server: ServerConnection.Any) => void
  canHideServer: (server: ServerConnection.Any) => boolean
  onHideServer: (server: ServerConnection.Any) => void
  onSelectProject: (server: ServerConnection.Any, directory: string) => void
  onOpenProjectNewSession: (server: ServerConnection.Any, directory: string) => void
  canImportSession: boolean
  importingSession?: boolean
  onImportSession: (server: ServerConnection.Any, project: LocalProject) => void
  onEditProject: (server: ServerConnection.Any, project: LocalProject) => void
  onRevealProject: (server: ServerConnection.Any, project: LocalProject) => void
  onClearNotifications: (server: ServerConnection.Any, project: LocalProject) => void
  onHideProject: (server: ServerConnection.Any, project: LocalProject) => void
  onReopenProject: (server: ServerConnection.Any, project: LocalProject) => void
  onOpenSettings: () => void
  onOpenHelp: () => void
  /** Opens Automations; surfaces without it (pages) leave the entry out. */
  automations?: HomeAutomationsEntry
  /** With `dropdown`, opens the panel from a compact picker at the end of Home's search field. */
  scope?: boolean
  /** With several servers and no project chosen, names the focused server instead of "All projects". */
  serverScope?: boolean
}

export function HomeProjectsView(props: HomeProjectsViewProps) {
  const [state, setState] = createStore({ open: false })

  const overlayFocus = createOverlayFocus()

  let trigger: HTMLButtonElement | undefined

  const server = createMemo(() =>
    props.servers.find((server) => ServerConnection.key(server) === props.selection.server),
  )

  const selected = createMemo(() => {
    const conn = server()
    const match = (project: LocalProject) => project.worktree === props.selection.directory

    return props.projects.find(match) ?? (conn ? props.closedProjectsForServer(conn).find(match) : undefined)
  })

  const scopedServer = () => (props.serverScope && props.servers.length > 1 && !selected() ? server() : undefined)

  const label = () => {
    const project = selected()

    if (project) return displayName(project)
    const item = scopedServer()

    return item ? props.serverLabel(item) : props.language.t("home.projects.all")
  }

  return (
    <Show when={props.dropdown} fallback={<HomeProjectsPanel {...props} />}>
      <Popover
        open={state.open}
        onOpenChange={(open) => {
          overlayFocus.openChanged(open)
          setState("open", open)
        }}
        placement={props.scope ? "bottom-end" : "bottom-start"}
        sameWidth={!props.scope}
        gutter={props.scope ? 8 : 6}
      >
        <Show
          when={props.scope}
          fallback={
            <Popover.Trigger
              ref={trigger}
              data-component="home-projects-dropdown"
              aria-label={props.language.t("home.projects")}
              class="flex h-10 w-full min-w-0 items-center gap-2 rounded-[6px] bg-v2-background-bg-base px-1.5 text-start text-v2-text-text-base hover:bg-v2-background-bg-layer-01 focus-visible:-outline-offset-2"
            >
              <Show when={selected()} fallback={<Icon name={scopedServer() ? "server" : "folder"} />}>
                {(project) => <HomeProjectAvatar project={project()} />}
              </Show>
              <span class="flex min-w-0 flex-1 flex-col leading-[var(--line-height-compact)]">
                <bdi class="truncate">{label()}</bdi>
                <Show when={props.servers.length > 1 && !scopedServer() && server()}>
                  {(server) => (
                    <bdi class="truncate text-v2-text-text-muted opacity-70">{props.serverLabel(server())}</bdi>
                  )}
                </Show>
              </span>
              <Icon name="chevron-down" class="shrink-0 text-v2-icon-icon-muted" />
            </Popover.Trigger>
          }
        >
          <Popover.Trigger
            ref={trigger}
            data-action="home-project-scope"
            aria-label={props.language.t("home.projects")}
            class="relative z-20 -me-1 flex h-7 min-w-0 max-w-[220px] shrink-0 items-center gap-1.5 rounded-[4px] ps-2 pe-1.5 text-[13px] leading-[var(--line-height-compact)] [font-weight:440] text-v2-text-text-muted hover:bg-v2-overlay-simple-overlay-hover hover:text-v2-text-text-base data-[expanded]:bg-v2-overlay-simple-overlay-pressed data-[expanded]:text-v2-text-text-base"
            onMouseDown={(event: MouseEvent) => event.preventDefault()}
          >
            <Show
              when={selected()}
              fallback={
                <Show when={scopedServer()}>
                  <Icon name="server" class="shrink-0 text-v2-icon-icon-muted" />
                </Show>
              }
            >
              {(project) => <HomeProjectAvatar project={project()} />}
            </Show>
            <bdi class="min-w-0 truncate">{label()}</bdi>
            <Icon name="chevron-down" class="shrink-0 text-v2-icon-icon-muted" />
          </Popover.Trigger>
        </Show>
        <Popover.Portal>
          <Popover.Content
            aria-label={props.language.t("home.projects")}
            onCloseAutoFocus={(event) => overlayFocus.restore(event, trigger)}
            dir={props.language.direction()}
            style={props.scope ? { width: "280px" } : undefined}
            class="z-50 max-h-[min(70dvh,var(--kb-popper-content-available-height))] overflow-hidden rounded-[10px] bg-v2-background-bg-base p-1.5 shadow-[var(--v2-elevation-floating)] outline-none data-[expanded]:animate-in data-[expanded]:fade-in data-[expanded]:slide-in-from-top-2 duration-150 ease-out motion-reduce:animate-none"
          >
            <HomeProjectsPanel
              {...props}
              onSelectProject={(server, directory) => {
                props.onSelectProject(server, directory)
                setState("open", false)
              }}
              onFocusServer={(server) => {
                props.onFocusServer(server)
                setState("open", false)
              }}
              onAuthenticateServer={(server) => {
                setState("open", false)
                props.onAuthenticateServer?.(server)
              }}
              onChooseProject={(server) => {
                setState("open", false)
                props.onChooseProject(server)
              }}
              onOpenProjectNewSession={(server, directory) => {
                setState("open", false)
                props.onOpenProjectNewSession(server, directory)
              }}
            />
          </Popover.Content>
        </Popover.Portal>
      </Popover>
    </Show>
  )
}

function HomeProjectsPanel(props: HomeProjectsViewProps) {
  let observer: MutationObserver | undefined
  let frame = 0
  const [contextMenu, setContextMenu] = createStore<{ open: string | undefined }>({ open: undefined })

  const updateFades = (element: HTMLDivElement) => {
    element.toggleAttribute("data-fade-top", element.scrollTop > 0)
    element.toggleAttribute("data-fade-bottom", element.scrollTop + element.clientHeight < element.scrollHeight - 1)
  }

  onCleanup(() => {
    observer?.disconnect()
    cancelAnimationFrame(frame)
  })

  const contextMenuProps = {
    contextMenuOpen: (id: string) => contextMenu.open === id,
    onSetContextMenuOpen: (id: string, open: boolean) => setContextMenu("open", open ? id : undefined),
  }

  return (
    <aside
      class={
        props.dropdown
          ? "flex max-h-[min(60dvh,calc(var(--kb-popper-content-available-height)-12px))] min-h-0 min-w-0 flex-col overflow-hidden"
          : `
        mt-2.5 flex min-h-0 min-w-0 flex-col gap-4 overflow-hidden
        lg:sticky lg:top-14 lg:mt-14 lg:h-[calc(100cqh-56px)] lg:self-start lg:pt-[52px]
      `
      }
      aria-label={props.language.t("home.projects")}
      onWheel={(event) => {
        if (event.target === event.currentTarget) return
        props.onWheel(event)
      }}
    >
      <Show when={!props.dropdown}>
        <div class="flex h-7 min-w-0 shrink-0 items-center justify-between pl-1.5 pr-3">
          {/* Below lg, Projects heads the page on the collapsed sidebar toggle's line. Starting the space at the row's
              edge (the shell's 8px inset plus the grid's 12px padding) keeps the row's 6px padding after the toggle,
              which lines the label up with the icons that follow it in the session and settings headers. */}
          <div class="flex min-w-0 items-center">
            <CollapsedSidebarToggleSpace start={20} class="lg:hidden" />
            <div class="text-v2-text-text-muted [font-weight:530]">{props.language.t("home.projects")}</div>
          </div>
          <Show when={props.servers.length === 1}>
            <Tooltip placement="bottom" value={props.language.t("home.project.add")}>
              <IconButton
                data-action="home-add-project"
                variant="ghost-muted"
                size="large"
                class="titlebar-icon [&_[data-slot=icon-svg]]:text-v2-icon-icon-muted"
                icon={<Icon name="folder-add-left" />}
                disabled={isServerFailed(props.serverHealth(props.servers[0]))}
                onClick={() => props.onChooseProject(props.servers[0])}
                aria-label={props.language.t("home.project.add")}
              />
            </Tooltip>
          </Show>
        </div>
      </Show>
      <div data-slot="home-projects-scroll" class="flex min-h-0 min-w-0 shrink flex-col">
        <div
          data-slot="home-projects-viewport"
          data-focus-scope
          data-scrollable
          class="min-h-0 flex-1 overflow-y-auto"
          ref={(element) => {
            createResizeObserver(element, () => updateFades(element))
            observer = new MutationObserver(() => updateFades(element))
            observer.observe(element, { childList: true, subtree: true })
            frame = requestAnimationFrame(() => updateFades(element))
          }}
          onScroll={(event) => updateFades(event.currentTarget)}
        >
          <Show when={props.dropdown && props.servers.length === 1}>
            <HomeProjectNavButton
              type="button"
              class="mb-1"
              data-selected={!props.selection.directory ? "" : undefined}
              onClick={() => props.onFocusServer(props.servers[0])}
            >
              <Icon name="folder" />
              <span class={HOME_PROJECT_NAV_LABEL}>{props.language.t("home.projects.all")}</span>
            </HomeProjectNavButton>
          </Show>
          <Show
            when={
              props.servers.length > 1 ||
              props.servers.some((server) => signInRequired(server, props.serverHealth(server)) || connecting(server))
            }
            fallback={
              <Show when={props.servers[0]}>
                {(server) => (
                  <div class={props.dropdown ? "" : "pr-3"}>
                    <Show
                      when={props.projects.length > 0 || props.closedProjectsForServer(server()).length > 0}
                      fallback={<HomeProjectEmpty {...props} server={server()} />}
                    >
                      <div class="flex min-w-0 flex-col gap-1">
                        <Show when={props.projects.length > 0}>
                          <HomeProjectList {...props} {...contextMenuProps} server={server()} items={props.projects} />
                        </Show>
                        <Show when={props.closedProjectsForServer(server()).length > 0}>
                          <HomeProjectList
                            {...props}
                            {...contextMenuProps}
                            server={server()}
                            items={props.closedProjectsForServer(server())}
                            closed
                          />
                        </Show>
                      </div>
                      <Show when={props.dropdown}>
                        <HomeProjectNavButton
                          type="button"
                          data-action="home-add-project-row"
                          class="mt-1 disabled:opacity-60"
                          disabled={isServerFailed(props.serverHealth(server()))}
                          onClick={() => props.onChooseProject(server())}
                        >
                          <Icon name="folder-add-left" />
                          <span class={HOME_PROJECT_NAV_LABEL}>{props.language.t("home.project.add")}</span>
                        </HomeProjectNavButton>
                      </Show>
                    </Show>
                  </div>
                )}
              </Show>
            }
          >
            <div class={`flex min-w-0 flex-col ${props.dropdown ? "gap-1" : "gap-4 pr-3"}`}>
              <For each={props.servers}>
                {(item) => {
                  const projects = () => props.projectsForServer(item)
                  const closed = () => props.closedProjectsForServer(item)
                  const healthy = () => isServerHealthy(props.serverHealth(item))
                  const hasProjects = () => projects().length > 0 || closed().length > 0
                  const collapsed = () => props.collapsed(item)
                  const authentication = () => signInRequired(item, props.serverHealth(item))

                  return (
                    <div class="flex min-w-0 flex-col gap-1">
                      <HomeServerRow
                        server={item}
                        {...props}
                        {...contextMenuProps}
                        selected={props.selection.server === ServerConnection.key(item) && !props.selection.directory}
                        collapsed={collapsed()}
                        health={props.serverHealth(item)}
                      />
                      <Show when={authentication() || connecting(item)}>
                        <div class="mx-3 h-px bg-v2-border-border-base" />
                        <div class="px-1.5 py-1">
                          <Button
                            data-action="home-server-authenticate"
                            class="w-full"
                            size="small"
                            variant="neutral"
                            disabled={connecting(item)}
                            aria-busy={connecting(item)}
                            onClick={() => props.onAuthenticateServer?.(item)}
                          >
                            <Show when={connecting(item)}>
                              <Loader class="size-3.5" />
                            </Show>
                            {props.language.t(
                              connecting(item) ? "server.status.connecting" : "server.action.authenticate",
                            )}
                          </Button>
                        </div>
                      </Show>
                      <Show when={healthy() && !authentication() && !connecting(item) && hasProjects() && !collapsed()}>
                        <div class="mx-3 h-px bg-v2-border-border-base" />
                        <Show when={projects().length > 0}>
                          <HomeProjectList {...props} {...contextMenuProps} server={item} items={projects()} />
                        </Show>
                        <Show when={closed().length > 0}>
                          <HomeProjectList {...props} {...contextMenuProps} server={item} items={closed()} closed />
                        </Show>
                      </Show>
                    </div>
                  )
                }}
              </For>
            </div>
          </Show>
        </div>
      </div>
      <HomeUtilityNav
        class="mb-8 mt-4 hidden shrink-0 lg:flex"
        classList={{ "!hidden": !!props.dropdown }}
        onOpenSettings={props.onOpenSettings}
        onOpenHelp={props.onOpenHelp}
        automations={props.automations}
        language={props.language}
      />
    </aside>
  )
}

export type HomeAutomationsEntry = { open: () => void }

export function HomeUtilityNav(props: {
  class?: string
  classList?: Record<string, boolean>
  onOpenSettings: () => void
  onOpenHelp: () => void
  automations?: HomeAutomationsEntry
  language: ReturnType<typeof useLanguage>
}) {
  return (
    <div
      class={`${props.class ?? ""} min-w-0 flex-row justify-between gap-1 lg:flex-col lg:justify-start lg:pr-3 [&>button]:w-auto lg:[&>button]:w-full`}
      classList={props.classList}
    >
      <Show when={props.automations}>
        <HomeProjectNavButton
          type="button"
          data-action="home-automations"
          class="text-v2-text-text-faint [&>[data-slot=icon-svg]]:text-v2-icon-icon-muted"
          onClick={() => props.automations?.open()}
        >
          <Icon name="clock" />
          <span class={HOME_PROJECT_NAV_LABEL}>{props.language.t("automations.title")}</span>
        </HomeProjectNavButton>
      </Show>
      <HomeProjectNavButton
        type="button"
        class="text-v2-text-text-faint [&>[data-slot=icon-svg]]:text-v2-icon-icon-muted"
        onClick={props.onOpenSettings}
      >
        <Icon name="settings-gear" />
        <span class={HOME_PROJECT_NAV_LABEL}>{props.language.t("sidebar.settings")}</span>
      </HomeProjectNavButton>
      <HomeProjectNavButton
        type="button"
        class="text-v2-text-text-faint [&>[data-slot=icon-svg]]:text-v2-icon-icon-muted"
        onClick={props.onOpenHelp}
      >
        <Icon name="help" />
        <span class={HOME_PROJECT_NAV_LABEL}>{props.language.t("sidebar.help")}</span>
      </HomeProjectNavButton>
    </div>
  )
}

function HomeServerRow(props: {
  language: HomeProjectsViewProps["language"]
  serverLabel: HomeProjectsViewProps["serverLabel"]
  projectsForServer: HomeProjectsViewProps["projectsForServer"]
  closedProjectsForServer: HomeProjectsViewProps["closedProjectsForServer"]
  contextMenuOpen: HomeProjectsContextMenuProps["contextMenuOpen"]
  onFocusServer: HomeProjectsViewProps["onFocusServer"]
  onToggleCollapsed: HomeProjectsViewProps["onToggleCollapsed"]
  onEditServer: HomeProjectsViewProps["onEditServer"]
  canRemoveServer: HomeProjectsViewProps["canRemoveServer"]
  onRemoveServer: HomeProjectsViewProps["onRemoveServer"]
  canHideServer: HomeProjectsViewProps["canHideServer"]
  onHideServer: HomeProjectsViewProps["onHideServer"]
  onSetContextMenuOpen: HomeProjectsContextMenuProps["onSetContextMenuOpen"]
  onChooseProject: HomeProjectsViewProps["onChooseProject"]
  server: ServerConnection.Any
  selected: boolean
  collapsed: boolean
  health: ServerHealth | undefined
}) {
  const healthy = () => isServerHealthy(props.health)
  const authentication = () => signInRequired(props.server, props.health)
  const incompatible = () => isServerIncompatible(props.health)

  const canToggle = () =>
    healthy() &&
    (props.projectsForServer(props.server).length > 0 || props.closedProjectsForServer(props.server).length > 0)

  const contextMenuID = () => serverContextMenuID(props.server)
  onCleanup(() => {
    const id = contextMenuID()

    if (props.contextMenuOpen(id)) props.onSetContextMenuOpen(id, false)
  })

  return (
    <Tooltip
      appearance="large"
      contentClass="max-w-80 break-words"
      placement="top"
      class="flex h-7 w-full min-w-0"
      inactive={!incompatible() && !authentication()}
      value={
        authentication()
          ? props.language.t("server.status.authentication")
          : props.language.t("server.row.incompatible", { version: selectServerVersion(props.health) ?? "1" })
      }
    >
      <div
        class="group/server relative flex h-7 w-full min-w-0 items-center rounded-[6px]"
        data-home-row
        data-dimmed={!healthy() && !incompatible()}
        data-selected={props.selected ? "" : undefined}
      >
        <HomeProjectNavButton
          type="button"
          data-selected={props.selected ? "" : undefined}
          disabled={!healthy() && !authentication()}
          onClick={() => props.onFocusServer(props.server)}
        >
          <span
            data-action="home-server-collapse"
            class={`
            -ml-0.5 -mr-1.5 inline-flex size-5 shrink-0 items-center justify-center
            rounded-[4px] text-v2-icon-icon-muted
          `}
            classList={{
              "hover:bg-v2-overlay-simple-overlay-hover": canToggle(),
              "cursor-default opacity-40": !canToggle(),
            }}
            aria-label={
              props.collapsed ? props.language.t("home.server.expand") : props.language.t("home.server.collapse")
            }
            aria-disabled={!canToggle()}
            aria-expanded={canToggle() ? !props.collapsed : undefined}
            onClick={(event) => {
              event.preventDefault()
              event.stopPropagation()

              if (!canToggle()) return
              props.onToggleCollapsed(props.server)
            }}
            onPointerDown={(event) => event.preventDefault()}
          >
            <Icon
              name="chevron-down"
              class="transition-transform duration-150 ease-in-out"
              style={{ transform: `rotate(${props.collapsed || !canToggle() ? -90 : 0}deg)` }}
            />
          </span>
          <div class="flex size-4 shrink-0 items-center justify-center -mr-0.5">
            <ServerHealthIndicator health={props.health} />
          </div>
          <span
            data-slot="home-row-label"
            class="flex min-w-0 flex-1 items-center gap-1"
            classList={{ "opacity-60": !healthy() && !incompatible() }}
          >
            <span class="min-w-0 overflow-hidden text-ellipsis whitespace-nowrap">
              {props.serverLabel(props.server)}
            </span>
            <Show when={props.server.label}>
              {(label) => (
                <span
                  class={`
                  shrink-0 rounded-[3px] border border-v2-border-border-base px-1 py-0.5
                  text-[9px] leading-none text-v2-text-text-muted
                `}
                >
                  {label()}
                </span>
              )}
            </Show>
          </span>
        </HomeProjectNavButton>
        <div
          data-slot="home-row-actions"
          class={`
          hover-reveal absolute bottom-0 right-1 top-0 flex items-center gap-1 rounded-r-[6px] pl-2
          group-hover/server:opacity-100 focus-within:opacity-100 data-[menu=true]:opacity-100
        `}
          data-menu={props.contextMenuOpen(contextMenuID())}
        >
          <ServerRowMenuView
            server={props.server}
            labels={serverMenuLabels(props.language)}
            canRemove={props.canRemoveServer(props.server)}
            canHide={props.canHideServer(props.server)}
            onEdit={props.onEditServer}
            onRemove={() => props.onRemoveServer(props.server)}
            onHide={() => props.onHideServer(props.server)}
            open={props.contextMenuOpen(contextMenuID())}
            onOpenChange={(open) => props.onSetContextMenuOpen(contextMenuID(), open)}
          />
          <Tooltip class="flex shrink-0 items-center" placement="bottom" value={props.language.t("home.project.add")}>
            <IconButton
              data-action="home-add-project"
              variant="ghost-muted"
              size="small"
              icon={<Icon name="folder-add-left" />}
              aria-label={props.language.t("home.project.add")}
              disabled={isServerFailed(props.health) && !authentication()}
              onClick={() => props.onChooseProject(props.server)}
            />
          </Tooltip>
        </div>
      </div>
    </Tooltip>
  )
}

type HomeProjectsContextMenuProps = {
  contextMenuOpen: (id: string) => boolean
  onSetContextMenuOpen: (id: string, open: boolean) => void
}

type HomeProjectListProps = HomeProjectsViewProps &
  HomeProjectsContextMenuProps & {
    server: ServerConnection.Any
    items: LocalProject[]
    // Closed rows render dimmed with a Closed label; they stay selectable and reopen from their menu.
    closed?: boolean
  }

function HomeProjectList(props: HomeProjectListProps) {
  const [hover, setHover] = createStore({ active: false })

  // The server orders projects by recent activity. While the pointer is over the list, rows keep their places so
  // nothing moves under the cursor; new projects join at the end and the server order returns on leave.
  const worktrees = createMemo<string[]>((previous) => {
    const next = props.items.map((project) => project.worktree)

    if (!hover.active) return next
    const present = new Set(next)
    const kept = previous.filter((worktree) => present.has(worktree))
    const known = new Set(kept)

    return [...kept, ...next.filter((worktree) => !known.has(worktree))]
  }, [])

  return (
    <div
      class="flex min-w-0 flex-col gap-1"
      onPointerEnter={() => setHover("active", true)}
      onPointerLeave={() => setHover("active", false)}
    >
      {/* Keyed on worktree strings: the project objects are recreated on every sync update, so iterating them
          directly would remount every row. */}
      <For each={worktrees()}>{(worktree) => <HomeProjectSlot {...props} worktree={worktree} />}</For>
    </div>
  )
}

function HomeProjectSlot(props: HomeProjectListProps & { worktree: string }) {
  const initial = props.items.find((item) => item.worktree === props.worktree)

  if (!initial) return

  const project = createMemo<LocalProject>(
    (previous) => props.items.find((item) => item.worktree === props.worktree) ?? previous,
    initial,
  )

  return (
    <HomeProjectRow
      {...props}
      project={project()}
      server={props.server}
      selected={
        props.selection.server === ServerConnection.key(props.server) && props.selection.directory === props.worktree
      }
      unread={props.hasUnread(props.server, project())}
    />
  )
}

function HomeProjectEmpty(props: HomeProjectsViewProps & { server: ServerConnection.Any }) {
  const unreachable = () => isServerFailed(props.serverHealth(props.server))

  return (
    <HomeProjectNavButton
      type="button"
      data-action="home-add-project-row"
      class="disabled:opacity-60 [&>[data-slot=icon-svg]]:text-v2-icon-icon-muted"
      disabled={unreachable()}
      onClick={() => props.onChooseProject(props.server)}
    >
      <Icon name="folder-add-left" />
      <span class={HOME_PROJECT_NAV_LABEL}>{props.language.t("home.project.add")}</span>
    </HomeProjectNavButton>
  )
}

function HomeProjectRow(
  props: HomeProjectsViewProps &
    HomeProjectsContextMenuProps & {
      project: LocalProject
      server: ServerConnection.Any
      selected: boolean
      unread: boolean
      closed?: boolean
    },
) {
  const serverUnreachable = () => isServerFailed(props.serverHealth(props.server))

  const contextMenuID = () => projectContextMenuID(props.server, props.project.worktree)
  onCleanup(() => {
    const id = contextMenuID()

    if (props.contextMenuOpen(id)) props.onSetContextMenuOpen(id, false)
  })

  return (
    <div
      class="group/project relative flex h-7 min-w-0 items-center rounded-[6px]"
      classList={{ "opacity-60": props.closed }}
      data-home-row
      data-dimmed={serverUnreachable()}
      data-closed={props.closed ? "" : undefined}
      data-selected={props.selected ? "" : undefined}
      onContextMenu={(event) => {
        event.preventDefault()
        props.onSetContextMenuOpen(contextMenuID(), true)
      }}
    >
      <HomeProjectNavButton
        type="button"
        data-component="home-project-row"
        class="disabled:opacity-60"
        data-selected={props.selected ? "" : undefined}
        aria-current={props.selected ? "page" : undefined}
        disabled={serverUnreachable()}
        onClick={() => props.onSelectProject(props.server, props.project.worktree)}
      >
        <HomeProjectAvatar project={props.project} />
        <span data-slot="home-row-label" class="flex min-w-0 flex-1 items-center gap-1">
          <span class="min-w-0 overflow-hidden text-ellipsis whitespace-nowrap">{displayName(props.project)}</span>
          <Show when={props.closed}>
            <span
              class={`
                shrink-0 rounded-[3px] border border-v2-border-border-base px-1 py-0.5
                text-[9px] leading-none text-v2-text-text-muted
              `}
            >
              {props.language.t("home.project.closed")}
            </span>
          </Show>
        </span>
      </HomeProjectNavButton>
      <div
        data-slot="home-row-actions"
        class={`
          hover-reveal absolute bottom-0 right-1 top-0 flex items-center gap-1 rounded-r-[6px] pl-2
          group-hover/project:opacity-100 focus-within:opacity-100 data-[menu=true]:opacity-100
        `}
        data-menu={props.contextMenuOpen(contextMenuID())}
      >
        <Menu
          gutter={6}
          modal={false}
          placement="bottom-end"
          open={props.contextMenuOpen(contextMenuID())}
          onOpenChange={(open) => props.onSetContextMenuOpen(contextMenuID(), open)}
        >
          <Menu.Trigger
            as={IconButton}
            data-action="home-project-menu"
            variant="ghost-muted"
            size="small"
            icon={<Icon name="outline-dots" />}
            aria-label={props.language.t("common.moreOptions")}
          />
          <Menu.Portal>
            <Menu.Content>
              <ProjectMenuItems {...props} />
            </Menu.Content>
          </Menu.Portal>
        </Menu>
        <IconButton
          data-action="home-project-new-session"
          variant="ghost-muted"
          size="small"
          icon={<Icon name="edit" />}
          aria-label={props.language.t("command.session.new")}
          onClick={() => props.onOpenProjectNewSession(props.server, props.project.worktree)}
        />
      </div>
    </div>
  )
}

function HomeProjectNavButton(props: JSX.ButtonHTMLAttributes<HTMLButtonElement>) {
  const [local, rest] = splitProps(props, ["class", "classList", "children"])

  return (
    <button
      {...rest}
      data-slot="home-project-nav-button"
      class={`
        flex h-7 min-w-0 w-full shrink-0 cursor-default items-center gap-2 rounded-[6px] bg-transparent px-1.5 text-left
        text-v2-text-text-muted [font-weight:440] transition-[background-color,color] duration-[120ms] ease-in-out
        hover:bg-v2-background-bg-layer-01 hover:text-v2-text-text-base
        data-[selected]:bg-v2-background-bg-layer-03 data-[selected]:text-v2-text-text-base
        data-[selected]:hover:bg-v2-background-bg-layer-03
        ${local.class ?? ""}
      `}
      classList={local.classList}
    >
      {local.children}
    </button>
  )
}

function HomeProjectAvatar(props: { project: LocalProject; outline?: boolean }) {
  const name = createMemo(() => displayName(props.project))

  return (
    <ProjectAvatar
      fallback={name()}
      src={props.outline ? undefined : getProjectAvatarSource(props.project.id, props.project.icon)}
      variant={props.outline ? "outline" : getProjectAvatarVariant(props.project.icon?.color)}
      generated={props.outline ? undefined : getProjectAvatarGenerated(props.project)}
    />
  )
}
