import { stringWidth } from "./string-width"

export function titlecase(str: string) {
  return str.replace(/\b\w/g, (c) => c.toUpperCase())
}

export function time(input: number): string {
  const date = new Date(input)
  return date.toLocaleTimeString(undefined, { timeStyle: "short" })
}

export function datetime(input: number): string {
  const date = new Date(input)
  const localTime = time(input)
  const localDate = date.toLocaleDateString()
  return `${localTime} · ${localDate}`
}

export function number(num: number): string {
  // 999950+ would round to "1000.0K"
  if (num >= 999950) {
    return (num / 1000000).toFixed(1) + "M"
  } else if (num >= 1000) {
    return (num / 1000).toFixed(1) + "K"
  }
  return num.toString()
}

export { duration } from "@opencode/util/duration"

export function truncate(str: string, len: number): string {
  if (str.length <= len) return str
  return str.slice(0, len - 1) + "…"
}

const graphemeSegmenter = new Intl.Segmenter(undefined, { granularity: "grapheme" })

export function graphemeSegments(str: string) {
  return graphemeSegmenter.segment(str)
}

export function graphemes(str: string) {
  return Array.from(graphemeSegmenter.segment(str), (item) => item.segment)
}

export function takeWidth(str: string, width: number) {
  if (width <= 0) return ""
  if (str.length <= width && stringWidth(str) <= width) return str

  let used = 0
  let hasAnsi = false
  for (const item of graphemeSegmenter.segment(str)) {
    if (item.segment === "\x1b" || item.segment === "\x9b") hasAnsi = true
    const next = stringWidth(item.segment)
    if (used + next > width) {
      // ANSI escapes span multiple graphemes, so per-grapheme widths can overcount.
      if (hasAnsi && stringWidth(str) <= width) return str
      return str.slice(0, item.index)
    }
    used += next
  }
  return str
}

export function truncateWidth(str: string, width: number): string {
  if (width <= 0) return ""
  if (str.length <= width && stringWidth(str) <= width) return str

  const limit = width - 1
  let used = 0
  let cut = 0
  let hasAnsi = false
  for (const item of graphemeSegmenter.segment(str)) {
    if (item.segment === "\x1b" || item.segment === "\x9b") hasAnsi = true
    const next = stringWidth(item.segment)
    if (used + next > width) {
      if (hasAnsi && stringWidth(str) <= width) return str
      if (width === 1) return "…"
      return str.slice(0, cut) + "…"
    }
    used += next
    if (used <= limit) cut = item.index + item.segment.length
  }
  return str
}

export function truncateLeft(str: string, len: number): string {
  if (str.length <= len) return str
  return "…" + str.slice(-(len - 1))
}

export function truncateMiddle(str: string, maxLength: number = 35): string {
  if (maxLength <= 0) return ""
  if (str.length <= maxLength) return str

  const ellipsis = "…"
  const keepStart = Math.ceil((maxLength - ellipsis.length) / 2)
  const keepEnd = Math.floor((maxLength - ellipsis.length) / 2)
  if (keepEnd <= 0) return str.slice(0, keepStart) + ellipsis

  return str.slice(0, keepStart) + ellipsis + str.slice(-keepEnd)
}

export * as Locale from "./locale"
