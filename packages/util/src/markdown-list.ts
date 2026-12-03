export * as MarkdownList from "./markdown-list.js"

// An ordered marker (`1.`, `1)`) or a bullet (`-`, `*`, `+`), an optional task box, then the item's text.
const ITEM = /^([ \t]*)(?:(\d{1,9})([.)])|([-*+]))([ \t]+|$)(\[[ xX]\](?:[ \t]+|$))?(.*)$/
const FENCE = /^ {0,3}(```|~~~)/

export type Edit =
  /** Insert a line break and then `marker` at the cursor. */
  | { readonly type: "continue"; readonly marker: string }
  /** Delete the `length` characters before the cursor: the marker of an empty item, which ends the list. */
  | { readonly type: "end"; readonly length: number }

/**
 * What a line break typed at `cursor` in `text` does when the cursor's line is a Markdown list item. After an
 * item's text, it starts the next item: `2.` after `1.`, the same bullet, an unchecked box after a task, with the
 * same indentation. Text after the cursor moves into the new item. On an item with only its marker, it removes the
 * marker, which ends the list. Any other line, and a line inside fenced code, keeps the plain line break.
 */
export function newline(text: string, cursor: number): Edit | undefined {
  const start = text.lastIndexOf("\n", cursor - 1) + 1
  const match = ITEM.exec(text.slice(start, cursor))

  if (!match || insideFence(text, start)) return
  const indent = match[1] ?? ""
  const content = match[7] ?? ""

  if (content.trim() === "") return endsList(text, cursor) ? { type: "end", length: cursor - start } : undefined
  const marker = match[2] === undefined ? match[4] : `${Number(match[2]) + 1}${match[3]}`

  return { type: "continue", marker: `${indent}${marker}${match[5] ?? ""}${match[6] === undefined ? "" : "[ ] "}` }
}

// An empty item ends the list only when nothing follows the cursor on its line; with text after the cursor the
// user is splitting the line, so it stays a plain line break.
function endsList(text: string, cursor: number) {
  const end = text.indexOf("\n", cursor)

  return text.slice(cursor, end === -1 ? text.length : end).trim() === ""
}

function insideFence(text: string, lineStart: number) {
  const fences = text
    .slice(0, lineStart)
    .split("\n")
    .filter((line) => FENCE.test(line))

  return fences.length % 2 === 1
}
