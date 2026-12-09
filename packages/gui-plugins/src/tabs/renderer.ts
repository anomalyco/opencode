import { onCleanup } from "solid-js"
import { createKeyed, type Plugin } from "@opencode/plugin/gui"
import type TabsDefinition from "./index"
import { listen } from "./listen"

const setup: Plugin.Setup<typeof TabsDefinition> = (ctx) => {
  const unconfirmed = () => ctx.toast.show({ title: ctx.t("unconfirmed") })
  // Every listed server's requests. A restarted or re-authenticated server gets a new client under the same id.
  createKeyed(
    () => ctx.servers.list(),
    (ids) => {
      for (const id of ids)
        createKeyed(
          () => ctx.servers.get(id)?.client,
          (client) => onCleanup(listen({ tabs: ctx.tabs, unconfirmed }, { id, client })),
        )
    },
    { equals: (previous, next) => previous.length === next.length && previous.every((id, i) => id === next[i]) },
  )
}

export default setup
