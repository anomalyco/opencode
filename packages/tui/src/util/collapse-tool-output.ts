import { Locale } from "./locale"
import { stringWidth } from "./string-width"

const isHighSurrogate = (code: number) => code >= 0xd800 && code <= 0xdbff
const isLowSurrogate = (code: number) => code >= 0xdc00 && code <= 0xdfff

export function collapseToolOutput(output: string, maxLines: number, maxChars: number) {
  if (maxChars < 0) return { output: "…", overflow: true }
  if (!standardHeadBudget(maxLines, maxChars)) return collapseToolOutputFallback(output, maxLines, maxChars)

  let index = 0
  let chars = 0
  let newlines = 0
  let prefixEnd = 0
  // Only the prefix that can still appear in the preview matters; the rest of a large log is never scanned.
  while (index < output.length && chars < maxChars) {
    if (chars === maxChars - 1) prefixEnd = index
    const code = output.charCodeAt(index)
    if (code === 10) {
      newlines++
      if (newlines >= maxLines) return { output: output.slice(0, index) + "…", overflow: true }
      index++
    } else if (isHighSurrogate(code) && isLowSurrogate(output.charCodeAt(index + 1))) {
      index += 2
    } else {
      index++
    }
    chars++
  }
  if (index === output.length) return { output, overflow: false }
  return { output: output.slice(0, prefixEnd) + "…", overflow: true }
}

export function createToolOutputCollapser(maxLines: number, maxChars: number) {
  if (maxChars < 0) {
    const result = { output: "…", overflow: true }
    return { append: () => result }
  }
  if (maxLines === 0) {
    const result = { output: "", overflow: true }
    return { append: () => result }
  }
  if (!standardHeadBudget(maxLines, maxChars)) {
    let output = ""
    return {
      append(chunk: string) {
        output += chunk
        return collapseToolOutput(output, maxLines, maxChars)
      },
    }
  }

  let output = ""
  let chars = 0
  let newlines = 0
  let prefixEnd = 0
  let pendingHigh = false
  let overflow: { output: string; overflow: true } | undefined
  return {
    append(chunk: string) {
      if (overflow) return overflow
      if (!chunk) return { output, overflow: false }

      const base = output.length
      let index = 0
      let nextChars = chars
      let nextNewlines = newlines
      let nextPrefixEnd = prefixEnd
      let nextPendingHigh = pendingHigh
      if (nextPendingHigh && isLowSurrogate(chunk.charCodeAt(0))) {
        nextPendingHigh = false
        index = 1
      }
      while (index < chunk.length) {
        if (nextChars === maxChars) {
          overflow = { output: streamPrefix(output, chunk, nextPrefixEnd) + "…", overflow: true }
          return overflow
        }
        if (nextChars === maxChars - 1) nextPrefixEnd = base + index
        const code = chunk.charCodeAt(index)
        if (code === 10) {
          nextNewlines++
          if (nextNewlines >= maxLines) {
            overflow = { output: output + chunk.slice(0, index) + "…", overflow: true }
            return overflow
          }
          index++
          nextChars++
          nextPendingHigh = false
          continue
        }
        if (isHighSurrogate(code)) {
          if (index + 1 < chunk.length && isLowSurrogate(chunk.charCodeAt(index + 1))) {
            index += 2
            nextPendingHigh = false
          } else {
            index++
            nextPendingHigh = index === chunk.length
          }
          nextChars++
          continue
        }
        index++
        nextChars++
        nextPendingHigh = false
      }

      output += chunk
      chars = nextChars
      newlines = nextNewlines
      prefixEnd = nextPrefixEnd
      pendingHigh = nextPendingHigh
      return { output, overflow: false }
    },
  }
}

