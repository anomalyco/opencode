import { Tabs } from "@opencode/ui/tabs"
import { useDialog } from "@opencode/ui/context/dialog"
import { createEffect, createMemo, For, on, onCleanup, onMount, Show, Switch, Match, type Accessor } from "solid-js"
import { createStore } from "solid-js/store"
import { useLanguage } from "@/runtime/i18n/language"
import { useTabs } from "@/shell/tabs/tabs"
import { useGlobal, useServerCtx } from "@/runtime/server/runtime"
import { ServerConnection } from "@/runtime/server/registry"
import type { LocalProject } from "@/shell/state/layout"
import { DialogServer } from "@/servers/connect/dialog"
import { LocationProvider } from "@/workspaces/location"
import { SettingsGeneral } from "./general/general"
import { SettingsAppearance } from "./appearance/appearance"
import { experimentalSettingsAvailable, SettingsExperimental } from "./experimental/experimental"
import { SettingsKeybinds } from "./keybinds/keybinds"
import { SettingsNotifications } from "./notifications/notifications"
import { SettingsProviders } from "./providers/providers"
import { SettingsModels } from "./models/models"
import { SettingsSecrets } from "./secrets/secrets"
import { SettingsServerGeneral, SettingsServerList } from "./servers/servers"
import { SettingsServerSwitcher } from "./servers/switcher"
import { SettingsServerUnavailable } from "./servers/unavailable"
import { useSettingsServers, useSettingsServersLoaded } from "./servers/inventory"
import { serverPagesConnection } from "./servers/machine"
import { SettingsWorkspaces } from "./workspaces/workspaces"
import { useWorkspacesPrefetch } from "./workspaces/queries"
import { SettingsProjects } from "./workspaces/projects"
import { SettingsExtensions } from "./providers/extensions"
import { SettingsAbout } from "./about/about"
import { SettingsServerDataScope } from "./server-scope"
import { SettingsNavigation, type SettingsNavGroup } from "./navigation"
import { SettingsProjectGeneral } from "./workspaces/project"
import { ProjectSettingsExtensions } from "./workspaces/project-extensions"
import { useSettings } from "./model"
import { useSettingsSurface } from "./surface"
import { settingsViewRedirect } from "./route"
import { pageIcons, pageLabels } from "./pages"
import { PluginSettingsPages } from "@/runtime/plugin/settings-page-view"
import "@/settings/settings.css"

const rootClientTabs = [
  { value: "general", icon: pageIcons.general, label: "settings.tab.preferences" },
  { value: "appearance", icon: pageIcons.appearance, label: "settings.general.section.appearance" },
  { value: "notifications", icon: pageIcons.notifications, label: "settings.tab.notifications" },
  { value: "shortcuts", icon: pageIcons.shortcuts, label: "settings.tab.shortcuts" },
] as const

const serverTabs = [
  { value: "providers", icon: pageIcons.providers, label: "settings.providers.title" },
  { value: "models", icon: pageIcons.models, label: "settings.models.title" },
  { value: "secrets", icon: pageIcons.secrets, label: "settings.tab.secrets" },
  { value: "extensions", icon: pageIcons.extensions, label: "settings.tab.extensions" },
  { value: "projects", icon: pageIcons.projects, label: "settings.tab.projects" },
  { value: "workspaces", icon: pageIcons.workspaces, label: "settings.tab.workspaces" },
] as const

// The heading of each per-server page, which its unreachable state keeps.
const serverPages = {
  providers: { title: "settings.providers.title", description: "settings.providers.description" },
  models: { title: "settings.models.title", description: "settings.models.description" },
  secrets: { title: "settings.secrets.title", description: "settings.secrets.description" },
  extensions: { title: "settings.tab.extensions", description: "settings.extensions.description" },
  projects: { title: "settings.projects.title", description: "settings.projects.description" },
  workspaces: { title: "settings.tab.workspaces", description: "settings.workspaces.description" },
} as const

const experimentalTab = [
  { value: "experimental", icon: pageIcons.experimental, label: "settings.tab.experimental" },
] as const

