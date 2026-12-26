import { Locale } from "./locale"
import { stringWidth } from "./string-width"

export function collapseToolOutput(output: string, maxLines: number, maxChars: number) {
  const first = firstLines(output, maxLines)
  if (!first.more && !Number.isNaN(maxChars) && !exceedsCodePoints(output, maxChars)) return { output, overflow: false }

  const preview = first.more && first.lines > 0 ? first.text + "…" : first.text
  if (exceedsCodePoints(preview, maxChars)) {
    return { output: prefixCodePoints(preview, Math.max(0, maxChars - 1)) + "…", overflow: true }
  }

  return { output: preview, overflow: true }
}

export function collapseShellOutput(input: string, output: string, maxLines: number, maxChars: number) {
  if (!input) {
    const collapsed = collapseToolOutput(output, maxLines, maxChars)
    return {
      input,
      output: collapsed.overflow ? collapseTail(output, maxLines, maxChars) : output,
      overflow: collapsed.overflow,
    }
  }

  const commandLines = Math.min(2, maxLines)
  const lineChars = Math.max(1, Math.floor(maxChars / Math.max(1, maxLines)))
  const command = collapseShellCommand(input, commandLines, lineChars)
  if (!output) return { input: command.output, output, overflow: command.overflow }

  const lines = Math.max(1, maxLines - command.lines - 1)
  const chars = Math.max(1, maxChars - codePointLength(command.output) - 2)
  const collapsed = collapseToolOutput(output, lines, chars)
  return {
    input: command.output,
    output: collapsed.overflow ? collapseTail(output, lines, chars) : output,
    overflow: command.overflow || collapsed.overflow,
  }
}

function collapseShellCommand(input: string, maxLines: number, lineWidth: number) {
  const visible: string[] = []
  let lines = 1
  let width = 0
  const overflow = Locale.graphemes(input).some((segment) => {
    if (segment === "\n") {
      if (lines >= maxLines) return true
      visible.push(segment)
      lines++
      width = 0
      return false
    }

    const next = stringWidth(segment)
    if (width + next > lineWidth) {
      if (lines >= maxLines) return true
      lines++
      width = 0
    }
    visible.push(segment)
    width += next
    return false
  })
  if (!overflow) return { output: input, overflow, lines }

  if (width >= lineWidth) {
    const removed = visible.pop()
    if (removed !== undefined && removed !== "\n") width -= stringWidth(removed)
  }
  return { output: visible.join("") + "…", overflow, lines }
}

function collapseTail(output: string, maxLines: number, maxChars: number) {
  const count = Math.max(1, lineCount(output) - Math.max(0, maxLines - 1))
  const label = `(${count} earlier ${count === 1 ? "line" : "lines"})`
  if (maxLines <= 1) return label

  const available = maxChars - codePointLength(label) - 1
  if (available <= 0) return label
  return `${label}\n${suffixCodePoints(lastLines(output, maxLines - 1), available)}`
}

// Truncates numeric slice arguments like Array#slice, treating NaN as 0.
function sliceInteger(value: number) {
  if (Number.isNaN(value)) return 0
  return Math.trunc(value)
}

// The first `count` lines joined like Array#slice(0, count).join("\n"), plus whether more lines follow.
function firstLines(text: string, rawCount: number) {
  const count = sliceInteger(rawCount)
  const target = count < 0 ? lineCount(text) + count : count
  if (target <= 0) return { text: "", more: true, lines: 0 }
  let start = 0
  let lines = 0
  while (lines < target) {
    const end = text.indexOf("\n", start)
    if (end === -1) return { text, more: false, lines: lines + 1 }
    start = end + 1
    lines++
  }
  return { text: text.slice(0, start - 1), more: true, lines }
}

// The last `count` lines joined like Array#slice(-count).join("\n").
function lastLines(text: string, rawCount: number) {
  const count = sliceInteger(rawCount)
  if (count <= 0) return text
  let start = text.length
  let remaining = count
  while (remaining > 0) {
    if (start === 0) return text
    const index = text.lastIndexOf("\n", start - 1)
    if (index === -1) return text
    start = index
    remaining--
  }
  return text.slice(start + 1)
}

function lineCount(text: string) {
  let lines = 1
  let index = text.indexOf("\n")
  while (index !== -1) {
    lines++
    index = text.indexOf("\n", index + 1)
  }
  return lines
}

// Scans at most `limit` code points, returning the code points counted and the UTF-16 index reached.
function scanCodePoints(text: string, limit: number) {
  let count = 0
  let index = 0
  while (index < text.length && count < limit) {
    const code = text.charCodeAt(index)
    index++
    if (isHighSurrogate(code) && index < text.length && isLowSurrogate(text.charCodeAt(index))) index++
    count++
  }
  return { count, index }
}

// Counts code points like Array.from(text).length without materializing the array.
function codePointLength(text: string) {
  return scanCodePoints(text, Infinity).count
}

// Array.from(text).length > limit, stopping as soon as the limit is passed.
function exceedsCodePoints(text: string, limit: number) {
  if (limit < 0) return true
  if (limit === Infinity) return false
  return scanCodePoints(text, Math.floor(limit) + 1).count > limit
}

// Array.from(text).slice(0, limit).join("")
function prefixCodePoints(text: string, rawLimit: number) {
  const limit = sliceInteger(rawLimit)
  if (limit <= 0) return ""
  return text.slice(0, scanCodePoints(text, limit).index)
}

// Array.from(text).slice(-limit).join("") for positive limits.
function suffixCodePoints(text: string, rawLimit: number) {
  const limit = sliceInteger(rawLimit)
  if (limit <= 0) return text
  let count = 0
  let index = text.length
  while (index > 0 && count < limit) {
    const code = text.charCodeAt(index - 1)
    index--
    if (isLowSurrogate(code) && index > 0 && isHighSurrogate(text.charCodeAt(index - 1))) index--
    count++
  }
  return text.slice(index)
}

function isHighSurrogate(code: number) {
  return code >= 0xd800 && code <= 0xdbff
}

function isLowSurrogate(code: number) {
  return code >= 0xdc00 && code <= 0xdfff
}
