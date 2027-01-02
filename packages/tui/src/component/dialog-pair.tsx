import { TextAttributes } from "@opentui/core"
import { useTerminalDimensions } from "../util/terminal-dimensions"
import { createMemo, createResource, createSignal, For, Show } from "solid-js"
import { renderUnicodeCompact } from "@opencode/util/qr"
import { useClient } from "../context/client"
import { useTheme } from "../context/theme"
import { DialogHeader, DialogLayout, useDialog } from "../ui/dialog"
import { Link } from "../ui/link"
import { errorMessage } from "../util/error"

function isLoopback(hostname: string) {
  const host = hostname.replace(/\.$/, "").toLowerCase()
  if (host === "localhost" || host === "::1" || host === "[::1]" || host.endsWith(".localhost")) return true
  const octets = host.split(".")
  return (
    octets.length === 4 &&
    octets[0] === "127" &&
    octets.every((part) => /^\d+$/.test(part) && Number(part) <= 255)
  )
}

const DEFAULT_RELAY_URL = "wss://p2p.anoma.ly/ws"

function customRelays(relays?: ReadonlyArray<string>) {
  if (!relays) return undefined
  const cleaned = relays.map((url) => url.trim()).filter(Boolean)
  if (cleaned.length === 0) return undefined
  if (cleaned.length === 1 && cleaned[0]?.replace(/\/+$/, "") === DEFAULT_RELAY_URL) return undefined
  return cleaned
}

export function buildPairView(
  server: {
    readonly urls: ReadonlyArray<string>
    readonly experimental?: {
      readonly devices?: { readonly p2pPairing?: boolean; readonly relays?: ReadonlyArray<string> }
    }
  },
  pairing: {
    readonly code: string
    readonly expires_in: number
    readonly experimental?: { readonly id?: string }
  },
) {
  const devices = server.experimental?.devices?.p2pPairing === true
  const relays = devices ? customRelays(server.experimental?.devices?.relays) : undefined
  const link = (url: string) => new URL(`/auth/connect/${pairing.code}`, url).href
  const local = server.urls[0] ? new URL(server.urls[0]) : undefined
  if (local) local.hostname = "localhost"
  const links = server.urls.map(link)
  const remote = server.urls.filter((url) => !isLoopback(new URL(url).hostname))
  const qrUrls = remote.length > 0 ? remote : server.urls
  const qrPayload = devices
    ? JSON.stringify({
        code: pairing.code,
        ...(qrUrls.length > 0 ? { urls: qrUrls } : {}),
        ...(relays ? { relays } : {}),
      })
    : remote[0]
      ? link(remote[0])
      : undefined
  return {
    code: pairing.code,
    devices,
    links,
    qrPayload,
    localhost: local ? link(local.href) : undefined,
    minutes: Math.round(pairing.expires_in / 60),
    loopback: server.urls.some((url) => ["localhost", "127.0.0.1", "[::1]"].includes(new URL(url).hostname)),
  }
}

export function DialogPair() {
  const client = useClient()
  const dialog = useDialog()
  const dimensions = useTerminalDimensions()
  const theme = useTheme().surface("dialog")
  const [loadError, setLoadError] = createSignal<unknown>()

  dialog.setSize("large")
  dialog.setCentered(true)

  const [info] = createResource(() =>
    Promise.all([client.api.server.info(), client.api.server.pair()])
      .then(([server, pairing]) => buildPairView(server, pairing))
      .catch((error) => {
        setLoadError(error)
        return undefined
      }),
  )
  const horizontal = createMemo(() => dimensions().width >= 96)
  const content = () => {
    const value = info()
    if (!value) return
    return (
      <box flexDirection={horizontal() ? "row" : "column"} alignItems={horizontal() ? "flex-start" : "center"} gap={2}>
        <box width={horizontal() ? 29 : "100%"} flexShrink={0} gap={1}>
          <text fg={theme.text.muted} wrapMode="word">
            Open a link to connect. Links work once and expire in {value.minutes} minutes.
          </text>
          <Show when={!value.devices && value.localhost}>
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
          <Show when={!value.devices && value.loopback}>
            <text fg={theme.text.muted} wrapMode="word">
              Run `opencode service set hostname 0.0.0.0` to access the service remotely.
            </text>
          </Show>
        </box>
        <box
          width={horizontal() ? undefined : "100%"}
          flexGrow={horizontal() ? 1 : 0}
          flexShrink={0}
          gap={1}
          alignItems={horizontal() ? "flex-end" : "center"}
        >
          <Show when={value.qrPayload}>
            {(payload) => <text fg={theme.text.base}>{renderUnicodeCompact(payload(), { border: 1 })}</text>}
          </Show>
          <Show when={value.devices}>
            <text fg={theme.text.base} attributes={TextAttributes.BOLD}>
              {value.code}
            </text>
          </Show>
        </box>
      </box>
    )
  }

  return (
    <DialogLayout header={<DialogHeader title="Pair" />}>
      <Show
        when={loadError()}
        fallback={
          <Show when={info()} fallback={<text fg={theme.text.muted}>Loading server information…</text>}>
            <Show
              when={dimensions().height >= 36}
              fallback={
                <scrollbox
                  height={Math.max(8, dimensions().height - Math.floor(dimensions().height / 4) - 6)}
                  scrollbarOptions={{ visible: false }}
                >
                  {content()}
                </scrollbox>
              }
            >
              {content()}
            </Show>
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