const aboutTab = [{ value: "about", icon: pageIcons.about, label: "settings.tab.about" }] as const

const nestedProjectTabs = [
  { value: "general", icon: pageIcons.projects, label: "settings.general.section.general" },
  { value: "workspaces", icon: pageIcons.workspaces, label: "settings.tab.workspaces" },
  { value: "extensions", icon: pageIcons.extensions, label: "settings.tab.extensions" },
] as const

export function SettingsScreen() {
  const surface = useSettingsSurface()
  const dialog = useDialog()
  const servers = useSettingsServers()
  const loaded = useSettingsServersLoaded()
  const global = useGlobal()
  let root: HTMLDivElement | undefined

  onMount(() => {
    root?.focus({ preventScroll: true })
    onCleanup(surface.search.attach(root!))
  })
  createEffect(() => surface.search.sync(surface.view()))
  createEffect(
    on(
      createMemo(() => surface.view().type),
      () =>
        queueMicrotask(() => {
          const target = surface.search.expanded()
            ? root?.querySelector<HTMLInputElement>(".settings-search input")
            : root

          target?.focus({ preventScroll: true })
        }),
      { defer: true },
    ),
  )

  const connection = (key: string) => servers().find((item) => item.key === key)

  const project = (server: ServerConnection.Any, directory: string) =>
    global
      .serverCtx(ServerConnection.key(server))
      ?.projects.list()
      .find((item) => item.worktree === directory)

  const targetServer = createMemo(() => {
    const view = surface.view()

    if (view.type !== "project") return undefined
    const server = connection(view.server)

    return server && serverPagesConnection(server.availability)
  })

  const targetProject = createMemo(() => {
    const view = surface.view()
    const server = targetServer()

    if (view.type !== "project" || !server) return undefined

    return project(server, view.project)
  })

  createEffect(() => {
    const next = settingsViewRedirect({
      view: surface.view(),
      loaded: loaded(),
      servers: servers().map((item) => ({ key: item.key, availability: item.availability.status })),
    })

    if (next) surface.replace(next)
  })

  return (
    <div
      ref={root}
      data-testid="settings-screen"
      class="settings-screen"
      tabIndex={-1}
      onKeyDown={(event) => {
        if (event.key !== "Escape" || event.defaultPrevented || dialog.active) return
        event.preventDefault()
        surface.search.escape()
      }}
    >
      <Switch>
        <Match when={surface.view().type === "root"}>
          <RootSettings />
        </Match>
        <Match when={surface.view().type === "project"}>
          <Show when={targetServer()} keyed>
            {(server) => (
              <Show when={targetProject()}>{(project) => <ProjectSettings server={server} project={project()} />}</Show>
            )}
          </Show>
        </Match>
      </Switch>
    </div>
  )
}

