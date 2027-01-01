import type { Session } from "@opencode/schema/session"
import type { SessionMessage } from "@opencode/schema/session-message"
import type { Tool } from "@opencode/schema/tool"
import type { Hooks } from "./registration.js"

export type ShellSource =
  | {
      readonly type: "tool"
      readonly sessionID: Session.ID
      readonly messageID: SessionMessage.ID
      readonly id: Tool.CallID
    }
  | {
      readonly type: "user"
      readonly sessionID: Session.ID
    }

export interface ShellCreateBefore {
  command: string
  cwd: string
  timeout: number
  shell: string
  env: Record<string, string | undefined>
  readonly source?: ShellSource
}

export interface ShellHooks {
  readonly "create.before": ShellCreateBefore
}

export interface ShellDomain {
  readonly hook: Hooks<ShellHooks>
}
