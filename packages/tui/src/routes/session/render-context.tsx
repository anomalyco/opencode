import { createContext, useContext } from "solid-js"
import type { Renderable } from "@opentui/core"
import type { ModelInfo } from "@opencode/client"
import type { SessionInbox } from "@opencode/schema/session-inbox"
import type { useConfig } from "../../config"
import type { ThinkingMode } from "../../context/thinking"
import type { MediaItem } from "../../component/media/model"
import type { createTimelineAnchors } from "./anchors"
import type { FindMatch, FindPart } from "./find"
import type { GroupKind } from "./grouping/session"
import type { WidgetFocus } from "../../component/widget/message"
import type { WidgetStates } from "../../component/widget/backend"

export type PendingAction = "steer" | "queue" | "cancel"

export const context = createContext<{
  /** Content width: terminal width minus vertical tabs, sidebar, and padding. */
  width: number
  /** Shared reactive terminal size for transcript rows. */
  terminal: { width: number; height: number }
  sessionID: string
  anchors: ReturnType<typeof createTimelineAnchors>
  /** Saved disclosure, falling back to the verbosity default for the group kind. */
  groupExpanded: (groupID: string, kind: GroupKind) => boolean
  /** An anchor keeps its viewport row through the layout change the toggle causes. */
  setGroupExpanded: (groupID: string, expanded: boolean, anchor?: Renderable | null) => void
  thinkingMode: () => ThinkingMode
  markdownMode: () => "source" | "rendered"
  groupExploration: () => boolean
  diffWrapMode: () => "word" | "none"
  models: () => ModelInfo[]
  messageIndex: (messageID: string) => number | undefined
  /** True when the session has no idle markers, so turn footers end at the next prompt. */
  legacyTurns: () => boolean
  config: ReturnType<typeof useConfig>["data"]
  mutatePending: (action: PendingAction, inboxID: string) => Promise<boolean>
  pendingDelivery: (inboxID: string) => SessionInbox.Delivery | undefined
  /** Which widget holds the keyboard; widgets render only where it is set. */
  widgetFocus?: WidgetFocus
  /** The widgets plugin's states for the Session's `widget` tool calls. */
  widgets?: WidgetStates
  find: {
    /** Set while Find is open with a query. */
    pattern: () => RegExp | undefined
    current: () => FindMatch | undefined
    /** A rendered part reports how many matches it shows for the pattern. */
    counted: (part: FindPart, pattern: RegExp, count: number) => void
    /** A part reports the screen row of the current match, so a pending seek can reach it. */
    located: (match: FindMatch, row: () => number | undefined) => void
  }
  /** Every image and video in the loaded transcript, in order, while the `rich_media` flag is on. */
  media?: () => readonly MediaItem[]
}>()

export function use() {
  const ctx = useContext(context)
  if (!ctx) throw new Error("useContext must be used within a Session component")
  return ctx
}
