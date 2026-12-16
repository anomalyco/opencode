import { Plugin } from "@opencode/plugin/tui"
import { createMemo, Show } from "solid-js"
import { contextUsage } from "../../util/session"

const money = new Intl.NumberFormat("en-US", {
  style: "currency",
  currency: "USD",
})

export function SidebarContext(props: { context: Plugin.Context; sessionID: string }) {
  const theme = props.context.theme
  const msg = createMemo(() => props.context.data.session.message.list(props.sessionID))
  const session = createMemo(() => props.context.data.session.get(props.sessionID))
  const subagentCost = createMemo(
    () =>
      props.context.data.session.subagentCost?.(props.sessionID) ?? session()?.experimental?.subagents?.cost ?? 0,
  )
  const cost = createMemo(() => {
    const info = session()
    const own = props.context.data.session.ownCost?.(props.sessionID)
    if (own !== undefined) return own + subagentCost()
    const reported = props.context.data.session.cost(props.sessionID)
    return info?.parentID ? reported + subagentCost() : reported
  })

  const state = createMemo(() =>
    contextUsage(msg(), props.context.data.location.model.list(session()?.location), session()?.revert?.messageID),
  )

  return (
    <Show when={state() || cost() > 0}>
      <box>
        <text fg={theme.text.base}>
          <b>Context</b>
        </text>
        <Show when={state()}>
          {(value) => (
            <>
              <text fg={theme.text.muted}>{value().tokens.toLocaleString()} tokens</text>
              <Show when={value().percent !== undefined}>
                <text fg={theme.text.muted}>{value().percent}% used</text>
              </Show>
              <Show when={value().cacheHitPercent !== undefined}>
                <text fg={theme.text.muted}>
                  {value().coldStart ? "cold start · 0% cached" : `${value().cacheHitPercent}% cached`}
                </text>
              </Show>
            </>
          )}
        </Show>
        <Show when={cost() > 0}>
          <text fg={theme.text.muted}>{money.format(cost())} spent</text>
          <Show when={subagentCost() > 0}>
            <text fg={theme.text.muted}>{money.format(subagentCost())} subagents</text>
          </Show>
        </Show>
      </box>
    </Show>
  )
}

export default Plugin.define({
  id: "opencode.sidebar.context",
  setup(context) {
    context.ui.slot({
      append: "sidebar.content",
      render: (props) => <SidebarContext context={context} sessionID={props.sessionID} />,
    })
  },
})
