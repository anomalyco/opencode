import { createComponent, createMemo, Show, type JSX } from "solid-js"
import type { SlotMap, SlotPath } from "@opencode/plugin/tui/context"
import type { TreeSlotProps } from "@opentui/solid"
import { PluginBoundary } from "./api"
import { useRoute } from "../context/route"
import { usePlugin } from "./context"

export function PluginRoute(props: { readonly fallback: (id: string, name: string) => JSX.Element }) {
  const plugins = usePlugin()
  const route = useRoute()
  const current = createMemo(() => {
    if (route.data.type !== "plugin") return
    return {
      id: route.data.id,
      name: route.data.name,
      render: plugins.route(route.data.id, route.data.name),
      data: route.data.data,
    }
  })
  return (
    // Keyed so navigation or a hot reload recreates the boundary; otherwise
    // one crash would latch every future plugin route into the fallback.
    <Show keyed when={current()}>
      {(item) => (
        <PluginBoundary id={item.id} where="route">
          {item.render ? createComponent(item.render, { data: item.data }) : props.fallback(item.id, item.name)}
        </PluginBoundary>
      )}
    </Show>
  )
}

// One named boundary of the host UI's slot tree. OpenTUI's tree resolves the
// plugin claims; its <Slot> renders them around and inside the host's own
// children and checks that a nested slot extends its parent's path.
export function Slot<Path extends SlotPath>(props: TreeSlotProps<SlotMap, Path>) {
  return createComponent(usePlugin().Slot, props)
}
