import { createMemo, For, Show } from "solid-js"
import { Menu } from "@opencode/ui/menu"
import { MenuItem, type SessionRowInput, type SessionRowMenuItem } from "@opencode/plugin/gui"
import { usePluginHostOptional } from "./host"

function isSessionRowItem(item: MenuItem): item is SessionRowMenuItem {
  return item.menu === "session.row"
}

/** A session is running between its last busy mark and the idle mark that follows it. */
export function sessionIsRunning(time: { readonly busy?: number; readonly idle?: number }) {
  if (time.busy === undefined) return false

  if (time.idle === undefined) return true

  return time.busy > time.idle
}

/** A session row's `session.row` contributions, in display order. */
export function useSessionRowMenuItems(input: () => SessionRowInput) {
  const host = usePluginHostOptional()

  return createMemo(() => {
    if (!host) return []

    return host
      .list(MenuItem)
      .filter(isSessionRowItem)
      .filter((item) => item.when?.(input()) ?? true)
      .toSorted((a, b) => (a.order ?? 0) - (b.order ?? 0))
  })
}

/** The `session.row` menu items, followed by a separator; nothing when the session has none. */
export function SessionRowMenuSection(props: { input: () => SessionRowInput }) {
  const items = useSessionRowMenuItems(props.input)

  return (
    <Show when={items().length > 0}>
      <For each={items()}>
        {(item) => (
          <Menu.Item
            disabled={!(item.enabled?.(props.input()) ?? true)}
            onSelect={() => item.run(props.input())}
          >
            {item.title}
          </Menu.Item>
        )}
      </For>
      <Menu.Separator />
    </Show>
  )
}
