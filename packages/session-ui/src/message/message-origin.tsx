import type { SessionMessageUser } from "@opencode/client/promise"
import { MessageOrigin } from "@opencode/schema/message-origin"
import { isFallbackTitle } from "@opencode/util/session-title-fallback"
import { Option, Schema } from "effect"
import { createMemo, createSignal, createUniqueId, Show } from "solid-js"
import { Icon } from "@opencode/ui/icon"
import { useI18n } from "@opencode/ui/context/i18n"
import { useData } from "../context"
import { useMarkdown } from "../context/markdown"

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

/**
 * One line naming where a triggered message came from, and a link when the host can open it. Anything but the user's
 * own words (and their voice) is someone else's input, so it renders as the header of an incoming user-message card.
 */
export function MessageOriginHeader(props: { origin: MessageOrigin.Origin; message: OriginMessage }) {
  const data = useData()
  const markdown = useMarkdown()
  const i18n = useI18n()

  const session = createMemo(() => {
    const origin = props.origin

    return origin.type === "session" ? data.store.session.find((item) => item.id === origin.sessionID) : undefined
  })

  const content = () => {
    const origin = props.origin

    if (origin.type === "session") {
      const rawTitle = session() ? session()?.title : markdown?.sessionTitle?.(origin.sessionID)
      const resolved = realTitle(rawTitle)
      const text = i18n.t("ui.message.origin.from", { title: resolved ?? shortID(origin.sessionID) })
      const tooltip = i18n.t("ui.message.origin.from", { title: resolved ?? origin.sessionID })
      const href = data.sessionHref?.(origin.sessionID)

      return (
        <Show
          when={href}
          fallback={
            <span data-slot="user-message-origin-label" title={tooltip}>
              {text}
            </span>
          }
        >
          <a
            data-slot="user-message-origin-link"
            href={href}
            title={tooltip}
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

      const resolved =
        data.automations?.name?.(origin.automationID)?.trim() || legacyAutomationName(props.message.metadata)

      const text = `${i18n.t("ui.message.origin.automation")} · ${resolved || shortID(origin.automationID)}${run}`
      const tooltip = `${i18n.t("ui.message.origin.automation")} · ${resolved || origin.automationID}${run}`
      const target = data.automations

      return (
        <Show
          when={target}
          fallback={
            <span data-slot="user-message-origin-label" title={tooltip}>
              {text}
            </span>
          }
        >
          {(target) => (
            <a
              data-slot="user-message-origin-link"
              href={target().href}
              title={tooltip}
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
        <Show
          when={url}
          fallback={
            <span data-slot="user-message-origin-label" title={origin.label}>
              {origin.label}
            </span>
          }
        >
          {(url) => (
            <a
              data-slot="user-message-origin-link"
              href={url()}
              title={origin.label}
              target="_blank"
              rel="noopener noreferrer"
            >
              {origin.label}
            </a>
          )}
        </Show>
      )
    }

    return undefined
  }

  return (
    <div data-slot="user-message-origin-header" dir="auto">
      {content()}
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
              aria-controls={transcriptID}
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
