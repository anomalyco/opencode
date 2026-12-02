import { TextAttributes, type ScrollBoxRenderable } from "@opentui/core"
import { useTerminalDimensions } from "@opentui/solid"
import { createMemo, createResource, createSignal, For, Show } from "solid-js"
import { pairingQRLink, reachableURLs } from "@opencode/util/pairing-link"
import { renderUnicodeCompact } from "@opencode/util/qr"
import { useConfig } from "../config"
import { useClient } from "../context/client"
import { Keymap } from "../context/keymap"
import { useTheme } from "../context/theme"
import { DIALOG_INSET, DialogHeader, DialogLayout, dialogWidth, useDialog } from "../ui/dialog"
import { Link } from "../ui/link"
import { errorMessage } from "../util/error"
import { getScrollAcceleration } from "../util/scroll"

const LINKS_COL_WIDTH = 29

export function DialogPair() {
  const client = useClient()
  const dialog = useDialog()
  const config = useConfig().data
  const dimensions = useTerminalDimensions()
  const theme = useTheme().surface("dialog")
  const [loadError, setLoadError] = createSignal<unknown>()
  const maxHeight = createMemo(() => Math.max(8, dimensions().height - 6))
  let scroll: ScrollBoxRenderable | undefined

  dialog.setSize("large")
  dialog.setCentered(true)

  Keymap.createLayer(() => ({
    mode: "modal",
    commands: [
      ...["up", "k"].map((bind) => ({ bind, title: "Scroll up", group: "Dialog", run: () => scroll?.scrollBy(-1) })),
      ...["down", "j"].map((bind) => ({ bind, title: "Scroll down", group: "Dialog", run: () => scroll?.scrollBy(1) })),
      { bind: "pageup", title: "Previous page", group: "Dialog", run: () => scroll?.scrollBy(-maxHeight()) },
      { bind: "pagedown", title: "Next page", group: "Dialog", run: () => scroll?.scrollBy(maxHeight()) },
      { bind: "home", title: "Scroll to top", group: "Dialog", run: () => scroll?.scrollTo(0) },
      { bind: "end", title: "Scroll to bottom", group: "Dialog", run: () => scroll?.scrollTo(Infinity) },
    ],
  }))

  const [info] = createResource(() =>
    Promise.all([client.api.server.info(), client.api.server.pair()])
      .then(([server, pairing]) => {
        const urls = server.urls.filter((url) => URL.canParse(url))
        const link = (url: string) => new URL(`/auth/connect/${pairing.code}`, url).href
        const local = server.urls[0] ? (URL.parse(server.urls[0]) ?? undefined) : undefined
        if (local) local.hostname = "localhost"
        // The QR code carries only addresses the scanning device can reach, including the remote access tunnel
        // when it is on, so the phone also pairs away from this network.
        const qr = pairingQRLink({ code: pairing.code, urls, name: server.hostname })
        return {
          links: urls.map(link),
          localhost: local ? link(local.href) : undefined,
          minutes: Math.round(pairing.expires_in / 60),
          reachable: reachableURLs(urls).length > 0,
          qr: qr === undefined ? undefined : renderUnicodeCompact(qr, { border: 1 }),
        }
      })
      .catch((error) => {
        setLoadError(error)
        return undefined
      }),
  )
  // QR rows cannot wrap, and the code grows with every address it carries, so it sits beside the links only where it
  // fits there, and is replaced by a hint where it fits nowhere.
  const qrWidth = createMemo(() => info()?.qr?.indexOf("\n") ?? 0)
  const bodyWidth = createMemo(() =>
    Math.max(0, Math.min(dialogWidth("large"), dimensions().width - 2) - DIALOG_INSET * 2),
  )
  const horizontal = createMemo(
    () => qrWidth() > 0 && dimensions().width >= 96 && LINKS_COL_WIDTH + 2 + qrWidth() <= bodyWidth(),
  )
  const content = () => {
    const value = info()
    if (!value) return
    return (
      <box flexDirection={horizontal() ? "row" : "column"} alignItems={horizontal() ? "flex-start" : "center"} gap={2}>
        <box width={horizontal() ? LINKS_COL_WIDTH : "100%"} flexShrink={0} gap={1}>
          <text fg={theme.text.muted} wrapMode="word">
            Open a link to connect. Links work once and expire in {value.minutes} minutes.
          </text>
          <Show when={value.localhost}>
            {(url) => (
              <box>
                <text fg={theme.text.muted}>This device</text>
                <Link href={url()} fg={theme.text.base}>
                  {url()}
                </Link>
              </box>
            )}
          </Show>
          <box>
            <text fg={theme.text.muted}>Links</text>
            <For each={value.links}>
              {(url) => (
                <Link href={url} fg={theme.text.base}>
                  {url}
                </Link>
              )}
            </For>
          </box>
          <Show when={!value.reachable}>
            <text fg={theme.text.muted} wrapMode="word">
              Run `opencode pair --remote` or enable Remote access in Desktop Settings to pair from anywhere, or
              `opencode service set hostname 0.0.0.0` to pair on this network.
            </text>
          </Show>
          <Show when={value.reachable && !value.qr}>
            <text fg={theme.text.muted} wrapMode="word">
              The addresses are too long for a QR code; open a link instead.
            </text>
          </Show>
        </box>
        <Show when={value.qr}>
          {(qr) => (
            <box
              width={horizontal() ? undefined : "100%"}
              flexGrow={horizontal() ? 1 : 0}
              flexShrink={0}
              alignItems={horizontal() ? "flex-end" : "center"}
            >
              <Show
                when={qrWidth() <= bodyWidth()}
                fallback={
                  <text fg={theme.text.muted} wrapMode="word">
                    Widen the terminal to show the QR code.
                  </text>
                }
              >
                <text fg={theme.text.base}>{qr()}</text>
              </Show>
            </box>
          )}
        </Show>
      </box>
    )
  }

  return (
    <DialogLayout header={<DialogHeader title="Pair" />}>
      <Show
        when={loadError()}
        fallback={
          <Show when={info()} fallback={<text fg={theme.text.muted}>Loading server information…</text>}>
            {/* The QR code can be taller than the terminal, beside the links or under them, so the body scrolls. */}
            <scrollbox
              id="pair-body"
              ref={(element: ScrollBoxRenderable) => (scroll = element)}
              maxHeight={maxHeight()}
              contentOptions={{ minHeight: 0 }}
              scrollbarOptions={{ visible: false }}
              scrollAcceleration={getScrollAcceleration(config)}
            >
              {content()}
            </scrollbox>
          </Show>
        }
      >
        {(error) => (
          <box>
            <text fg={theme.text.feedback.error.base} attributes={TextAttributes.BOLD}>
              Could not load server information
            </text>
            <text fg={theme.text.muted}>{errorMessage(error())}</text>
            <text fg={theme.text.muted}>Close and reopen Pair to try again.</text>
          </box>
        )}
      </Show>
    </DialogLayout>
  )
}
