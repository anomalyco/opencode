import type { HiveRerouteRequested } from "@opencode/client"
import { onCleanup, createEffect, on } from "solid-js"
import { useClient } from "../context/client"
import { useEvent } from "../context/event"
import { useHive } from "../context/hive"
import { useTheme } from "../context/theme"
import { useDialog } from "../ui/dialog"
import { DialogSelect } from "../ui/dialog-select"
import { useToast } from "../ui/toast"
import { DialogHiveRoutes } from "./dialog-hive"

type Request = HiveRerouteRequested["data"]

export const rerouteKey = (id: string) => `hive.reroute:${id}`

export function DialogHiveReroute(props: { request: Request }) {
  const hive = useHive()
  const client = useClient()
  const dialog = useDialog()
  const toast = useToast()
  const theme = useTheme().surface("dialog")
  const agent = () => props.request.agentID.split("/").at(-1) ?? props.request.agentID
  const provider = () => props.request.route.split("/")[0] ?? props.request.route
  const key = rerouteKey(props.request.id)

  // The server publishes hive.reroute.resolved, which dismisses every dialog of this request.
  const reply = (input: { route?: string; scope: "agent" | "provider" }) =>
    void client.api.experimental.hive
      .reroute({ location: hive.location(), id: props.request.id, ...input })
      .catch(toast.error)

  const choose = (scope: "agent" | "provider") =>
    dialog.push(
      () => (
        <DialogHiveRoutes
          title={scope === "agent" ? `New route for ${agent()}` : `New route for every agent on ${provider()}`}
          current={props.request.route}
          onSelect={(route) => reply({ route, scope })}
        />
      ),
      undefined,
      { key },
    )

  return (
    <DialogSelect
      title={`${agent()} failed on ${provider()}`}
      renderFilter={false}
      wrapDetails
      options={[
        { title: "Reroute this agent", value: "agent" as const, details: [props.request.error] },
        { title: `Reroute every agent on ${provider()}`, value: "provider" as const },
        { title: "Cancel", value: "cancel" as const, description: "Fail the step with the original error" },
      ]}
      footer={<text fg={theme.text.feedback.error.base}>{props.request.route}</text>}
      onSelect={(option) => {
        if (option.value === "cancel") return reply({ scope: "agent" })
        choose(option.value)
      }}
    />
  )
}

/** Opens the reroute dialog for every request of a hive agent, until the user answers it. Renders nothing. */
export function HiveRerouteWatcher() {
  const hive = useHive()
  const client = useClient()
  const event = useEvent()
  const dialog = useDialog()
  const shown = new Set<string>()

  const open = (request: Request) => {
    if (shown.has(request.id)) return
    shown.add(request.id)
    // Closing the dialog without an answer (ESC, backdrop) cancels the request, so the parked step fails with
    // its original error instead of waiting forever. A resolved request is removed from `shown` first, so its
    // dismissal sends nothing.
    const cancel = () => {
      if (!shown.delete(request.id)) return
      void client.api.experimental.hive
        .reroute({ location: hive.location(), id: request.id, scope: "agent" })
        .catch(() => undefined)
    }
    dialog.push(() => <DialogHiveReroute request={request} />, cancel, { key: rerouteKey(request.id) })
  }

  onCleanup(
    event.on("hive.reroute.requested", (evt) => {
      if (hive.enabled()) open(evt.data)
    }),
  )
  onCleanup(
    event.on("hive.reroute.resolved", (evt) => {
      shown.delete(evt.data.id)
      dialog.dismiss(rerouteKey(evt.data.id))
    }),
  )
  createEffect(
    on(hive.enabled, (enabled) => {
      if (!enabled) return
      void client.api.experimental.hive
        .pending({ location: hive.location() })
        .then((result) => result.data.requests.forEach(open))
        .catch(() => undefined)
    }),
  )
  return null
}
