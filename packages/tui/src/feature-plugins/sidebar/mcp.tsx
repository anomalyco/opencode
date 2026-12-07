import { Plugin } from "@opencode/plugin/tui"
import type { McpServer } from "@opencode/client"
import { createMemo, createResource, createSignal, For, Match, onCleanup, Show, Switch } from "solid-js"
import { DialogMcp } from "../../component/dialog-mcp"
import { useClient } from "../../context/client"
import { useToast } from "../../ui/toast"

export function SidebarMcp(props: { context: Plugin.Context; sessionID: string }) {
  const [view, updateView] = props.context.storage.store("view", { initial: { open: true } })
  const [busy, setBusy] = createSignal<string>()
  const theme = props.context.theme
  const client = useClient()
  const toast = useToast()
  const session = createMemo(() => props.context.data.session.get(props.sessionID))
  const list = createMemo(() => props.context.data.location.mcp.server.list(session()?.location) ?? [])
  const on = createMemo(() => list().filter((item) => item.status.status === "connected").length)
  const bad = createMemo(
    () => list().filter((item) => item.status.status === "failed" || item.status.status === "needs_auth").length,
  )

  // Groups live in the location's config documents, so read them there. Later documents win, matching how the
  // server merges its own config.
  const [settings, { refetch }] = createResource(async () => {
    const location = session()?.location
    const entries = await client.api.config.get(location ? { location } : {})
    const groups: Record<string, string[]> = {}
    let enabled = false
    for (const entry of entries) {
      if (entry.type !== "document") continue
      const experimental = entry.info.experimental
      if (experimental && "mcp-groups" in experimental) enabled = experimental["mcp-groups"] === true
      if (entry.info.mcp?.groups) Object.assign(groups, entry.info.mcp.groups)
    }
    return { enabled, groups }
  })
  const off = props.context.data.on("config.updated", () => void refetch())
  onCleanup(off)

  const sections = createMemo(() => {
    const current = settings()
    if (!current?.enabled) return
    const groups = current.groups
    if (Object.keys(groups).length === 0) return
    const byName = new Map(list().map((item) => [item.name, item]))
    const claimed = new Set<string>()
    const named = Object.entries(groups).flatMap(([name, servers]) => {
      const members = servers.flatMap((server) => {
        const item = byName.get(server)
        if (!item || claimed.has(server)) return []
        claimed.add(server)
        return [item]
      })
      if (members.length === 0) return []
      return [{ name, members }]
    })
    return { named, rest: list().filter((item) => !claimed.has(item.name)) }
  })

  const dot = (status: string) => {
    if (status === "connected") return theme.text.feedback.success.base
    if (status === "failed") return theme.text.feedback.error.base
    if (status === "disabled") return theme.text.muted
    if (status === "needs_auth") return theme.text.feedback.warning.base
    return theme.text.muted
  }

  // A group is "on" when any member is connected, and switching it moves every member the same way.
  const groupState = (members: McpServer[]) => {
    if (members.some((item) => item.status.status === "connected" || item.status.status === "pending")) return "on"
    if (members.some((item) => item.status.status === "failed" || item.status.status === "needs_auth")) return "error"
    return "off"
  }

  const toggleGroup = async (name: string, members: McpServer[]) => {
    if (busy()) return
    const disconnect = groupState(members) === "on"
    setBusy(name)
    await Promise.all(
      members.map((item) =>
        (disconnect
          ? client.api.experimental.mcp.disconnect({ server: item.name, location: session()?.location })
          : client.api.experimental.mcp.connect({ server: item.name, location: session()?.location })
        ).catch(toast.error),
      ),
    )
    setBusy(undefined)
  }

  const row = (item: McpServer, indent: boolean) => (
    <box
      flexDirection="row"
      gap={1}
      minWidth={0}
      paddingLeft={indent ? 2 : 0}
      onMouseUp={() =>
        props.context.ui.dialog.show(() => (
          <DialogMcp initialServer={item.name} details={item.status.status === "failed"} />
        ))
      }
    >
      <text
        flexShrink={0}
        style={{
          fg: dot(item.status.status),
        }}
      >
        •
      </text>
      <text fg={theme.text.base} wrapMode="none" truncate flexGrow={1} flexShrink={1} minWidth={0}>
        <b>{item.name}</b>
      </text>
      <text
        fg={item.status.status === "failed" ? theme.text.feedback.error.base : theme.text.muted}
        wrapMode="none"
        flexShrink={0}
      >
        <Switch fallback={item.status.status}>
          <Match when={item.status.status === "connected"}>Connected</Match>
          <Match when={item.status.status === "pending"}>Connecting</Match>
          <Match when={item.status.status === "failed"}>Error</Match>
          <Match when={item.status.status === "disabled"}>Disabled</Match>
          <Match when={item.status.status === "needs_auth"}>Sign in</Match>
        </Switch>
      </text>
    </box>
  )

  return (
    <Show when={list().length > 0}>
      <box>
        <box
          flexDirection="row"
          gap={1}
          onMouseDown={() => {
            if (list().length <= 2) return
            void updateView((draft) => {
              draft.open = !draft.open
            }).catch((error) => console.error("Failed to persist MCP sidebar state", error))
          }}
        >
          <Show when={list().length > 2}>
            <text fg={theme.text.base}>{view.open ? "▼" : "▶"}</text>
          </Show>
          <text fg={theme.text.base}>
            <b>MCP</b>
            <Show when={!view.open}>
              <span style={{ fg: theme.text.muted }}>
                {" "}
                ({on()} active{bad() > 0 ? `, ${bad()} error${bad() > 1 ? "s" : ""}` : ""})
              </span>
            </Show>
          </text>
        </box>
        <Show when={list().length <= 2 || view.open}>
          <Show when={sections()} fallback={<For each={list()}>{(item) => row(item, false)}</For>}>
            {(grouped) => (
              <>
                <For each={grouped().named}>
                  {(group) => (
                    <>
                      <box
                        flexDirection="row"
                        gap={1}
                        minWidth={0}
                        onMouseUp={() => void toggleGroup(group.name, group.members)}
                      >
                        <text fg={theme.text.base} wrapMode="none" truncate flexGrow={1} flexShrink={1} minWidth={0}>
                          <b>{group.name}</b>
                        </text>
                        <text fg={dot(group.members[0]?.status.status ?? "disabled")} wrapMode="none" flexShrink={0}>
                          <Switch fallback="off">
                            <Match when={busy() === group.name}>switching</Match>
                            <Match when={groupState(group.members) === "on"}>
                              on · {group.members.filter((item) => item.status.status === "connected").length}/
                              {group.members.length}
                            </Match>
                            <Match when={groupState(group.members) === "error"}>error</Match>
                          </Switch>
                        </text>
                      </box>
                      <For each={group.members}>{(item) => row(item, true)}</For>
                    </>
                  )}
                </For>
                <For each={grouped().rest}>{(item) => row(item, false)}</For>
              </>
            )}
          </Show>
        </Show>
      </box>
    </Show>
  )
}

export default Plugin.define({
  id: "opencode.sidebar.mcp",
  setup(context) {
    context.ui.slot({
      append: "sidebar.content",
      render: (props) => <SidebarMcp context={context} sessionID={props.sessionID} />,
    })
  },
})
