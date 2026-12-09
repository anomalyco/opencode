import { onCleanup, Show } from "solid-js"
import { Icon } from "@opencode/ui/icon"
import type { Plugin, PanelTab } from "@opencode/plugin/gui"
import { BuiltinPanel } from "@opencode/plugin/gui/builtin"
import { McpAppPanel } from "@opencode/session-ui/tools/mcp-app-panel"
import { McpAppPanelContent } from "@opencode/session-ui/tools/mcp-app-view"
import type definition from "./index"

// The side panel's tabs for MCP App views the timeline put there, one per view, so a view stays put while the timeline
// scrolls. Closing a tab gives its view back to the timeline.
const setup: Plugin.Setup<typeof definition> = (ctx) => {
  const key = (id: string) => `${ctx.id}:${id}`
  // The views belong to the routed session, which is the one whose timeline put them there.
  const session = () => ctx.sessions.current()
  // Sessions whose side region a view opened, so taking their last view out closes it again.
  const opened = new Set<string>()

  onCleanup(
    McpAppPanel.connect({
      show: (view) => {
        const current = session()

        if (!current) return

        if (!ctx.layout.side.opened(current)) opened.add(current.key)
        ctx.layout.open(key(view.id), current, { tab: "select" })
      },
      close: (view) => {
        const current = session()

        if (!current) return
        ctx.layout.close(key(view.id), current)

        if (!opened.has(current.key) || McpAppPanel.list(view.sessionID).length > 0) return
        opened.delete(current.key)

        if (ctx.layout.side.opened(current)) ctx.layout.side.toggle(current)
      },
    }),
  )

  // Tab objects by view id, reused so strip updates do not rebuild a trigger.
  const tabs = new Map<string, PanelTab>()
  const title = (id: string) => ctx.t("tab.title", { server: McpAppPanel.get(id)?.call.server ?? "" })

  ctx.add(BuiltinPanel, {
    id: "main",
    region: "side",
    // Room for a dashboard-sized view while the conversation stays readable beside it.
    width: 520,
    transient: true,
    list: (input) =>
      input.open.flatMap((id) => {
        if (!McpAppPanel.has(id)) return []

        const tab = tabs.get(id) ?? {
          id,
          get title() {
            return title(id)
          },
          label: () => (
            <div class="flex min-w-0 items-center gap-1.5">
              <Icon name="layout-right" class="shrink-0" />
              <span class="truncate">{title(id)}</span>
            </div>
          ),
        }

        tabs.set(id, tab)

        return [tab]
      }),
    render: (props) => (
      <Show when={McpAppPanel.get(props.tab.id)} keyed>
        {(view) => (
          <div class="flex min-h-0 flex-1 flex-col p-2">
            <McpAppPanelContent view={view} />
          </div>
        )}
      </Show>
    ),
    close: (input) => {
      McpAppPanel.release(input.tab.id)
      tabs.delete(input.tab.id)
    },
  })
}

export default setup
