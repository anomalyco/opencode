import type { HiveStatus } from "@opencode/client"
import { createEffect, createSignal, on, onCleanup, useContext } from "solid-js"
import { useClient } from "./client"
import { useData } from "./data"
import { useEvent } from "./event"
import { createSimpleContext } from "./helper"
import { useLocation } from "./location"
import { useToast } from "../ui/toast"

/** Hive state of the viewed location. Everything is inert while the `hive` flag is not reported by the server. */
export const { use: useHive, provider: HiveProvider, context: HiveContext } = createSimpleContext({
  name: "Hive",
  init: () => {
    const client = useClient()
    const data = useData()
    const location = useLocation()
    const event = useEvent()
    const toast = useToast()
    const [status, setStatus] = createSignal<HiveStatus>()

    const enabled = () => data.location.flag("hive", location.ref)
    const directory = () => (location.ref ?? data.location.default()).directory
    const target = () => ({ directory: directory() })

    async function refresh(): Promise<void> {
      if (!enabled()) {
        setStatus(undefined)
        return
      }
      const result = await client.api.experimental.hive.status({ location: target() })
      setStatus(result.data)
    }

    createEffect(
      on([enabled, directory], () => {
        void refresh().catch(() => setStatus(undefined))
      }),
    )
    onCleanup(event.on("hive.updated", () => void refresh().catch(() => undefined)))
    // Core asks for a toast only through this event; it is shown wherever the TUI is, not just in the Hive dialog.
    onCleanup(
      event.on("hive.notice", (evt) => {
        if (enabled()) toast.show({ variant: evt.data.variant, message: evt.data.message })
      }),
    )

    return {
      enabled,
      status,
      /** Active swarm name, when a swarm is active. */
      swarm: () => (enabled() ? status()?.state.swarm : undefined),
      /** Location input for hive API calls. */
      location: target,
      refresh,
    }
  },
})

/** Like `useHive`, for code that also runs where no HiveProvider is mounted. */
export function useHiveOptional() {
  return useContext(HiveContext)
}
