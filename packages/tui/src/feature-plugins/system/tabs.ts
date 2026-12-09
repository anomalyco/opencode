import { Plugin } from "@opencode/plugin/tui"
import { SessionTab } from "@opencode/schema/session-tab"

/** How long an opened tab may take to show in the tab bar. */
export const CONFIRM_TIMEOUT_MS = 1000

/**
 * Answers the server's `opencode.tabs` requests (`tools.opencode.tab.open`, `tab.close` and `session.create`) while
 * session tabs are on. A child Session opens its root's tab, as the tab bar does. Confirms only the state it reached.
 */
export function setup(context: Plugin.Context) {
  const rpc = context.client.rpc(SessionTab.Definition)
  let disposed = false
  const unconfirmed = () =>
    context.ui.toast.show({ message: "The tab changed, but the server did not hear back.", variant: "warning" })
  const stopOpen = rpc.events.on("open", async (event) => {
    if (!context.ui.tabs.enabled()) return
    let error: string | undefined
    try {
      await context.data.session.sync(event.data.sessionID)
      if (disposed) return
      const sessionID = context.data.session.root(event.data.sessionID)
      if (!context.ui.tabs.open(sessionID)) throw new Error("The TUI did not open the tab.")
      if (event.data.focus && !context.ui.tabs.focus(sessionID)) throw new Error("The TUI did not focus the tab.")
      const deadline = Date.now() + CONFIRM_TIMEOUT_MS
      while (!disposed) {
        const tab = context.ui.tabs.list().find((tab) => tab.sessionID === sessionID)
        if (tab && (!event.data.focus || tab.active)) break
        if (Date.now() >= deadline) throw new Error("The TUI did not show the tab.")
        await new Promise((resolve) => setTimeout(resolve, 20))
      }
      if (disposed) return
    } catch (cause) {
      error = cause instanceof Error ? cause.message : "The TUI could not open the tab."
    }
    // Answer in the Location that asked, which waits for it.
    await rpc
      .opened({ requestID: event.data.requestID, ...(error ? { error } : {}) }, { location: event.location })
      .catch(unconfirmed)
  })
  const stopClose = rpc.events.on("close", async (event) => {
    if (!context.ui.tabs.enabled()) return
    if (!context.ui.tabs.close(event.data.sessionID)) return
    await rpc.closed({ requestID: event.data.requestID }, { location: event.location }).catch(unconfirmed)
  })
  return () => {
    disposed = true
    stopOpen()
    stopClose()
  }
}

export default Plugin.define({ id: "opencode.session-tabs", setup })
