import type { SessionMessageAssistant, SessionMessageAssistantTool } from "@opencode/client/promise"
import type { TimelineDetail } from "../timeline/detail"
import { collapseExecuteCalls } from "./codemode"
import { liveThinkingShows, toolRule } from "./rules"

type Content = SessionMessageAssistant["content"][number]

export type TimelineStatus = "waitingApproval" | "waitingAnswer" | "waitingShell" | "waitingWatch" | "working"

function isWaitingShell(tool: SessionMessageAssistantTool) {
  if (toolRule(tool).name === "shell") return true

  if (tool.name !== "execute" || tool.state.status !== "running") return false

  return collapseExecuteCalls(tool).some((call) => call.tool === "shell" && call.status === "running")
}

/**
 * The status line says Working unless the turn is waiting on the user or a shell command.
 */
export function timelineStatus(input: {
  /** A permission or a question waits on the user. */
  blocked?: "approval" | "answer"
  /** The active step's content, oldest first. */
  content: readonly Content[]
}): TimelineStatus {
  if (input.blocked === "approval") return "waitingApproval"

  if (input.blocked === "answer") return "waitingAnswer"

  const waiting = input.content.some(
    (part) =>
      part.type === "tool" &&
      (part.state.status === "running" || part.state.status === "streaming") &&
      isWaitingShell(part),
  )

  return waiting ? "waitingShell" : "working"
}

/** Whether the model is writing a thought that shows, which then stands in for the status line's Working. */
export function timelineThinking(detail: TimelineDetail, content: readonly Content[]) {
  const last = content.at(-1)

  return liveThinkingShows(detail) && last?.type === "reasoning" && last.time?.completed === undefined
}
