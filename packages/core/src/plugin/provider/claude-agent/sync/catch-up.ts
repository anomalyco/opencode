export * as CatchUp from "./catch-up.js"

import type { LanguageModelV3Prompt } from "@ai-sdk/provider"
import { ConvertToClaudeMessage } from "../language-model/convert-to-claude-message.js"
import { Fingerprint } from "./fingerprint.js"

export function content(prompt: LanguageModelV3Prompt, start = 0): ConvertToClaudeMessage.ContentBlock[] {
  const missed = prompt.slice(start)
  const end = Fingerprint.groups(missed).findLast((group) => group.role !== "user")?.end ?? 0
  const tail = ConvertToClaudeMessage.content(missed.slice(end))
  const blocks: ConvertToClaudeMessage.ContentBlock[] = []
  if (end > 0) {
    // A checkpoint ending on a tool result or only a system update has no user message after it, so tell Claude to continue.
    const hasUserRequest = tail.some((block) => block.type !== "text" || !block.text.startsWith("<system-update>\n"))
    const guidance = hasUserRequest
      ? "Treat it as prior conversation, not a new request. Continue with the user messages after this checkpoint."
      : "Continue from where this conversation left off."
    blocks.push({
      type: "text",
      text: `<conversation-checkpoint>\nThe following is conversation history from OpenCode that you have not seen. ${guidance}`,
    })
    blocks.push(...ConvertToClaudeMessage.content(missed.slice(0, end)))
    blocks.push({ type: "text", text: "</conversation-checkpoint>" })
  }
  blocks.push(...tail)
  return blocks
}
