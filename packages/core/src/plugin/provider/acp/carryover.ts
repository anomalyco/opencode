export * as AcpCarryover from "./carryover.js"

import type { LanguageModelV3Prompt } from "@ai-sdk/provider"

/** About 8k tokens of text. Newer messages win when the history is longer. */
export const CAP_CHARS = 32_000

/** How opencode's own compaction wraps the summary it puts at the head of a session's messages. */
const CHECKPOINT = "<conversation-checkpoint>"

/** Text parts of one message. The harness has its own tools and files, so nothing else is sent. */
export const textOf = (message: LanguageModelV3Prompt[number]) =>
  typeof message.content === "string"
    ? message.content
    : message.content.flatMap((part) => (part.type === "text" ? [part.text] : [])).join("\n")

/**
 * What a harness that never saw this opencode session needs to continue it, built from the request's own prompt: the
 * latest compaction checkpoint when the prompt carries one, then the text of the exchanges after it. `undefined`
 * when the prompt holds no history before the newest user message.
 */
export function build(prompt: LanguageModelV3Prompt): string | undefined {
  const conversation = prompt.filter((message) => message.role === "user" || message.role === "assistant")
  const newest = conversation.findLastIndex((message) => message.role === "user")
  const prior = conversation.slice(0, Math.max(newest, 0))
  const checkpoint = prior.findLastIndex((message) => message.role === "user" && textOf(message).startsWith(CHECKPOINT))
  const summary = checkpoint < 0 ? undefined : textOf(prior[checkpoint]!).slice(0, CAP_CHARS)
  const lines = prior
    .slice(checkpoint + 1)
    .map((message) => ({ role: message.role === "user" ? "User" : "Assistant", text: textOf(message).trim() }))
    .filter((line) => line.text !== "")
    .map((line) => `${line.role}: ${line.text}`)
  if (summary === undefined && lines.length === 0) return undefined
  return [
    "<prior-conversation>",
    "Earlier conversation from opencode that you have not seen. It is history, not a new request: continue with the user's message that follows.",
    ...(summary === undefined ? [] : ["", summary]),
    ...(lines.length === 0 ? [] : ["", newestLines(lines, CAP_CHARS - (summary?.length ?? 0)).join("\n\n")]),
    "</prior-conversation>",
  ].join("\n")
}

/** The newest lines that fit in `room` characters, oldest first. The newest line is cut from its start if it alone is too long. */
function newestLines(lines: ReadonlyArray<string>, room: number) {
  const budget = Math.max(room, 1_000)
  const fit = lines.reduceRight<{ kept: string[]; used: number; full: boolean }>(
    (acc, line) => {
      if (acc.full) return acc
      if (acc.kept.length === 0 && line.length > budget) return { kept: [line.slice(-budget)], used: budget, full: true }
      if (acc.used + line.length + 2 > budget) return { ...acc, full: true }
      return { kept: [line, ...acc.kept], used: acc.used + line.length + 2, full: false }
    },
    { kept: [], used: 0, full: false },
  )
  return fit.kept
}
