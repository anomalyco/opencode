import type { DeepLink } from "./machine"

/** How much of a link's prompt the confirmation shows; the composer still gets all of it. */
const PREVIEW_LENGTH = 240

/** How many lines the confirmation shows before the rest is cut with an ellipsis. */
const PREVIEW_LINES = 4

// The dialog shows the prompt rather than opening it, so it drops the invisible characters that reorder text.
const BIDI_FORMATTING = /[\u061c\u200e\u200f\u202a-\u202e\u2066-\u2069]/g

/** The prompt a confirmation dialog previews, or nothing when the link has none. */
export function promptPreview(link: DeepLink): string | undefined {
  if (link.type !== "new-session") return
  const prompt = link.prompt?.replace(BIDI_FORMATTING, "").trim()

  if (!prompt) return

  const characters = Array.from(prompt)
  const long = characters.length > PREVIEW_LENGTH
  const preview = long ? characters.slice(0, PREVIEW_LENGTH).join("").trimEnd() : prompt
  const lines = preview.split("\n")
  const text = (lines.length > PREVIEW_LINES ? lines.slice(0, PREVIEW_LINES).join("\n") : lines.join("\n")).trimEnd()

  return text === prompt ? prompt : `${text}…`
}
