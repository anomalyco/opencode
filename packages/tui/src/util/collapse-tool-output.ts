import { Locale } from "./locale"
import { stringWidth } from "./string-width"

export function collapseToolOutput(output: string, maxLines: number, maxChars: number) {
  if (maxChars < 0) return { output: "…", overflow: true }
  if (maxLines <= 0) {
    const end = maxLines === 0 ? -1 : findTailStart(output, -maxLines)
    const preview = end === -1 ? "" : output.slice(0, end) + "…"
    return { output: truncateCodePoints(preview, maxChars), overflow: true }
  }

  // Each code point is at most 2 UTF-16 code units, so this prefix always holds > maxChars code points.
  const bounded = output.length > maxChars * 2
  const sample = bounded ? sliceSafePrefix(output, maxChars * 2 + 2) : output
  const cut = findLineEnd(sample, maxLines)
  if (cut === -1 && !bounded && !exceedsCodePoints(output, maxChars)) {
    return { output, overflow: false }
  }

  const preview = cut === -1 ? sample : sample.slice(0, cut) + "…"
  return { output: truncateCodePoints(preview, maxChars), overflow: true }
}

export function collapseShellOutput(input: string, output: string, maxLines: number, maxChars: number) {
  if (!input) {
    const collapsed = collapseTail(output, maxLines, maxChars)
    return {
      input,
      output: collapsed.output,
      overflow: collapsed.overflow,
    }
  }

  const commandLines = Math.min(2, maxLines)
  const lineChars = Math.max(1, Math.floor(maxChars / Math.max(1, maxLines)))
  const command = collapseShellCommand(input, commandLines, lineChars)
  if (!output) return { input: command.output, output, overflow: command.overflow }

  const lines = Math.max(1, maxLines - command.lines - 1)
  const chars = Math.max(1, maxChars - Array.from(command.output).length - 2)
  const collapsed = collapseTail(output, lines, chars)
  return {
    input: command.output,
    output: collapsed.output,
    overflow: command.overflow || collapsed.overflow,
  }
}

function collapseShellCommand(input: string, maxLines: number, lineWidth: number) {
  const visible: string[] = []
  let lines = 1
  let width = 0
  let overflow = false
  for (const item of Locale.graphemeSegments(input)) {
    const segment = item.segment
    if (segment === "\n") {
      if (lines >= maxLines) {
        overflow = true
        break
      }
      visible.push(segment)
      lines++
      width = 0
      continue
    }

    const next = stringWidth(segment)
    if (width + next > lineWidth) {
      if (lines >= maxLines) {
        overflow = true
        break
      }
      lines++
      width = 0
    }
    visible.push(segment)
    width += next
  }
  if (!overflow) return { output: input, overflow, lines }

  if (width >= lineWidth) visible.pop()
  return { output: visible.join("") + "…", overflow, lines }
}

function collapseTail(output: string, maxLines: number, maxChars: number) {
  const overflow =
    maxLines <= 0 || exceedsCodePoints(output, maxChars) || findLineEnd(output, maxLines) !== -1
  if (!overflow) return { output, overflow: false }

  let totalLines = 1
  let pos = output.indexOf("\n")
  while (pos !== -1) {
    totalLines++
    pos = output.indexOf("\n", pos + 1)
  }

  const keep = Math.max(0, maxLines - 1)
  const count = Math.max(1, totalLines - keep)
  const label = `(${count} earlier ${count === 1 ? "line" : "lines"})`
  if (maxLines <= 1) return { output: label, overflow: true }

  const available = maxChars - label.length - 1
  if (available <= 0) return { output: label, overflow: true }

  const start = findTailStart(output, keep)
  const tail = start === -1 ? output : output.slice(start + 1)
  return { output: `${label}\n${takeLastCodePoints(tail, available)}`, overflow: true }
}

function findLineEnd(str: string, maxLines: number) {
  let pos = -1
  for (let i = 0; i < maxLines; i++) {
    pos = str.indexOf("\n", pos + 1)
    if (pos === -1) return -1
  }
  return pos
}

function findTailStart(str: string, count: number) {
  let pos = str.length
  for (let i = 0; i < count; i++) {
    if (pos === 0) return -1
    pos = str.lastIndexOf("\n", pos - 1)
    if (pos === -1) return -1
  }
  return pos
}

function sliceSafePrefix(str: string, len: number) {
  if (str.length <= len) return str
  const code = str.charCodeAt(len - 1)
  return str.slice(0, code >= 0xd800 && code <= 0xdbff ? len - 1 : len)
}

function exceedsCodePoints(str: string, maxChars: number) {
  if (maxChars < 0) return true
  if (str.length <= maxChars) return false
  if (str.length > maxChars * 2) return true
  let count = 0
  for (const _ of str) {
    if (++count > maxChars) return true
  }
  return false
}

function truncateCodePoints(str: string, maxChars: number) {
  if (maxChars < 0) return "…"
  if (str.length <= maxChars) return str
  const keep = Math.max(0, maxChars - 1)
  let count = 0
  let cut = 0
  let index = 0
  for (const ch of str) {
    if (count === keep) cut = index
    count++
    if (count > maxChars) return str.slice(0, cut) + "…"
    index += ch.length
  }
  return str
}

function takeLastCodePoints(str: string, count: number) {
  if (count <= 0) return ""
  if (str.length <= count) return str
  const raw = Math.max(0, str.length - count * 2)
  const code = str.charCodeAt(raw)
  const offset = raw > 0 && code >= 0xdc00 && code <= 0xdfff ? raw - 1 : raw
  const suffix = str.slice(offset)
  const points = Array.from(suffix)
  if (points.length <= count) return suffix
  return points.slice(-count).join("")
}
