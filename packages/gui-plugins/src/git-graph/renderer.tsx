import { lazy, onCleanup, Suspense } from "solid-js"
import { Icon } from "@opencode/ui/icon"
import {
  Command,
  MenuItem,
  Style,
  type MountedSession,
  type Plugin,
} from "@opencode/plugin/gui"
import { BuiltinPanel, onIdle, type BuiltinPanelTab } from "@opencode/plugin/gui/builtin"
import type GitGraph from "./index"

const TAB = "graph"

/**
 * The session side panel's read-only commit graph: the location's branches, tags and commits, with each commit's message
 * and metadata. The tab lists only for Git repositories whose location reports the `vcs_graph` flag, and only while the
 * server can answer `experimental.vcs.graph`.
 */
const setup: Plugin.Setup<typeof GitGraph> = (ctx) => {
  const sessions = ctx.sessions
  const layout = ctx.layout
  const key = `${ctx.id}:${TAB}`

  const GitGraphPanel = lazy(() =>
    Promise.all([import("./panel"), import("./git-graph.css?inline")]).then(([panel, css]) => {
      ctx.add(Style, css.default)

      return panel
    }),
  )

  onCleanup(onIdle(() => void GitGraphPanel.preload()))

  const enabled = (session: MountedSession) =>
    session.project?.vcs === "git" &&
    session.server.data.location.flags.list({ directory: session.directory })?.vcs_graph === true

  const current = () => {
    const session = sessions.current()

    return session && enabled(session) ? session : undefined
  }

  const tab: BuiltinPanelTab = {
    id: TAB,
    get title() {
      return ctx.t("tab.title")
    },
    label: () => (
      <div class="flex items-center gap-1.5">
        <Icon name="branch" />
        <span>{tab.title}</span>
      </div>
    ),
    dom: { tab: "session-side-panel-git-graph-tab", panel: "session-side-panel-git-graph-tabpanel" },
  }

  ctx.add(BuiltinPanel, {
    id: "main",
    region: "side",
    mobile: {
      get title() {
        return ctx.t("tab.title")
      },
      order: 40,
      kind: "menu",
      icon: "branch",
    },
    list: (input) => (enabled(input.session) ? [tab] : []),
    render: (props) => (
      <Suspense fallback={<div class="size-full" />}>
        <GitGraphPanel session={props.session} />
      </Suspense>
    ),
  })

  const show = () => {
    const session = current()

    if (session) layout.open(key, session, { tab: "select" })
  }

  ctx.add(
    Command,
    (): Command => ({
      id: "open",
      title: ctx.t("command.open"),
      group: ctx.t("command.category.view"),
      bind: "mod+shift+g",
      editable: true,
      enabled: current() !== undefined,
      run: show,
    }),
  )

  ctx.add(MenuItem, (): MenuItem | undefined => {
    const session = current()

    if (!session || layout.narrow()) return undefined

    return {
      menu: "session.panel",
      id: "open",
      title: ctx.t("menu.title"),
      opened: layout.state(key, session) !== "closed",
      icon: "branch",
      keybind: `${ctx.id}.open`,
      order: 30,
      run: show,
    }
  })
}

export default setup
