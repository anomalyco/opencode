import { useDialog } from "@opencode/ui/context/dialog"
import { createEffect, Show } from "solid-js"
import { useData } from "@/runtime/server/current"
import { DialogUsage } from "@/usage/dialog"
import { GoMeter } from "@/usage/go-meter"

/**
 * The workspace's Go allowance on the connected OpenCode Go row. It shows only once the workspace reports an
 * allowance, so a Go connection without a subscription shows nothing.
 */
export function SettingsGoUsage(props: { directory: string | undefined }) {
  const data = useData()
  const dialog = useDialog()
  const location = () => (props.directory ? { directory: props.directory } : data.location.default())

  createEffect(() => void data.location.usage.sync(location()).catch(() => undefined))

  return (
    <Show when={data.location.usage.limits(location())?.go}>
      {(go) => (
        <span class="ms-auto flex min-w-0">
          <GoMeter go={go()} onViewAll={() => void dialog.show(() => <DialogUsage location={location()} />)} />
        </span>
      )}
    </Show>
  )
}
