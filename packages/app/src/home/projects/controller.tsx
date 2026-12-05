import { useDirectoryPicker } from "@/workspaces/selection/picker"
import { useServerActionsController } from "@/servers/registry/controller"
import { useSettingsCommand } from "@/settings/command"
import { useLanguage } from "@/runtime/i18n/language"
import { usePlatform } from "@/runtime/platform/platform"
import { ServerConnection } from "@/runtime/server/registry"
import { isServerFailed } from "@/runtime/server/health-machine"
import { homeProjectDirectories } from "@/shell/layout/helpers"
import type { LocalProject } from "@/shell/state/layout"
import { Persist, persisted } from "@/runtime/persistence/storage"
import { createResource } from "solid-js"
import { Schema } from "effect"
import { Persistence } from "@/runtime/persistence/schema"
import type { HomeController } from "../model"
import { createProjectActions } from "./actions"
import type { HomeAutomationsEntry } from "./view"

export type HomeProjectsUtility = { settings: () => void; help: () => void; automations?: HomeAutomationsEntry }

export const HomeServersSchema = Schema.Struct({
  collapsed: Persistence.record(Persistence.fallback(Schema.Boolean, () => false)),
})

// Automations come from the shell's AutomationSource; surfaces mounted without it (pages) leave the entry out.
export function createHomeProjectsController(home: HomeController, options?: { automations?: HomeAutomationsEntry }) {
  const platform = usePlatform()

  const pickDirectory = useDirectoryPicker()

  const language = useLanguage()

  const openSettings = useSettingsCommand()

  const serverManagement = useServerActionsController()

  const actions = createProjectActions()

  const [_state, setState, _, ready] = persisted(Persist.global("home.servers"), HomeServersSchema, { collapsed: {} })

  const [state] = createResource(
    () => ready.promise ?? Promise.resolve(),
    (promise) => promise.then(() => _state),
    { initialValue: _state },
  )

  function choose(conn: ServerConnection.Any) {
    pickDirectory({
      server: conn,
      title: language.t("command.project.open"),
      multiple: true,
      onSelect: (result) => home.project.add(conn, homeProjectDirectories(result)),
    })
  }

  const utility: HomeProjectsUtility = {
    settings: openSettings,
    help: () => platform.openExternal("https://opencode.ai/desktop-feedback"),
  }

  if (options?.automations) utility.automations = options.automations

  return {
    copy: {
      language,
    },
    selection: {
      value: home.selection.value,
    },
    server: {
      list: home.server.list,
      health: home.server.health,
      label: home.server.label,
      projects: home.project.forServer,
      closedProjects: home.project.closedForServer,
      collapsed: (conn: ServerConnection.Any) => state().collapsed[ServerConnection.key(conn)] ?? false,
      toggleCollapsed: (conn: ServerConnection.Any) => {
        const key = ServerConnection.key(conn)
        setState("collapsed", key, !state().collapsed[key])
      },
      canRemove: (conn: ServerConnection.Any) => serverManagement.connection.canRemove(ServerConnection.key(conn)),
      remove: (conn: ServerConnection.Any) => serverManagement.connection.remove(ServerConnection.key(conn)),
      canHide: (conn: ServerConnection.Any) => serverManagement.connection.canHide(ServerConnection.key(conn)),
      hide: (conn: ServerConnection.Any) => serverManagement.connection.setHidden(ServerConnection.key(conn), true),
      edit: actions.editServer,
      authenticate: actions.authenticate,
      focus: (conn: ServerConnection.Any) => {
        if (actions.authenticate(conn, (next) => home.selection.focusServer(next))) return
        home.selection.focusServer(conn)
      },
    },
    project: {
      list: home.project.list,
      select: (conn: ServerConnection.Any, directory: string) => {
        if (actions.authenticate(conn, (next) => home.project.select(next, directory))) return
        home.project.select(conn, directory)
      },
      add: home.project.add,
      openNewSession: actions.openNewSession,
      canImportSession: actions.canImportSession,
      importingSession: actions.importingSession,
      importSession: actions.importSession,
      edit: actions.edit,
      hasUnread: actions.hasUnread,
      clearNotifications: actions.clearNotifications,
      choose: (conn: ServerConnection.Any) => {
        if (actions.authenticate(conn, (next) => choose(next))) return

        if (isServerFailed(home.server.health(conn))) return
        choose(conn)
      },
      hide: actions.hide,
      reopen: (conn: ServerConnection.Any, project: LocalProject) => {
        if (actions.authenticate(conn, (next) => home.project.reopen(next, project.worktree))) return
        home.project.reopen(conn, project.worktree)
      },
      canReveal: actions.canReveal,
      reveal: actions.reveal,
    },
    utility,
  }
}

export type HomeProjectsController = ReturnType<typeof createHomeProjectsController>
