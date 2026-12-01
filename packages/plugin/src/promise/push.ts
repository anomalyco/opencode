import type { Push } from "@opencode/schema/push"
import type { Hooks } from "./registration.js"

/**
 * A phone notification core is about to send. Only `title`, `body`, `attention`, `data` and `skip` can be changed;
 * changes to the other fields are ignored.
 */
export interface PushSend {
  /** What a later clear names: the permission request, the form, or the session for a finished turn. */
  readonly id: string
  readonly type: "turn" | "form" | "permission"
  /** The top-level session, and the folder it works in. */
  readonly sessionID: string
  readonly directory: string
  /** When the event happened, in ms since the epoch. */
  readonly time: number
  /** True when the notification needs the person. Phones at the `attention` level get only these. */
  attention: boolean
  /**
   * For a `type` it knows, a phone builds what it shows from `data` and falls back to `title` and `body`. To change
   * what it shows, replace the object: `event.data = { ...event.data, text: summary }`.
   */
  data: Push.Data
  title: string
  body: string
  /** Set to true to not send the notification. */
  skip: boolean
}

export interface PushHooks {
  readonly send: PushSend
}

export interface ExperimentalPushDomain {
  readonly hook: Hooks<PushHooks>
}
