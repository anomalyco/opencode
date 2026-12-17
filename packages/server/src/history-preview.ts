import type { SessionMessage } from "@opencode/schema/session-message"
import { isRecord } from "@opencode/util/record"

const hint = "Expand to load details"
const limit = 4096

// Only the negotiated list response gets placeholders. The existing single-message
// endpoint reads the original, including all parts of a grouped assistant step.
export function preview<T extends SessionMessage.MediaInfo>(message: T): T {
  if (message.type !== "assistant" || message.time.completed == null) return message
  const content = message.content.map(detail)
  if (content.every((part, i) => part === message.content[i])) return message
  if (message.content.some(ambiguous)) return message
  const experimental = message.metadata?.experimental
  return {
    ...message,
    content,
    metadata: {
      ...message.metadata,
      experimental: { ...(isRecord(experimental) ? experimental : {}), opencodeDeferred: true },
    },
  }
}

// Match Rune's reasoning_heading forms without mistaking Markdown lists,
// inline emphasis or shell flags for headings.
function heading(text: string) {
  if (/<h[1-6](?![a-z0-9])/i.test(text)) return true
  const lines = text.split(/\r\n?|\n/)
  return lines.some((line, i) => {
    if (/^[^\S\r\n]{0,3}#{1,6}[ \t]+[^ \t]/u.test(line)) return true
    if (i && lines[i - 1]?.trim() && /^(?:-+|=+)$/.test(line.trimEnd())) return true
    const trimmed = line.trim()
    const marker = trimmed.slice(0, 2)
    return (
      (marker === "**" || marker === "__") &&
      trimmed.length > 4 &&
      trimmed.endsWith(marker) &&
      !trimmed.slice(2, -2).includes(marker)
    )
  })
}

// A single-message read replaces the whole step. Leave the rare ambiguous
// step intact so a real sibling with the exact placeholder stays copyable.
function ambiguous(part: SessionMessage.AssistantContent) {
  if (part.type === "reasoning") return part.text === hint
  return (
    part.type === "tool" &&
    (part.state.status === "completed" || part.state.status === "error") &&
    part.state.content?.some((item) => item.type === "text" && item.text === hint)
  )
}

function detail(part: SessionMessage.AssistantContent): SessionMessage.AssistantContent {
  if (part.type === "reasoning") {
    // Keep possible Thought headings, blank rows and links to child sessions intact.
    if (part.text.length < limit || !part.text.trim() || part.text.includes("ses_") || heading(part.text)) return part
    return { type: part.type, time: part.time, text: hint }
  }
  // Script rows derive their collapsed line counts and nested calls from the full output.
  if (part.type !== "tool" || !["shell", "bash"].includes(part.name)) return part
  const state = part.state
  if (state.status !== "completed" || state.content.some((item) => item.type !== "text" || item.text.includes("ses_")))
    return part
  if (!state.content.some((item) => item.type === "text" && item.text.length >= limit)) return part
  // Rune can show a failed command inline even when its category is collapsed.
  const meta = state.metadata
  if (
    meta?.error ||
    meta?.timeout ||
    meta?.killed ||
    meta?.interrupted ||
    meta?.signal != null ||
    (typeof meta?.exit === "number" && meta.exit !== 0) ||
    (Array.isArray(meta?.toolCalls) && meta.toolCalls.some((call) => isRecord(call) && call.status === "error"))
  )
    return part
  return { ...part, state: { ...state, content: [{ type: "text", text: hint }] } }
}
