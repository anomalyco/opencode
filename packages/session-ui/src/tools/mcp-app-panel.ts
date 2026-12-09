import { createSignal } from "solid-js"
import type { McpAppSource } from "../context/data"
import type { McpAppCall } from "./mcp-app"
import type { ToolProps } from "./tool-renderer"

/** A view moved to the side panel, with what it needs to run there. */
export type McpAppPanelView = {
  /** The tab's id: the call's id and the view's key, without the `:` a panel key uses. */
  readonly id: string
  readonly sessionID: string
  readonly call: McpAppCall
  readonly input: ToolProps["input"]
  readonly source: McpAppSource
}

type Connection = {
  /** Shows the view's tab, opening the side region. */
  readonly show: (view: McpAppPanelView) => void
  /** Closes the view's tab. */
  readonly close: (view: McpAppPanelView) => void
}

// One window shows one set of moved views: the timeline writes them and the side panel's plugin reads them.
const [views, setViews] = createSignal<ReadonlyMap<string, McpAppPanelView>>(new Map())

// Set while the side panel's plugin is there to show the views' tabs.
const [connection, setConnection] = createSignal<Connection>()

/**
 * The views moved to the side panel, where they stay put while the timeline scrolls. The timeline shows a placeholder
 * for each until it comes back.
 */
export const McpAppPanel = {
  /** Whether views can move: the side panel's plugin is there to show them. */
  available: () => connection() !== undefined,
  get: (id: string) => views().get(id),
  has: (id: string) => views().has(id),
  list: (sessionID: string) => [...views().values()].filter((view) => view.sessionID === sessionID),
  /** Moves a view to the side panel and shows it. */
  open(view: McpAppPanelView) {
    setViews((current) => new Map(current).set(view.id, view))
    connection()?.show(view)
  },
  /** Shows a view already in the side panel. */
  show(id: string) {
    const view = views().get(id)

    if (view) connection()?.show(view)
  },
  /** Brings a view back to the timeline, closing its tab. */
  close(id: string) {
    const view = views().get(id)

    if (!view) return
    McpAppPanel.release(id)
    connection()?.close(view)
  },
  /** Forgets a view whose tab the user closed, so the timeline shows it again. */
  release(id: string) {
    setViews((current) => {
      const next = new Map(current)
      next.delete(id)

      return next
    })
  },
  /** Lets the side panel's plugin show and close the views' tabs. Returns the disconnect. */
  connect(next: Connection) {
    setConnection(next)

    return () => {
      if (connection() === next) setConnection(undefined)
    }
  },
}
