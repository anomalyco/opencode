import type { JSX } from "solid-js"
import type { CliRenderer, MouseEvent, RGBA } from "@opentui/core"
import { useRenderer } from "@opentui/solid"
import { openUrl } from "@opencode/util/open"
import { useClipboard } from "../context/clipboard"
import { useToast } from "./toast"

export interface LinkProps {
  href: string
  children?: JSX.Element | string
  fg?: RGBA
  bg?: RGBA
  width?: number | "auto" | `${number}%`
  wrapMode?: "word" | "none"
}

/**
 * Link component that renders clickable hyperlinks.
 * A plain click anywhere on the link text opens the URL in the default browser, or copies it when there is none.
 */
export function Link(props: LinkProps) {
  const renderer = useRenderer()
  const openLink = useOpenLink()
  const displayText = props.children ?? props.href

  return (
    <text
      fg={props.fg}
      bg={props.bg}
      width={props.width}
      wrapMode={props.wrapMode}
      onMouseUp={(event) => {
        if (!plainClick(renderer, event)) return
        // Outside dialogs the app's root handler would also open this link.
        event.stopPropagation()
        openLink(props.href)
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

/**
 * Whether a browser opened from this process can reach the user. Over SSH or on a headless host the opener runs on the
 * remote machine and usually fails without an error. On Linux an explicit $BROWSER (which remote editors set to forward
 * links to the client) or a forwarded display still works.
 */
function canOpenBrowser() {
  if (process.platform === "linux")
    return Boolean(
      process.env.BROWSER || process.env.DISPLAY || process.env.WAYLAND_DISPLAY || process.env.WSL_DISTRO_NAME,
    )
  return !process.env.SSH_CONNECTION && !process.env.SSH_TTY && !process.env.SSH_CLIENT
}

/** Opens a clicked link in the browser, or copies it when a browser opened here would not reach the user. */
export function useOpenLink() {
  const toast = useToast()
  const clipboard = useClipboard()
  return (url: string) => {
    if (canOpenBrowser()) return void openUrl(url).catch(toast.error)
    void clipboard
      .write(url)
      .then(() => toast.show({ message: "No browser available here. Copied URL to clipboard", variant: "info" }))
      .catch(toast.error)
  }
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