export function createShellOutputCollapser(input: string, maxLines: number, maxChars: number) {
  const standardLines = maxLines === Infinity || (Number.isSafeInteger(maxLines) && maxLines > 0)
  const standardChars = Number.isSafeInteger(maxChars) && maxChars >= 0
  if (!standardLines || !standardChars) {
    let output = ""
    return {
      append(chunk: string) {
        output += chunk
        return collapseShellOutput(input, output, maxLines, maxChars)
      },
    }
  }

  if (!input) {
    const head = createToolOutputCollapser(maxLines, maxChars)
    const tail = createTailProjection(maxLines, maxChars)
    return {
      append(chunk: string) {
        const collapsed = head.append(chunk)
        tail.append(chunk)
        return {
          input,
          output: collapsed.overflow ? tail.render() : collapsed.output,
          overflow: collapsed.overflow,
        }
      },
    }
  }

  const commandLines = Math.min(2, maxLines)
  const lineChars = Math.max(1, Math.floor(maxChars / Math.max(1, maxLines)))
  const command = collapseShellCommand(input, commandLines, lineChars)
  const lines = Math.max(1, maxLines - command.lines - 1)
  const chars = Math.max(1, maxChars - codePointLength(command.output) - 2)
  const head = createToolOutputCollapser(lines, chars)
  const tail = createTailProjection(lines, chars)
  let hasOutput = false
  return {
    append(chunk: string) {
      const collapsed = head.append(chunk)
      if (chunk.length > 0) hasOutput = true
      if (!hasOutput) return { input: command.output, output: "", overflow: command.overflow }
      tail.append(chunk)
      return {
        input: command.output,
        output: collapsed.overflow ? tail.render() : collapsed.output,
        overflow: command.overflow || collapsed.overflow,
      }
    },
  }
}

function standardHeadBudget(maxLines: number, maxChars: number) {
  const standardLines = maxLines === Infinity || (Number.isSafeInteger(maxLines) && maxLines > 0)
  const standardChars = maxChars === Infinity || (Number.isSafeInteger(maxChars) && maxChars >= 0)
  return standardLines && standardChars
}

function streamPrefix(output: string, chunk: string, length: number) {
  if (length <= output.length) return output.slice(0, length)
  return output + chunk.slice(0, length - output.length)
}

function createTailProjection(maxLines: number, maxChars: number) {
  const keep = Math.max(0, maxLines - 1)
  const capacity = maxChars > 0 ? maxChars : 0
  let newlines = 0
  let tail = ""
  return {
    append(chunk: string) {
      if (!chunk) return
      newlines += countNewlines(chunk)
      if (capacity === 0) return
      if (!tail || chunk.length >= 2 * capacity + 2) {
        tail = tailCodePoints(chunk, capacity, 0)
        return
      }
      tail = tailCodePoints(tail + chunk, capacity, 0)
    },
    render() {
      const count = Math.max(1, newlines + 1 - keep)
      const label = `(${count} earlier ${count === 1 ? "line" : "lines"})`
      if (maxLines <= 1) return label
      const available = maxChars - label.length - 1
      if (available <= 0) return label

      let suffix = tail
      if (keep > 0 && keep !== Infinity && newlines >= keep) {
        let remaining = keep
        let searchEnd = tail.length - 1
        while (remaining > 0 && searchEnd >= 0) {
          const newline = tail.lastIndexOf("\n", searchEnd)
          if (newline === -1) break
          remaining--
          if (remaining === 0) {
            suffix = tail.slice(newline + 1)
            break
          }
          searchEnd = newline - 1
        }
      }
      return `${label}\n${tailCodePoints(suffix, available, 0)}`
    },
  }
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
  let lines = 1
  let width = 0
  let end = 0
  let previousEnd = 0
  for (const { segment, index } of Locale.graphemeSegments(input)) {
    if (segment === "\n") {
      if (lines >= maxLines) break
      lines++
      width = 0
    } else {
      const next = stringWidth(segment)
      if (width + next > lineWidth) {
        if (lines >= maxLines) break
        lines++
        width = 0
      }
      width += next
    }
    previousEnd = end
    end = index + segment.length
  }
  if (end === input.length) return { output: input, overflow: false, lines }

  // The last grapheme was accepted exactly at the line width, so it does not fit once the ellipsis is added.
  if (width >= lineWidth) end = previousEnd
  return { output: input.slice(0, end) + "…", overflow: true, lines }
}

