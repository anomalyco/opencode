import type { SessionMessageUser } from "@opencode/client/promise"
import { MessageOrigin } from "@opencode/schema/message-origin"
import { isFallbackTitle } from "@opencode/util/session-title-fallback"
import { Option, Schema } from "effect"
import { createMemo, createSignal, createUniqueId, Show } from "solid-js"
import { Icon } from "@opencode/ui/icon"
import { useI18n } from "@opencode/ui/context/i18n"
import { useData } from "../context"

type IncomingOrigin = Exclude<MessageOrigin.Origin, MessageOrigin.Voice>

/** A Session or Automation ID shortened for a header, preserving its prefix and unique tail. */
const shortID = (id: string) => (id.length <= 14 ? id : `${id.slice(0, 4)}…${id.slice(-6)}`)

const realTitle = (title: string | undefined) => {
  const trimmed = title?.trim()

  return trimmed && !isFallbackTitle(trimmed) ? trimmed : undefined
}

const decodeLegacyAutomationName = Schema.decodeUnknownOption(
  Schema.Struct({ name: Schema.String.check(Schema.isPattern(/\S/)) }),
)

const legacyAutomationName = (metadata: SessionMessageUser["metadata"]) =>
  Option.getOrUndefined(decodeLegacyAutomationName(metadata?.automation))?.name.trim()

/**
 * One line naming where a triggered message came from, and a link when the host can open it. Anything but the user's
 * own words (and their voice) is someone else's input, so it renders as the header of an incoming user-message card.
 */
export function MessageOriginHeader(props: { origin: IncomingOrigin; metadata?: SessionMessageUser["metadata"] }) {
  const data = useData()
  const i18n = useI18n()

  // A host with a title lookup answers for archived sessions, which the store's plain list cannot, so the store is
  // only the fallback for hosts without one. Self-origin messages keep their ID instead of repeating the active title.
  const session = createMemo(() => {
    const origin = props.origin

    if (origin.type !== "session" || data.sessionTitle || origin.sessionID === data.sessionID) return undefined
    const item = data.store.session.find((entry) => entry.id === origin.sessionID)

    return item && !item.time.archived ? item : undefined
  })

  const header = createMemo(() => {
    const origin = props.origin

    if (origin.type === "session") {
      const lookup =
        origin.sessionID === data.sessionID
          ? undefined
          : data.sessionTitle
            ? data.sessionTitle(origin.sessionID)
            : session()?.title

      const resolved = realTitle(lookup)

      return {
        text: i18n.t("ui.message.origin.from", { title: resolved ?? shortID(origin.sessionID) }),
        tooltip: i18n.t("ui.message.origin.from", { title: resolved ?? origin.sessionID }),
        href: data.sessionHref?.(origin.sessionID),
        external: false,
        onOpen: data.navigateToSession ? () => data.navigateToSession?.(origin.sessionID) : undefined,
      }
    }

    if (origin.type === "automation") {
      const run = origin.run === undefined ? "" : ` #${origin.run}`

      const resolved =
        data.automations?.name?.(origin.automationID)?.trim() || legacyAutomationName(props.metadata)

      return {
        text: `${i18n.t("ui.message.origin.automation")} · ${resolved || shortID(origin.automationID)}${run}`,
        tooltip: `${i18n.t("ui.message.origin.automation")} · ${resolved || origin.automationID}${run}`,
        href: data.automations?.href,
        external: false,
        onOpen: data.automations?.open,
      }
    }

    return {
      text: origin.label,
      tooltip: origin.label,
      href: MessageOrigin.safeUrl(origin.url),
      external: true,
      onOpen: undefined,
    }
  })

  return (
    <div data-slot="user-message-origin-header">
      <Show
        when={header().href}
        fallback={
          <span data-slot="user-message-origin-label" dir="auto" title={header().tooltip}>
            {header().text}
          </span>
        }
      >
        {(href) => (
          <a
            data-slot="user-message-origin-link"
            dir="auto"
            href={href()}
            title={header().tooltip}
            target={header().external ? "_blank" : undefined}
            rel={header().external ? "noopener noreferrer" : undefined}
            onClick={(event) => {
              if (event.button !== 0 || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return
              const onOpen = header().onOpen

              if (!onOpen) return

              event.preventDefault()
              onOpen()
            }}
          >
            {header().text}
          </a>
        )}
      </Show>
    </div>
  )
}

/** A spoken prompt stays the user's own bubble; this only names how it arrived and offers its transcript. */
export function MessageVoiceOrigin(props: { label?: string; transcript?: string }) {
  const i18n = useI18n()
  const [open, setOpen] = createSignal(false)
  const transcriptID = createUniqueId()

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
              aria-controls={open() ? transcriptID : undefined}
              onClick={() => setOpen(!open())}
            >
              {i18n.t("ui.message.origin.transcript")}
              <Icon name="chevron-down" size="small" />
            </button>
            <Show when={open()}>
              <p id={transcriptID} data-slot="user-message-transcript">
                {transcript()}
              </p>
            </Show>
          </>
        )}
      </Show>
    </div>
  )
}