function RootSettings() {
  const language = useLanguage()
  const dialog = useDialog()
  const settings = useSettings()
  const surface = useSettingsSurface()
  const inventory = useSettingsServers()

  const [state, setState] = createStore<{ worktreeFilterReset: number; modelProvider: string | undefined }>({
    worktreeFilterReset: 0,
    modelProvider: undefined,
  })

  const multiple = createMemo(() => inventory().length > 1)

  // The selected server while its pages can load; an unreachable one shows its pages' unavailable state instead.
  const reachable = createMemo(() => {
    const entry = surface.server()

    return entry && serverPagesConnection(entry.availability)
  })

  const prefetchWorkspaces = useWorkspacesPrefetch(reachable)
  const activeDirectory = useSettingsDirectory(reachable)
  createEffect(() => {
    const view = surface.view()

    if (view.type !== "root") return

    if (view.tab === "experimental" && !experimentalSettingsAvailable) surface.open("general")

    if (view.tab === "secrets" && !settings.general.envSecrets()) surface.open("general")
  })

  const selectServer = (server: ServerConnection.Any) => surface.selectServer(ServerConnection.key(server))

  const addServer = () => void dialog.push(() => <DialogServer mode="add" onSave={selectServer} />)

  const pluginTabs = (include: (page: { id: string; group?: "about" }) => boolean) =>
    surface.plugins
      .pages()
      .filter((item) => include(item.value))
      .map((item) => ({ value: item.value.id, icon: item.value.icon ?? pageIcons.extensions, label: item.value.title }))

  const groups = createMemo<SettingsNavGroup[]>(() =>
    [
      { items: rootClientTabs.map((item) => ({ ...item, label: language.t(item.label) })) },
      {
        items: [
          ...serverTabs.flatMap((item) =>
            item.value === "secrets" && !settings.general.envSecrets()
              ? []
              : [
                  {
                    ...item,
                    label: language.t(item.label),
                    onPrefetch: item.value === "workspaces" ? prefetchWorkspaces : undefined,
                  },
                ],
          ),
          {
            value: "servers",
            icon: pageIcons.servers,
            label: language.t(multiple() ? "settings.tab.servers" : pageLabels.servers),
          },
          // Pairing is a built-in plugin page, but it belongs with Servers rather than with other plugins' pages.
          ...pluginTabs((page) => page.id === "pairing"),
        ],
      },
      { items: pluginTabs((page) => !page.group && page.id !== "pairing") },
      {
        items: [
          ...pluginTabs((page) => page.group === "about"),
          ...(experimentalSettingsAvailable
            ? experimentalTab.map((item) => ({ ...item, label: language.t(item.label) }))
            : []),
          ...aboutTab.map((item) => ({ ...item, label: language.t(item.label) })),
        ],
      },
    ].filter((group) => group.items.length > 0),
  )

  const change = (value: string) => {
    if (value === "workspaces") setState("worktreeFilterReset", (current) => current + 1)
    surface.select(value)
  }

  return (
    <SettingsNavigation
      value={surface.view().tab}
      groups={groups()}
      backLabel={language.t("settings.backToApp")}
      onBack={() => surface.close()}
      onChange={change}
    >
      <Tabs.Content value="general" class="settings-panel">
        <SettingsGeneral />
      </Tabs.Content>
      <Tabs.Content value="appearance" class="settings-panel">
        <SettingsAppearance />
      </Tabs.Content>
      <Tabs.Content value="notifications" class="settings-panel">
        <SettingsNotifications />
      </Tabs.Content>
      <Tabs.Content value="shortcuts" class="settings-panel">
        <SettingsKeybinds active={surface.view().tab === "shortcuts"} />
      </Tabs.Content>
      <PluginSettingsPages />
      <Tabs.Content value="experimental" class="settings-panel">
        <SettingsExperimental />
      </Tabs.Content>
      <Tabs.Content value="about" class="settings-panel settings-about">
        <SettingsAbout active={surface.view().tab === "about"} />
      </Tabs.Content>
      <Show
        when={reachable()}
        keyed
        fallback={
          <Show when={surface.server()}>
            {(entry) => (
              <For each={serverTabs}>
                {(item) => (
                  <Tabs.Content value={item.value} class="settings-panel">
                    <SettingsServerUnavailable
                      entry={entry()}
                      title={language.t(serverPages[item.value].title)}
                      description={language.t(serverPages[item.value].description)}
                      headerAction={<SettingsServerSwitcher />}
                      onManage={() => surface.openServers(entry().key)}
                      onServerChange={selectServer}
                    />
                  </Tabs.Content>
                )}
              </For>
            )}
          </Show>
        }
      >
        {(server) => (
          <SettingsServerDataScope server={server}>
            <Tabs.Content value="providers" class="settings-panel">
              <SettingsProviders
                directory={undefined}
                headerAction={<SettingsServerSwitcher />}
                onSelectProvider={(providerID) => {
                  setState("modelProvider", providerID)
                  surface.select("models")
                }}
              />
            </Tabs.Content>
            <Tabs.Content value="models" class="settings-panel">
              <SettingsModels
                active={surface.view().tab === "models"}
                provider={state.modelProvider}
                headerAction={<SettingsServerSwitcher />}
                onConsumeTarget={() => setState("modelProvider", undefined)}
              />
            </Tabs.Content>
            <Tabs.Content value="secrets" class="settings-panel">
              <SettingsSecrets active={surface.view().tab === "secrets"} headerAction={<SettingsServerSwitcher />} />
            </Tabs.Content>
            <Tabs.Content value="extensions" class="settings-panel">
              <SettingsExtensions
                directory={activeDirectory()}
                subtab={surface.view().subtab}
                headerAction={<SettingsServerSwitcher />}
                onSubtab={(value) => surface.subtab(value)}
              />
            </Tabs.Content>
            <Tabs.Content value="projects" class="settings-panel">
              <SettingsProjects
                server={server}
                active={surface.view().tab === "projects"}
                headerAction={<SettingsServerSwitcher />}
                onOpenProject={(project) =>
                  surface.openProject({
                    server: ServerConnection.key(server),
                    project: project.worktree,
                  })
                }
              />
            </Tabs.Content>
            <Tabs.Content value="workspaces" class="settings-panel">
              <SettingsWorkspaces
                activeDirectory={activeDirectory()}
                resetProjectFilter={() => state.worktreeFilterReset}
                headerAction={<SettingsServerSwitcher />}
              />
            </Tabs.Content>
          </SettingsServerDataScope>
        )}
      </Show>
      <Tabs.Content value="servers" class="settings-panel">
        <Show
          when={multiple() ? undefined : inventory()[0]}
          fallback={
            <SettingsServerList
              servers={inventory()}
              selected={surface.server()?.key}
              onAddServer={addServer}
              onServerChange={selectServer}
            />
          }
        >
          {(entry) => <SettingsServerGeneral entry={entry()} onAddServer={addServer} />}
        </Show>
      </Tabs.Content>
    </SettingsNavigation>
  )
}

