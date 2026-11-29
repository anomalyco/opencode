import type { SessionMessageUser } from "@opencode/client/promise"
import { MessageOrigin } from "@opencode/schema/message-origin"
import { isFallbackTitle } from "@opencode/util/session-title-fallback"
import { Option, Schema } from "effect"
import { createMemo, createSignal, createUniqueId, Show } from "solid-js"
import { Icon } from "@opencode/ui/icon"
import { useI18n } from "@opencode/ui/context/i18n"
import { useData } from "../context"

/** A message's host-supplied metadata, as the client's generated message types carry it. */
type OriginMessage = { metadata?: NonNullable<SessionMessageUser["metadata"]> }

/** The origin a message carries, reading `metadata.origin` with the legacy `metadata.automation` fallback. */
export const readOrigin = (message: OriginMessage) => MessageOrigin.read(message.metadata)

/** A Session or Automation ID shortened for a header, preserving its prefix and unique tail. */
const shortID = (id: string) => (id.length <= 14 ? id : `${id.slice(0, 4)}…${id.slice(-6)}`)

const realTitle = (title: string | undefined) => {
  const trimmed = title?.trim()

  return trimmed && !isFallbackTitle(trimmed) ? trimmed : undefined
}

const decodeLegacyAutomationName = Schema.decodeUnknownOption(
  Schema.Struct({ name: Schema.String.check(Schema.isPattern(/\S/)) }),
)

const legacyAutomationName = (metadata: OriginMessage["metadata"]) =>
  Option.getOrUndefined(decodeLegacyAutomationName(metadata?.automation))?.name.trim()

function OriginHeaderLabel(props: {
  text: string
  tooltip: string
  href?: string
  external?: boolean
  onOpen?: () => void
}) {
  return (
    <Show
      when={props.href}
      fallback={
        <span data-slot="user-message-origin-label" dir="auto" title={props.tooltip}>
          {props.text}
        </span>
      }
    >
      {(href) => (
        <a
          data-slot="user-message-origin-link"
          dir="auto"
          href={href()}
          title={props.tooltip}
          target={props.external ? "_blank" : undefined}
          rel={props.external ? "noopener noreferrer" : undefined}
          onClick={(event) => {
            if (event.button !== 0 || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return

            if (!props.onOpen) return

            event.preventDefault()
            props.onOpen()
          }}
        >
          {props.text}
        </a>
      )}
    </Show>
  )
}

/**
 * One line naming where a triggered message came from, and a link when the host can open it. Anything but the user's
 * own words (and their voice) is someone else's input, so it renders as the header of an incoming user-message card.
 */
export function MessageOriginHeader(props: { origin: MessageOrigin.Origin; message: OriginMessage }) {
  const data = useData()
  const i18n = useI18n()

  // A host with a title lookup answers for an archived session and for this one, which the store's plain list cannot,
  // so the store is only the fallback for hosts without one.
  const session = createMemo(() => {
    const origin = props.origin

    if (origin.type !== "session" || data.sessionTitle) return undefined
    const item = data.store.session.find((entry) => entry.id === origin.sessionID)

    return item && !item.time.archived && item.id !== data.sessionID ? item : undefined
  })

  const content = () => {
    const origin = props.origin

    if (origin.type === "session") {
      const resolved = realTitle(data.sessionTitle ? data.sessionTitle(origin.sessionID) : session()?.title)

      return (
        <OriginHeaderLabel
          text={i18n.t("ui.message.origin.from", { title: resolved ?? shortID(origin.sessionID) })}
          tooltip={i18n.t("ui.message.origin.from", { title: resolved ?? origin.sessionID })}
          href={data.sessionHref?.(origin.sessionID)}
          onOpen={data.navigateToSession ? () => data.navigateToSession?.(origin.sessionID) : undefined}
        />
      )
    }

    if (origin.type === "automation") {
      const run = origin.run === undefined ? "" : ` #${origin.run}`

      const resolved =
        data.automations?.name?.(origin.automationID)?.trim() || legacyAutomationName(props.message.metadata)

      const target = data.automations

      return (
        <OriginHeaderLabel
          text={`${i18n.t("ui.message.origin.automation")} · ${resolved || shortID(origin.automationID)}${run}`}
          tooltip={`${i18n.t("ui.message.origin.automation")} · ${resolved || origin.automationID}${run}`}
          href={target?.href}
          onOpen={target?.open}
        />
      )
    }

    if (origin.type === "external") {
      return (
        <OriginHeaderLabel
          text={origin.label}
          tooltip={origin.label}
          href={MessageOrigin.safeUrl(origin.url)}
          external
        />
      )
    }

    return undefined
  }

  return <div data-slot="user-message-origin-header">{content()}</div>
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
