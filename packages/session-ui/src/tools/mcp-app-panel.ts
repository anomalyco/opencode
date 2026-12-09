import { createSignal } from "solid-js"
import type { McpAppSource } from "../context/data"
import type { McpAppCall } from "./mcp-app"
import type { ToolProps } from "./tool-renderer"

/**
 * What a view's side panel action does.
 * - `open`: opens a copy in the side panel; the view stays in the timeline.
 * - `move`: moves the view to the side panel, where it stays put while the timeline scrolls; the timeline keeps a
 *   placeholder that brings it back.
 * - `follow`: as `move`, and each new view moves there by itself, replacing the one before.
 */
export type McpAppPanelMode = "open" | "move" | "follow"

/** A view shown in the side panel, with what it needs to run there. */
export type McpAppPanelView = {
  /** The tab's id: the call's id and the view's key, without the `:` a panel key uses. */
  readonly id: string
  readonly sessionID: string
  readonly call: McpAppCall
  readonly input: ToolProps["input"]
  readonly output?: string
  readonly source: McpAppSource
}

type Connection = {
  /** Shows the view's tab, opening the side region. */
  readonly show: (view: McpAppPanelView) => void
  /** Closes the view's tab. */
  readonly close: (view: McpAppPanelView) => void
}

// One window shows one set of panel views: the timeline writes them and the side panel's plugin reads them.
const [views, setViews] = createSignal<ReadonlyMap<string, McpAppPanelView>>(new Map())

let connection: Connection | undefined

// Views are new to the user when their call finished after the window opened, or was seen running, as a Code Mode
// script is while its calls attach views. `follow` moves each new view once, so a view the user brought back, or a
// row that mounts again, stays where it is.
const opened = Date.now()

const live = new Set<string>()

const followed = new Set<string>()

/** The views in the side panel, which the timeline and the side panel's plugin share. */
export const McpAppPanel = {
  get: (id: string) => views().get(id),
  has: (id: string) => views().has(id),
  list: (sessionID: string) => [...views().values()].filter((view) => view.sessionID === sessionID),
  /** Puts a view in the side panel and shows it. `only` takes the session's other views out first. */
  open(view: McpAppPanelView, options?: { only?: boolean }) {
    const others = options?.only ? McpAppPanel.list(view.sessionID).filter((other) => other.id !== view.id) : []
    setViews((current) => new Map(current).set(view.id, view))
    connection?.show(view)
    // After the new view shows, so the side region stays open while the old ones leave.
    others.forEach((other) => McpAppPanel.close(other.id))
  },
  /** Shows a view already in the side panel. */
  show(id: string) {
    const view = views().get(id)

    if (view) connection?.show(view)
  },
  /** Takes a view out of the side panel, closing its tab; the timeline shows it again. */
  close(id: string) {
    const view = views().get(id)

    if (!view) return
    McpAppPanel.release(id)
    connection?.close(view)
  },
  /** Forgets a view whose tab the user closed. */
  release(id: string) {
    setViews((current) => {
      const next = new Map(current)
      next.delete(id)

      return next
    })
  },
  /** Notes a call seen before it finished: its views are new to the user. */
  watch(callID: string) {
    live.add(callID)
  },
  /** Moves a new view to the side panel once, replacing the session's others. */
  follow(callID: string, view: McpAppPanelView, completed: number | undefined) {
    const fresh = live.has(callID) || (completed !== undefined && completed >= opened)

    if (!fresh || followed.has(view.id)) return
    followed.add(view.id)
    McpAppPanel.open(view, { only: true })
  },
  /** Lets the side panel's plugin show and close the views' tabs. Returns the disconnect. */
  connect(next: Connection) {
    connection = next

    return () => {
      if (connection === next) connection = undefined
    }
  },
}
