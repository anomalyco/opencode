import type { SessionMessageUser } from "@opencode/client/promise"
import { MessageOrigin } from "@opencode/schema/message-origin"
import { createMemo, createSignal, Show, type JSX } from "solid-js"
import { Icon } from "@opencode/ui/icon"
import { useData } from "../context"
import { useI18n } from "@opencode/ui/context/i18n"

/** A message's host-supplied metadata, as the client's generated message types carry it. */
type OriginMessage = { metadata?: NonNullable<SessionMessageUser["metadata"]> }

/** The origin a message carries, reading `metadata.origin` with the legacy `metadata.automation` fallback. */
export const readOrigin = (message: OriginMessage) => MessageOrigin.read(message.metadata)

/** A Session or Automation ID shortened for a header, where the full one only matters on hover. */
const shortID = (id: string) => (id.length <= 12 ? id : `…${id.slice(-6)}`)

/**
 * One line naming where a triggered message came from, and a link when the host can open it. Anything but the user's
 * own words (and their voice) is someone else's input, so it reads as incoming rather than as the user's speech.
 */
export function MessageOriginCard(props: { origin: MessageOrigin.Origin; children?: JSX.Element }) {
  const data = useData()
  const i18n = useI18n()

  const session = createMemo(() => {
    const origin = props.origin

    return origin.type === "session" ? data.store.session.find((item) => item.id === origin.sessionID) : undefined
  })

  const header = () => {
    const origin = props.origin

    if (origin.type === "session") {
      const text = i18n.t("ui.message.origin.from", { title: session()?.title || shortID(origin.sessionID) })
      const href = data.sessionHref?.(origin.sessionID)

      return (
        <Show when={href} fallback={<span data-slot="user-message-origin-label">{text}</span>}>
          <a
            data-slot="user-message-origin-link"
            href={href}
            onClick={(event) => {
              if (event.button !== 0 || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return

              if (!data.navigateToSession) return

              event.preventDefault()
              data.navigateToSession(origin.sessionID)
            }}
          >
            {text}
          </a>
        </Show>
      )
    }

    if (origin.type === "automation") {
      const run = origin.run === undefined ? "" : ` #${origin.run}`
      const text = `${i18n.t("ui.message.origin.automation")} · ${shortID(origin.automationID)}${run}`
      const target = data.automations

      return (
        <Show when={target} fallback={<span data-slot="user-message-origin-label">{text}</span>}>
          {(target) => (
            <a
              data-slot="user-message-origin-link"
              href={target().href}
              onClick={(event) => {
                if (event.button !== 0 || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return
                event.preventDefault()
                target().open()
              }}
            >
              {text}
            </a>
          )}
        </Show>
      )
    }

    if (origin.type === "external") {
      const url = MessageOrigin.safeUrl(origin.url)

      return (
        <Show when={url} fallback={<span data-slot="user-message-origin-label">{origin.label}</span>}>
          {(url) => (
            <a data-slot="user-message-origin-link" href={url()} target="_blank" rel="noopener noreferrer">
              {origin.label}
            </a>
          )}
        </Show>
      )
    }

    return undefined
  }

  return (
    <div data-slot="user-message-origin" data-origin={props.origin.type}>
      <div data-slot="user-message-origin-header">{header()}</div>
      <Show when={props.children}>
        <div data-slot="user-message-origin-body">{props.children}</div>
      </Show>
    </div>
  )
}

/** A spoken prompt stays the user's own bubble; this only names how it arrived and offers its transcript. */
export function MessageVoiceOrigin(props: { label?: string; transcript?: string }) {
  const i18n = useI18n()
  const [open, setOpen] = createSignal(false)

  return (
    <div data-slot="user-message-voice-origin">
      <span data-slot="user-message-voice-label">
        {props.label ? `${i18n.t("ui.message.voice")} · ${props.label}` : i18n.t("ui.message.voice")}
      </span>
      <Show when={props.transcript}>
        {(transcript) => (
          <>
            <button
              type="button"
              data-slot="user-message-transcript-toggle"
              aria-expanded={open()}
              onClick={() => setOpen(!open())}
            >
              {i18n.t("ui.message.origin.transcript")}
              <Icon name="chevron-down" size="small" />
            </button>
            <Show when={open()}>
              <p data-slot="user-message-transcript">{transcript()}</p>
            </Show>
          </>
        )}
      </Show>
    </div>
  )
}