function ProjectSettings(props: { server: ServerConnection.Any; project: LocalProject }) {
  const language = useLanguage()
  const surface = useSettingsSurface()
  const activeDirectory = useSettingsDirectory(() => props.server)

  const prefetchWorkspaces = useWorkspacesPrefetch(
    () => props.server,
    () => props.project.id,
  )

  const groups: SettingsNavGroup[] = [
    {
      items: nestedProjectTabs.map((item) => ({
        ...item,
        label: language.t(item.label),
        onPrefetch: item.value === "workspaces" ? prefetchWorkspaces : undefined,
      })),
    },
  ]

  return (
    <SettingsServerDataScope server={props.server} directory={props.project.worktree}>
      <LocationProvider directory={props.project.worktree}>
        <SettingsNavigation
          value={surface.view().tab}
          groups={groups}
          backLabel={language.t("settings.backToProjects")}
          onBack={() => surface.back()}
          onChange={(value) => surface.select(value)}
        >
          <Tabs.Content value="general" class="settings-panel">
            <SettingsProjectGeneral
              server={props.server}
              project={props.project}
              onOpenServer={() => surface.openServers(ServerConnection.key(props.server))}
            />
          </Tabs.Content>
          <Tabs.Content value="workspaces" class="settings-panel">
            <SettingsWorkspaces projectID={props.project.id} activeDirectory={activeDirectory()} />
          </Tabs.Content>
          <Tabs.Content value="extensions" class="settings-panel">
            <ProjectSettingsExtensions subtab={surface.view().subtab} onSubtab={(value) => surface.subtab(value)} />
          </Tabs.Content>
        </SettingsNavigation>
      </LocationProvider>
    </SettingsServerDataScope>
  )
}

function useSettingsDirectory(server: Accessor<ServerConnection.Any | undefined>) {
  const surface = useSettingsSurface()
  const tabs = useTabs()
  const serverCtx = useServerCtx(server)

  return createMemo(() => {
    const current = server()

    if (!current) return undefined
    const key = ServerConnection.key(current)
    const route = surface.route()

    if (route.type === "session" && route.server === key)
      return serverCtx()?.data.session.get(route.sessionId)?.location.directory

    if (route.type !== "draft") return undefined
    const draft = tabs.store.find((item) => item.type === "draft" && item.draftID === route.draftID)

    return draft?.type === "draft" && draft.server === key ? draft.directory : undefined
  })
}
