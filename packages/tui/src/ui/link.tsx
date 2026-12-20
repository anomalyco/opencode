import type { JSX } from "solid-js"
import type { CliRenderer, MouseEvent, RGBA } from "@opentui/core"
import { useRenderer } from "@opentui/solid"
import { openUrl } from "@opencode/util/open"

export interface LinkProps {
  href: string
  children?: JSX.Element | string
  fg?: RGBA
  bg?: RGBA
  width?: number | "auto" | `${number}%`
  wrapMode?: "word" | "none"
}

/**
 * JetBrains IDEs 2026.3+ (libghostty-backed reworked terminal) install `Osc8HyperlinksRenderer`
 * unconditionally and open clicked OSC 8 hyperlinks in the browser even while forwarding the plain
 * left-click to the TUI. Skip OpenCode's own `openUrl` call so one click opens a single tab.
 */
export function terminalOpensOsc8Links(
  renderer: Pick<CliRenderer, "capabilities">,
  env: Record<string, string | undefined> = process.env,
) {
  return (
    env.TERMINAL_EMULATOR === "JetBrains-JediTerm" &&
    renderer.capabilities?.hyperlinks === true &&
    renderer.capabilities.multiplexer === "none" &&
    renderer.capabilities.terminal.name.toLowerCase() === "ghostty"
  )
}

/**
 * Link component that renders clickable hyperlinks.
 * Clicking anywhere on the link text opens the URL in the default browser.
 */
export function Link(props: LinkProps) {
  const renderer = useRenderer()
  const displayText = props.children ?? props.href

  return (
    <text
      fg={props.fg}
      bg={props.bg}
      width={props.width}
      wrapMode={props.wrapMode}
      onMouseUp={() => {
        if (terminalOpensOsc8Links(renderer)) return
        openUrl(props.href).catch(() => {})
      }}
    >
      <a href={props.href}>{displayText}</a>
    </text>
  )
}

/**
 * Returns the hyperlink under a plain left click. opentui marks the release that ends a selection gesture with
 * `isDragging`, and a fresh "cell" selection means the pointer never moved; other releases, such as the end of a drag
 * that started outside text, are not clicks. Each rendered cell stores its full URL, so a click on any row of a wrapped
 * link resolves the whole link. Modified clicks are left to the terminal's own hyperlink handling.
 */
export function clickedLink(renderer: CliRenderer, event: MouseEvent) {
  if (!plainClick(renderer, event)) return
  return renderer.getLinkAt(event.x, event.y) ?? undefined
}

/** The http(s) URLs in plain text, split like the web app's linked text. */
export function urlRanges(text: string) {
  return Array.from(text.matchAll(/https?:\/\/[^\s<>"'`]+/g)).flatMap((match) => {
    // Sentence punctuation and closing brackets after a URL are almost never part of it.
    const href = match[0].replace(/[),.;:!?\]]+$/, "")
    if (!URL.canParse(href)) return []
    return [{ start: match.index, end: match.index + href.length, href }]
  })
}

export function plainClick(renderer: CliRenderer, event: MouseEvent) {
  if (!event.isDragging || event.modifiers.ctrl || event.modifiers.alt || event.modifiers.shift) return false
  const selection = renderer.getSelection()
  return selection?.isStart === true && selection.behavior === "cell"
}