function collapseTail(output: string, maxLines: number, maxChars: number) {
  const standardLines = maxLines === Infinity || Number.isSafeInteger(maxLines)
  const standardChars = maxChars === Infinity || Number.isSafeInteger(maxChars)
  if (!standardLines || !standardChars) return collapseTailFallback(output, maxLines, maxChars)

  let lines = 1
  const keep = Math.max(0, maxLines - 1)
  let previewStart = 0
  let tailLines = 0
  let newline = output.lastIndexOf("\n")
  while (newline !== -1) {
    lines++
    tailLines++
    if (tailLines === keep) previewStart = newline + 1
    if (newline === 0) break
    newline = output.lastIndexOf("\n", newline - 1)
  }

  const count = Math.max(1, lines - keep)
  const label = `(${count} earlier ${count === 1 ? "line" : "lines"})`
  if (maxLines <= 1) return label

  const available = maxChars - label.length - 1
  if (available <= 0) return label
  return `${label}\n${tailCodePoints(output, available, previewStart)}`
}

function collapseToolOutputFallback(output: string, maxLines: number, maxChars: number) {
  const lineCount = countNewlines(output) + 1
  if (lineCount <= maxLines && codePointLength(output) <= maxChars) return { output, overflow: false }

  const end = sliceLineEnd(lineCount, maxLines)
  const ellipsis = lineCount > maxLines && end > 0
  let preview = output
  if (end < lineCount) {
    if (end <= 0) preview = ""
    else {
      let position = 0
      for (let line = 1; line < end; line++) position = output.indexOf("\n", position) + 1
      const newline = output.indexOf("\n", position)
      preview = output.slice(0, newline === -1 ? output.length : newline)
    }
  }
  if (ellipsis) preview += "…"
  if (!(codePointLength(preview) > maxChars)) return { output: preview, overflow: true }

  const keep = toInteger(Math.max(0, maxChars - 1))
  if (keep <= 0) return { output: "…", overflow: true }
  let index = 0
  let chars = 0
  while (index < preview.length && chars < keep) {
    index += isHighSurrogate(preview.charCodeAt(index)) && isLowSurrogate(preview.charCodeAt(index + 1)) ? 2 : 1
    chars++
  }
  return { output: preview.slice(0, index) + "…", overflow: true }
}

function sliceLineEnd(lineCount: number, maxLines: number) {
  const limit = toInteger(maxLines)
  if (limit < 0) return Math.max(0, lineCount + limit)
  return Math.min(Math.max(0, limit), lineCount)
}

function toInteger(value: number) {
  if (Number.isNaN(value)) return 0
  if (!Number.isFinite(value)) return value
  return Math.trunc(value)
}

function countNewlines(value: string) {
  let count = 0
  let index = value.indexOf("\n")
  while (index !== -1) {
    count++
    index = value.indexOf("\n", index + 1)
  }
  return count
}

function collapseTailFallback(output: string, maxLines: number, maxChars: number) {
  const lineCount = countNewlines(output) + 1
  if (lineCount <= maxLines && codePointLength(output) <= maxChars) return output

  const count = Math.max(1, lineCount - Math.max(0, maxLines - 1))
  const label = `(${count} earlier ${count === 1 ? "line" : "lines"})`
  if (maxLines <= 1) return label

  const relative = toInteger(-(maxLines - 1))
  const startLine = relative < 0 ? Math.max(0, lineCount + relative) : Math.min(Math.max(0, relative), lineCount)
  let preview = output
  if (startLine > 0) {
    let index = 0
    for (let line = 0; line < startLine; line++) index = output.indexOf("\n", index) + 1
    preview = output.slice(index)
  }
  const available = maxChars - label.length - 1
  if (available <= 0) return label
  if (Number.isNaN(available) || available === Infinity) return `${label}\n${preview}`

  const keep = toInteger(-available)
  if (keep >= 0) return `${label}\n${preview}`
  return `${label}\n${tailCodePoints(preview, -keep, 0)}`
}

function tailCodePoints(value: string, count: number, start: number) {
  let index = value.length
  let seen = 0
  while (index > start && seen < count) {
    const code = value.charCodeAt(--index)
    if (isLowSurrogate(code) && index > start && isHighSurrogate(value.charCodeAt(index - 1))) index--
    seen++
  }
  return value.slice(index)
}

function codePointLength(value: string) {
  let count = 0
  for (let index = 0; index < value.length; index++) {
    if (isHighSurrogate(value.charCodeAt(index)) && isLowSurrogate(value.charCodeAt(index + 1))) index++
    count++
  }
  return count
}
