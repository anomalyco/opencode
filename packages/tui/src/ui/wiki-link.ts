import { TextAttributes, type CliRenderer, type MarkdownInlineHook, type MarkdownRenderable } from "@opentui/core"
import { useRenderer } from "@opentui/solid"
import { existsSync, readdirSync } from "node:fs"
import path from "node:path"
import { openPath } from "@opencode/util/open"
import { useData } from "../context/data"
import { plainClick } from "./link"
import { useToast } from "./toast"

/**
 * A `[[target]]` or `[[target|label]]` wikilink, as Obsidian writes them. The target is a note path
 * relative to the vault root, without the `.md` extension; the label is what the link shows instead.
 */
export interface WikiLink {
  /** The note the link points at, without its `#heading` or `^block` part. */
  readonly target: string
  /** The text between the pipes, when the link has one. */
  readonly label?: string
  /** Where the link starts and ends in the source, delimiters included. */
  readonly start: number
  readonly end: number
}

const WIKILINK = /\[\[([^[\]\n|]+)(?:\|([^[\]\n]+))?\]\]/g
const NOTE = /\.md$/i
const SKIP = new Set(["node_modules"])
/** A vault scan runs at most this often while a message streams, so a new note appears without a rescan per frame. */
const SCAN_INTERVAL = 5_000
/** The folders a walk reads into. A vault keeps notes deeper than this behind folders, not nested endlessly. */
const MAX_DEPTH = 12

