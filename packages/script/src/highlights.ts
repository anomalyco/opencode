export type Highlight = { title: string; body: string }

const LIMIT = { items: 5, title: 60, body: 300 }
const SOURCES = /\s*\((?:\[[^\]]*\]\([^)]*\)(?:,\s*)?)+\)\s*$/
const LINK = /\]\(([^)]*)\)/g
const SOURCE = /^https:\/\/github\.com\/anomalyco\/opencode\/(?:pull|issues)\/(\d+)$/
const sourceIds = (links: string) => Array.from(links.matchAll(LINK), ([, url]) => url.match(SOURCE)?.[1])

/**
 * Extracts the `### Highlights` bullets from reviewed release notes. Each bullet is expected to look like
 * `- **Title**: One or two sentences. ([#123](https://github.com/...))`; trailing pull request links are dropped and
 * inline Markdown is reduced to plain text, keeping backticks for code spans. Problems are reported instead of thrown
 * so a formatting mistake never fails a release build.
 */
export function parse(notes: string, target?: "tui") {
  const problems: string[] = []
  const lines = notes.replace(/\r\n/g, "\n").split("\n")
  const start = lines.findIndex((line) => /^###\s+Highlights\s*$/i.test(line.trim()))
  if (start === -1) return { items: [] as Highlight[], problems }
  const bullets: string[] = []
  const desktopOnly = new Map<string, boolean>()
  let section = "highlights"
  let fence = ""
  for (let i = start + 1; i < lines.length; i++) {
    const line = lines[i]
    const marker = line.trimStart().match(/^(```|~~~)/)?.[1]
    if (marker) fence = fence === marker ? "" : fence || marker
    if (marker || fence) continue
    const heading = line.trimStart().match(/^(#{1,3})\s+(.+)$/)
    if (heading) {
      if (heading[1].length < 3 || target !== "tui") break
      section = heading[2].trim().toLowerCase()
      continue
    }
    const bullet = line.match(/^[-*]\s+(.*)$/)
    let text = bullet?.[1] ?? line
    while (bullet && /^\s+\S/.test(lines[i + 1] ?? "")) {
      const next = lines[i + 1].trim()
      if (/^(?:```|~~~|(?:#{1,6}|[-*+]|\d+[.)])(?:\s|$))/.test(next)) break
      text += ` ${next}`
      i++
    }
    if (section === "highlights") {
      if (bullet) bullets.push(text)
      continue
    }
    // A source repeated outside Desktop is shared, regardless of section order.
    const links = text.match(SOURCES)
    if (!links) continue
    for (const id of sourceIds(links[0])) {
      if (id) desktopOnly.set(id, section === "desktop" && desktopOnly.get(id) !== false)
    }
  }

  let valid = 0
  const items = bullets.flatMap((bullet) => {
    const match = bullet.match(/^\*\*(.+?)\*\*:?\s*(.*)$/)
    const title = match && plain(match[1].replace(/:$/, ""))
    const links = match?.[2].match(SOURCES)
    const body = match && plain(match[2].slice(0, links?.index))
    if (!title || !body) {
      problems.push(`Skipped a highlight without a bold title and description: ${bullet.slice(0, 80)}`)
      return []
    }
    valid++
    if (links && desktopOnly.size && sourceIds(links[0]).every((id) => id && desktopOnly.get(id))) return []
    return [{ title: truncate(title, LIMIT.title), body: truncate(body, LIMIT.body) }]
  })

  if (items.length > LIMIT.items) problems.push(`Kept the first ${LIMIT.items} of ${items.length} highlights`)
  if (!valid) problems.push("The Highlights section has no highlights in the expected format")
  return { items: items.slice(0, LIMIT.items), problems }
}

function plain(value: string) {
  return value
    .replace(/\*\*(.+?)\*\*/g, "$1")
    .replace(/\[([^\]]+)\]\([^)]+\)/g, "$1")
    .replace(/\s+/g, " ")
    .trim()
}

function truncate(value: string, limit: number) {
  if (value.length <= limit) return value
  const cut = value.slice(0, limit - 1)
  const space = cut.lastIndexOf(" ")
  return `${(space > limit / 2 ? cut.slice(0, space) : cut).trimEnd()}…`
}

/** Returns the JSON a stable release build embeds as `OPENCODE_RELEASE_HIGHLIGHTS`, warning about malformed notes. */
export function embed(notes: string | undefined) {
  if (!notes?.trim()) return
  const result = parse(notes, "tui")
  result.problems.forEach((problem) => console.warn(`release highlights: ${problem}`))
  if (!result.items.length) return
  return JSON.stringify(result.items)
}
