export * as SessionOutputLimit from "./output-limit.js"

import type { SessionMessage } from "./message.js"

export const CONTINUE_AFTER_OUTPUT_LIMIT =
  "Your last response hit the output token limit (stop reason: length). Do not apologize, recap, or repeat yourself. Break the remaining work into smaller pieces."

/** Whether a message is the runner's synthetic nudge between segments of one output-limit-truncated answer. */
export const isContinuation = (message: SessionMessage.Info) =>
  message.type === "synthetic" && message.text === CONTINUE_AFTER_OUTPUT_LIMIT

/**
 * Final completed, error-free assistant segments for each idle-delimited turn, oldest first.
 * A continuation notice directly following an assistant joins the next assistant to the same
 * answer; intermediate tool-calling narration and a failed or incomplete final assistant are
 * skipped.
 */
export function turnAnswers(messages: ReadonlyArray<SessionMessage.Info>): SessionMessage.Assistant[][] {
  const answers: SessionMessage.Assistant[][] = []
  let segments: SessionMessage.Assistant[] = []
  let continuing = false
  let previous: SessionMessage.Info | undefined
  for (const message of messages) {
    if (message.type === "assistant") {
      const valid = message.time.completed !== undefined && message.error === undefined
      if (valid && continuing) segments.push(message)
      else segments = valid ? [message] : []
      continuing = false
    } else if (message.type === "idle") {
      if (segments.length > 0) answers.push(segments)
      segments = []
      continuing = false
    } else {
      continuing = isContinuation(message) && previous?.type === "assistant" && segments.length > 0
    }
    previous = message
  }
  if (segments.length > 0) answers.push(segments)
  return answers
}