/** Every wikilink in `text`, in source order. */
export function wikiLinks(text: string): WikiLink[] {
  return Array.from(text.matchAll(WIKILINK)).flatMap((match) => {
    // A heading or block reference points inside the note; the note is what a click opens.
    const target = match[1]!.replace(/[#^].*$/, "").trim()
    if (!target) return []
    return [
      {
        target,
        label: match[2]?.trim(),
        start: match.index,
        end: match.index + match[0].length,
      },
    ]
  })
}

/** What a link shows: its label, or the target's last segment, as Obsidian does. */
export function wikiLinkText(link: WikiLink) {
  return link.label || link.target.split("/").pop() || link.target
}

/**
 * The vault root that holds `directory`: the nearest ancestor with an `.obsidian` folder, which is
 * what makes a folder an Obsidian vault. Without one the directory is no vault and links stay text.
 */
export function vaultRoot(directory: string) {
  for (let current = path.resolve(directory); ; current = path.dirname(current)) {
    if (existsSync(path.join(current, ".obsidian"))) return current
    if (path.dirname(current) === current) return undefined
  }
}

/** The notes of a vault by the two names a link may use: its path, and its file name alone. */
export interface VaultIndex {
  /** An absolute note path by its vault-relative path, lowercased and without `.md`. */
  readonly byPath: ReadonlyMap<string, string>
  /** An absolute note path by its file name, lowercased and without `.md`. */
  readonly byName: ReadonlyMap<string, string>
}

/** Reads every note under `root`, skipping the folders that never hold notes. */
export function scanVault(root: string) {
  const byPath = new Map<string, string>()
  const byName = new Map<string, string>()
  const walk = (directory: string, depth: number) => {
    if (depth > MAX_DEPTH) return
    const entries = readdirSync(directory, { withFileTypes: true }).toSorted((a, b) => a.name.localeCompare(b.name))
    for (const entry of entries) {
      // Dot folders hold vault state, not notes; a vault may still keep a dot-named note at its root.
      if (entry.name.startsWith(".") || SKIP.has(entry.name)) continue
      const file = path.join(directory, entry.name)
      if (entry.isDirectory()) {
        walk(file, depth + 1)
        continue
      }
      if (!NOTE.test(entry.name)) continue
      const relative = path.relative(root, file).replace(/\\/g, "/")
      const key = relative.slice(0, -path.extname(relative).length).toLowerCase()
      const name = path.basename(key)
      byPath.set(key, file)
      // Obsidian resolves a repeated file name to the note closest to the root, and the walk reads in order.
      const known = byName.get(name)
      if (!known || key.split("/").length < path.relative(root, known).split(path.sep).length) byName.set(name, file)
    }
  }
  walk(root, 0)
  return { byPath, byName } satisfies VaultIndex
}

/** The note a link names, as Obsidian resolves it: by path first, then by file name anywhere in the vault. */
export function resolveWikiLink(index: VaultIndex, target: string) {
  const key = target.replace(/^\.\//, "").replace(/\\/g, "/").replace(NOTE, "").toLowerCase()
  return index.byPath.get(key) ?? index.byName.get(path.posix.basename(key))
}

/**
 * Returns a `<markdown>` ref that shows `[[note]]` and `[[note|label]]` as links and opens the note in
 * the user's editor on click. A link whose note the vault does not hold stays text, so a typo never
 * becomes a dead link.
 */
export function createWikiLinks(input: {
  readonly renderer: CliRenderer
  /** The vault root to resolve against, or undefined outside a vault. */
  readonly root: () => string | undefined
  readonly open: (file: string) => unknown
  readonly fail: (error: unknown) => void
}) {
  // The scan a vault root produced, and when it ran, so links resolve without reading the disk again.
  let scanned: { root: string; at: number; index: VaultIndex } | undefined
  const index = () => {
    const root = input.root()
    if (!root) return undefined
    const now = Date.now()
    if (scanned?.root === root && now - scanned.at < SCAN_INTERVAL) return scanned.index
    try {
      const found = scanVault(root)
      scanned = { root, at: now, index: found }
      return found
    } catch {
      // An unreadable vault keeps the links it resolved last, and the text it never resolved.
      return scanned?.root === root ? scanned.index : undefined
    }
  }

  const linkSpans: MarkdownInlineHook = (spans, context) => {
    if (context.tableCell) return spans
    const vault = index()
    if (!vault) return spans
    const style = context.syntaxStyle.mergeStyles("markup.link.url")
    return spans.flatMap((span) => {
      // Markdown already made this a link, or it is a code span: leave it as the source wrote it.
      if (span.link || span.code) return [span]
      const links = wikiLinks(span.text)
      if (links.length === 0) return [span]
      const cuts = [0, ...links.flatMap((link) => [link.start, link.end]), span.text.length]
      return cuts.slice(1).flatMap((end, index) => {
        const text = span.text.slice(cuts[index], end)
        const link = index % 2 ? links[(index - 1) / 2] : undefined
        if (!link) return text ? [{ ...span, text }] : []
        const file = resolveWikiLink(vault, link.target)
        if (!file) return [{ ...span, text }]
        return [
          {
            ...span,
            // Raw markdown mode shows the source, as it does for every other marker.
            text: context.conceal ? wikiLinkText(link) : text,
            fg: style.fg ?? span.fg,
            attributes: style.attributes | TextAttributes.UNDERLINE,
            target: file,
          },
        ]
      })
    })
  }

  // Solid calls refs before setting content, so the first parse already runs the hook.
  return (renderable: MarkdownRenderable) => {
    const previous = renderable.inlineHook
    const filter = renderable.inlineHookFilter
    renderable.inlineHook = previous ? (spans, context) => previous(linkSpans(spans, context), context) : linkSpans
    // An earlier hook without a filter already sees every block.
    renderable.inlineHookFilter = previous && !filter ? undefined : [...(filter ?? []), "[["]
    // Session links claim the click handler too, so a click that is not a note stays theirs.
    const clicked = renderable.onMouseUp
    renderable.onMouseUp = (event) => {
      if (!plainClick(input.renderer, event)) return clicked?.(event)
      const file = renderable.targetAt(event.x, event.y)
      if (!file || !path.isAbsolute(file)) return clicked?.(event)
      event.stopPropagation()
      void Promise.resolve(input.open(file)).catch(input.fail)
    }
  }
}

/** `createWikiLinks` for the session's location, opening notes in the editor and reporting failures in a toast. */
export function useWikiLinks() {
  const renderer = useRenderer()
  const data = useData()
  const toast = useToast()
  return createWikiLinks({
    renderer,
    root: () => vaultRoot(data.location.default().directory),
    open: (file) => void openPath(file),
    fail: (error) => toast.error(error),
  })
}

/** A `<markdown>` ref, as a component passes one to the `ref` prop. */
export type WikiLinkRef = ReturnType<typeof useWikiLinks>
