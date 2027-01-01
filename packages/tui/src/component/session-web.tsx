import { createSignal } from "solid-js"
import type { MouseEvent } from "@opentui/core"
import { openUrl } from "@opencode/util/open"
import { useClient } from "../context/client"
import { useClipboard } from "../context/clipboard"
import { useTheme } from "../context/theme"
import { useToast } from "../ui/toast"
import { errorMessage } from "../util/error"

/**
 * The web chat address for `sessionID`: the server origin opens the session, and a one-time
 * pairing code in the fragment signs the browser in (Rune Web redeems it and drops the fragment).
 */
export function sessionWebURL(base: string, sessionID: string, code: string) {
  const url = new URL(base)
  url.searchParams.set("session", sessionID)
  url.hash = `pair=${encodeURIComponent(code)}`
  return url.href
}

/** Opens the current session in the web chat interface, falling back to the clipboard when no browser opens. */
export function useOpenSessionInWeb() {
  const client = useClient()
  const clipboard = useClipboard()
  const toast = useToast()
  return async (sessionID: string) => {
    try {
      const [info, pairing] = await Promise.all([
        client.url ? undefined : client.api.server.info(),
        client.api.server.pair(),
      ])
      const base = client.url ?? info?.urls[0] ?? "http://127.0.0.1:4096"
      const url = sessionWebURL(base, sessionID, pairing.code)
      try {
        await openUrl(url)
      } catch {
        await clipboard.write(url)
        toast.show({ message: `Open in browser: ${url}`, variant: "info", duration: 10000 })
      }
    } catch (error) {
      toast.show({ message: errorMessage(error), variant: "error" })
    }
  }
}

/** Session-level action in the prompt footer: opens the session in the web chat interface. */
export function SessionWebAction(props: { sessionID: string }) {
  const theme = useTheme()
  const open = useOpenSessionInWeb()
  const [hover, setHover] = createSignal(false)
  return (
    <text
      flexShrink={0}
      wrapMode="none"
      fg={hover() ? theme.text.action.secondary.hovered : theme.text.action.secondary.base}
      onMouseOver={() => setHover(true)}
      onMouseOut={() => setHover(false)}
      onMouseUp={(event: MouseEvent) => {
        if (event.button !== 0) return
        void open(props.sessionID)
      }}
    >
      Open in web
    </text>
  )
}
