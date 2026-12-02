import { Plugin } from "@opencode/plugin/tui"
import { createEffect, createSignal, For, on, onCleanup, Show } from "solid-js"

type Usage = { agentID: string; sessionID: string; tokens: number; cost: number }

const compact = new Intl.NumberFormat("en-US", { notation: "compact", maximumFractionDigits: 1 })

export function SidebarHive(props: { context: Plugin.Context; sessionID: string }) {
  const theme = props.context.theme
  const [enabled, setEnabled] = createSignal(false)
  const [usage, setUsage] = createSignal<Usage[]>([])
  const location = () => props.context.data.session.get(props.sessionID)?.location
  const directory = () => (location() ?? props.context.data.location.default()).directory

  void props.context.client.experimental.flag
    .get({ location: { directory: directory() } })
    .then((result) => setEnabled(result.data["hive"] === true))
    .catch(() => setEnabled(false))

  let timer: ReturnType<typeof setTimeout> | undefined
  const refresh = () => {
    if (!enabled()) return
    const root = props.context.data.session.root(props.sessionID)
    void props.context.client.experimental.hive
      .usage({ location: { directory: directory() }, sessionID: root })
      .then((result) => setUsage(result.data.agents))
      .catch(() => undefined)
  }
  // Step events arrive in bursts, so refreshes are coalesced.
  const schedule = () => {
    if (timer) return
    timer = setTimeout(() => {
      timer = undefined
      refresh()
    }, 250)
  }
  onCleanup(() => timer && clearTimeout(timer))
  createEffect(on([enabled, () => props.sessionID], refresh))
  for (const type of ["session.step.ended", "session.idle", "session.created", "hive.updated"] as const)
    onCleanup(props.context.data.on(type, schedule))

  return (
    <Show when={enabled() && usage().length > 0}>
      <box>
        <text fg={theme.text.base}>
          <b>Hive</b>
        </text>
        <For each={usage()}>
          {(item) => (
            <box flexDirection="row" gap={1} minWidth={0}>
              <text fg={theme.text.base} wrapMode="none" truncate flexGrow={1} flexShrink={1} minWidth={0}>
                {item.agentID.split("/").at(-1)}
              </text>
              <text fg={theme.text.muted} wrapMode="none" flexShrink={0}>
                {item.tokens > 0 ? compact.format(item.tokens) : "—"}
              </text>
              <text fg={theme.text.muted} wrapMode="none" flexShrink={0}>
                {item.cost > 0 ? `$${item.cost.toFixed(2)}` : "—"}
              </text>
            </box>
          )}
        </For>
      </box>
    </Show>
  )
}

export default Plugin.define({
  id: "opencode.sidebar.hive",
  setup(context) {
    // Claims the same anchor as the MCP section and is listed before it in the built-ins, so it renders above it.
    context.ui.slot({
      append: "sidebar.content",
      render: (props) => <SidebarHive context={context} sessionID={props.sessionID} />,
    })
  },
})
