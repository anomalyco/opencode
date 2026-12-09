import type { Context, ServerRef } from "@opencode/plugin/gui"
import { SessionTab } from "@opencode/schema/session-tab"

/** How long an opened tab may take to show in the strip, which waits for the interface to mount. */
export const CONFIRM_TIMEOUT_MS = 1000

/**
 * Answers one server's tab requests in this window: opens or closes that server's tab for the Session, and confirms
 * only the state the strip reached. Every window listens, so each one opens its own tab.
 */
export function listen(
  ctx: Pick<Context, "tabs"> & { readonly unconfirmed: () => void },
  server: Pick<ServerRef, "id" | "client">,
) {
  const rpc = server.client.rpc(SessionTab.Definition)
  let disposed = false

  const tabs = (sessionID: string) =>
    ctx.tabs.list().filter((tab) => tab.session?.id === sessionID && tab.session.server.id === server.id)

  const stopOpen = rpc.events.on("open", async (event) => {
    let error: string | undefined

    try {
      ctx.tabs.open({ server: server.id, id: event.data.sessionID }, { focus: event.data.focus })
      const deadline = Date.now() + CONFIRM_TIMEOUT_MS

      while (!disposed) {
        const tab = tabs(event.data.sessionID)[0]

        if (tab && (!event.data.focus || tab.active)) break

        if (Date.now() >= deadline) throw new Error("The desktop app did not show the tab.")
        await new Promise((resolve) => setTimeout(resolve, 20))
      }

      if (disposed) return
    } catch (cause) {
      error = cause instanceof Error ? cause.message : "The desktop app could not open the tab."
    }

    // Answer in the Location that asked, which waits for it.
    await rpc
      .opened(error ? { requestID: event.data.requestID, error } : { requestID: event.data.requestID }, {
        location: event.location,
      })
      .catch(ctx.unconfirmed)
  })

  const stopClose = rpc.events.on("close", async (event) => {
    const matching = tabs(event.data.sessionID)

    if (matching.length === 0) return

    for (const tab of matching) ctx.tabs.close(tab.key)
    await rpc.closed({ requestID: event.data.requestID }, { location: event.location }).catch(ctx.unconfirmed)
  })

  return () => {
    disposed = true
    stopOpen()
    stopClose()
  }
}
