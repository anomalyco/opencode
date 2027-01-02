import { Plugin } from "@opencode/plugin/tui"
import { createMemo, createSignal, For, Show } from "solid-js"
import type { McpServer } from "@opencode/client"
import { DialogIntegration } from "../../component/dialog-integration"
import { flagEnabled } from "../../config/flag"
import { useConfig } from "../../config"
import { useTuiApp } from "../../context/runtime"
import { errorMessage } from "../../util/error"

// A thin strip above the composer listing the session's MCP servers (e.g. OpenCode Browse) with
// their connection status, so a connected browser tool is visible from the chat and can be
// disconnected without opening the MCP dialog. The mcp.status.changed event keeps the list fresh.
export function McpStatus(props: { context: Plugin.Context; sessionID: string }) {
  const config = useConfig()
  const app = useTuiApp()
  const session = createMemo(() => props.context.data.session.get(props.sessionID))
  const target = createMemo(() => session()?.location ?? props.context.data.location.default())
  const list = createMemo(() => props.context.data.location.mcp.server.list(target()) ?? [])
  const [busy, setBusy] = createSignal<ReadonlySet<string>>(new Set())

  // Auth-gated servers enter the integration flow; other inactive states retry the connection.
  const toggle = (server: McpServer) => {
    if (busy().has(server.name) || server.status.status === "pending") return
    if (server.status.status === "needs_auth" && server.integrationID) {
      props.context.ui.dialog.show(() => <DialogIntegration integrationID={server.integrationID} autoConnect />)
      return
    }
    setBusy((prev) => new Set(prev).add(server.name))
    const input = { server: server.name, location: { directory: target().directory } }
    const call =
      server.status.status === "connected"
        ? props.context.client.experimental.mcp.disconnect(input)
        : props.context.client.experimental.mcp.connect(input)
    void call
      .catch((error: unknown) =>
        props.context.ui.toast.show({ variant: "error", message: errorMessage(error) }),
      )
      .finally(() =>
        setBusy((prev) => {
          const next = new Set(prev)
          next.delete(server.name)
          return next
        }),
      )
  }

  const dot = (server: McpServer) => {
    if (server.status.status === "connected") return props.context.theme.text.feedback.success.base
    if (server.status.status === "failed") return props.context.theme.text.feedback.error.base
    if (server.status.status === "needs_auth") return props.context.theme.text.feedback.warning.base
    return props.context.theme.text.muted
  }

  const label = (server: McpServer) => {
    if (busy().has(server.name)) return "…"
    if (server.status.status === "connected") return "connected · disconnect"
    if (server.status.status === "pending") return "connecting"
    if (server.status.status === "failed") return "failed · retry"
    if (server.status.status === "needs_auth") return "sign in"
    return "disabled · connect"
  }

  return (
    <Show when={flagEnabled("mcp_indicator", config.data.experimental, app.channel) && list().length > 0}>
      <box flexDirection="row" gap={2} minWidth={0}>
        <text fg={props.context.theme.text.muted} wrapMode="none" flexShrink={0}>
          MCP
        </text>
        <For each={list()}>
          {(server) => (
            <box flexDirection="row" gap={1} minWidth={0} onMouseUp={() => toggle(server)}>
              <text flexShrink={0} style={{ fg: dot(server) }}>
                •
              </text>
              <text fg={props.context.theme.text.base} wrapMode="none" truncate flexShrink={1} minWidth={0}>
                <b>{server.name}</b>
              </text>
              <text fg={props.context.theme.text.muted} wrapMode="none" flexShrink={0}>
                {label(server)}
              </text>
            </box>
          )}
        </For>
      </box>
    </Show>
  )
}

export default Plugin.define({
  id: "opencode.prompt.mcp-status",
  setup(context) {
    context.ui.slot({
      append: "session.composer.top",
      render: (props) => <McpStatus context={context} sessionID={props.sessionID} />,
    })
  },
})