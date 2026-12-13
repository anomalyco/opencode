import {
  createEffect,
  createMemo,
  createSignal,
  For,
  Index,
  Match,
  on,
  onCleanup,
  onMount,
  Show,
  Switch,
  untrack,
  type ComponentProps,
  type JSX,
} from "solid-js"
import { createMediaQuery } from "@solid-primitives/media"
import { useData } from "../context"
import { useDialog } from "@opencode/ui/context/dialog"
import { useI18n } from "@opencode/ui/context/i18n"
import { Markdown } from "../components/markdown"
import { linkSegments } from "../components/link-segments"
import { LinkedText } from "../components/linked-text"
import {
  sessionReferenceClipboardText,
  sessionReferenceText,
  setupSessionLinks,
} from "../components/markdown-session-links"
import { useMarkdown } from "../context/markdown"
import { useSources } from "../context/sources"
import { SourcesChip } from "../sources/sources-chip"
import { TurnMediaGallery } from "../media/turn-gallery"
import type { TurnMediaFiles } from "../media/turn-media"
import type { TurnSources } from "../sources/sources"
import { ImagePreview } from "@opencode/ui/image-preview"
import { getFilename } from "@opencode/util/path"
import { AttachmentCard } from "./attachment-card"
import { UserMessageQuotes } from "./user-message-quotes"
import { TimelineSeparator } from "../components/timeline-separator"
import { Tooltip } from "@opencode/ui/tooltip"
import { IconButton } from "@opencode/ui/icon-button"
import { Menu } from "@opencode/ui/menu"
import { Icon } from "@opencode/ui/icon"
import { TextReveal } from "@opencode/ui/text-reveal"
import { TextShimmer } from "@opencode/ui/text-shimmer"
import { BasicTool } from "../components/basic-tool"
import { createDisclosure } from "../components/disclosure"
import { reasoningHeading } from "../timeline/projection"
import { Card } from "@opencode/ui/card"
import { springStyle } from "@opencode/ui/motion/solid"
import { userRunSpring, type UserRun } from "../timeline/user-runs"
import type {
  PromptAgentAttachment,
  PromptAttachment,
  SessionMessageAssistant,
  SessionMessageAssistantReasoning,
  SessionMessageCompaction,
  SessionMessageUser,
} from "@opencode/client/promise"
import type { SessionUserActions, SessionUserAttachmentReference, SessionUserComment } from "../actions"
import { agentLabel } from "./agent-label"
import { relativeAge, useNow } from "./relative-time"
import { isInterruptedError } from "../timeline/turn-phase-machine"
import { attached, deduplicateAttached, typeLabel } from "../components/message-file"
import { resolveAttachmentMediaTarget } from "./attachment-media-machine"
import { createAttachmentMedia } from "./attachment-media"
import {
  createCompactionEntranceState,
  DISPOSED_COMPACTION_ENTRANCE_EVENT,
  GRACE_ELAPSED_EVENT,
  selectCompactionEnter,
  transitionCompactionEntrance,
  type CompactionEntranceEffect,
  type CompactionEntranceEvent,
} from "./compaction-entrance-machine"
import {
  createMessageActionState,
  transitionMessageAction,
  viewMessageActions,
  type MessageAction,
  type MessageActionCapabilities,
  type MessageActionEvent,
} from "./action-machine"
import {
  createPacedTextState,
  DISPOSED_PACED_TEXT_EVENT,
  TEXT_RENDER_PACE_MS,
  transitionPacedText,
  type PacedTextEvent,
} from "./paced-text-machine"
import { createCopyFeedback, writeClipboard } from "../components/copy"
import { Option, Schema } from "effect"

const AttachedSecretSchema = Schema.Struct({
  name: Schema.String,
  scope: Schema.Literals(["global", "project"]),
})

const decodeAttachedSecrets = Schema.decodeUnknownOption(
  Schema.Struct({
    secrets: Schema.Array(AttachedSecretSchema),
  }),
)

type MetaItem = { label: string; variant?: boolean; tooltip?: () => JSX.Element }

// The variant follows the model name without a separator, so the model leads.
function modelItems(data: ReturnType<typeof useData>, model: SessionMessageAssistant["model"]): MetaItem[] {
  const name = data.store.provider?.all?.get(model.providerID)?.models?.[model.id]?.name ?? model.id

  // A prompt held for its Location's catalog names no model yet.
  if (!name) return []

  if (!model.variant || model.variant === "default") return [{ label: name }]

  return [{ label: name }, { label: model.variant[0]?.toUpperCase() + model.variant.slice(1), variant: true }]
}

function MetaItems(props: { items: MetaItem[]; slot: "user-message" | "text-part" }) {
  return (
    <For each={props.items}>
      {(item, index) => (
        <>
          <Show when={index() > 0 && !item.variant}>
            <span data-slot={`${props.slot}-meta-separator`} aria-hidden="true">
              {"\u00B7"}
            </span>
          </Show>
          <Tooltip appearance="compact" inactive={!item.tooltip} value={item.tooltip?.()} placement="top" gutter={4}>
            <span
              data-slot={`${props.slot}-meta-item`}
              data-variant={item.variant ? "" : undefined}
              dir={props.slot === "text-part" ? "auto" : undefined}
            >
              {item.label}
            </span>
          </Tooltip>
        </>
      )}
    </For>
  )
}

function SentTimeTooltip(props: { timestamp: number }) {
  const i18n = useI18n()
  const now = useNow()

  const relative = createMemo(() => {
    const age = relativeAge(props.timestamp, now())

    if (age.unit === "now") return i18n.t("ui.message.time.justNow")

    return new Intl.RelativeTimeFormat(i18n.locale(), { numeric: "always" }).format(-age.count, age.unit)
  })

  const absolute = createMemo(() =>
    new Intl.DateTimeFormat(i18n.locale(), {
      month: "short",
      day: "numeric",
      year: "numeric",
      hour: "numeric",
      minute: "2-digit",
      timeZoneName: "short",
    }).format(props.timestamp),
  )

  return (
    <>
      <span>{relative()}</span>
      <span data-slot="text-part-time-tooltip-muted" aria-hidden="true">
        {"\u00B7"}
      </span>
      <time data-slot="text-part-time-tooltip-muted" dateTime={new Date(props.timestamp).toISOString()}>
        {absolute()}
      </time>
    </>
  )
}

function MessageTimestamp(props: { timestamp: number }) {
  const i18n = useI18n()
  const now = useNow()
  const today = createMemo(() => new Date(now()).toDateString())
  const created = createMemo(() => new Date(props.timestamp))
  const isToday = createMemo(() => created().toDateString() === today())
  const time = createMemo(() => new Intl.DateTimeFormat(i18n.locale(), { timeStyle: "short" }).format(props.timestamp))

  const date = createMemo(() =>
    new Intl.DateTimeFormat(i18n.locale(), { dateStyle: "medium", timeStyle: "short" }).format(props.timestamp),
  )

  return (
    <time data-slot="message-timestamp" dateTime={created().toISOString()} title={date()}>
      <bdi>{isToday() ? time() : date()}</bdi>
    </time>
  )
}

function MessageActionButton(
  props: Pick<ComponentProps<"button">, "disabled" | "onMouseDown" | "onClick" | "aria-label"> & {
    copied: boolean
    label: JSX.Element
    size?: "small" | "normal"
  },
) {
  return (
    <Tooltip appearance="compact" value={props.label} placement="top" gutter={4} forceOpen={props.copied || undefined}>
      <IconButton
        icon={<Icon name={props.copied ? "check" : "copy"} />}
        size={props.size ?? "normal"}
        variant="ghost-muted"
        disabled={props.disabled}
        onMouseDown={props.onMouseDown}
        onClick={props.onClick}
        aria-label={props["aria-label"]}
      />
    </Tooltip>
  )
}

function UserMessageTransition(props: { active: boolean; children: JSX.Element }) {
  return (
    <span
      data-slot="user-message-transition"
      data-active={props.active}
      inert={!props.active}
      aria-hidden={!props.active}
    >
      <span data-slot="user-message-transition-inner">{props.children}</span>
    </span>
  )
}

// Token streaming dispatches here on every delta: the driver reuses one sync and one tick event, and the machine
// returns the same state when a delta changes nothing.
function createPacedValue(getValue: () => string, live?: () => boolean) {
  let state = createPacedTextState(untrack(getValue))
  const [value, setValue] = createSignal(untrack(getValue))
  let timer: ReturnType<typeof setTimeout> | undefined
  const syncEvent = { type: "sync" as const, text: "", live: false }
  const tickEvent = { type: "tick" as const, attempt: 0 }

  const tick = () => {
    timer = undefined
    dispatch(tickEvent)
  }

  const dispatch = (event: PacedTextEvent) => {
    const previous = state
    state = transitionPacedText(previous, event)

    if (state === previous) return

    if (state.status !== "pacing") {
      clearTimeout(timer)
      timer = undefined
    }

    if (state.status === "disposed" || previous.status === "disposed") return

    if (state.shown !== previous.shown) setValue(state.shown)

    if (state.status !== "pacing" || (previous.status === "pacing" && previous.attempt === state.attempt)) return
    tickEvent.attempt = state.attempt
    timer = setTimeout(tick, TEXT_RENDER_PACE_MS)
  }

  createEffect(() => {
    syncEvent.text = getValue()
    syncEvent.live = live?.() ?? false
    dispatch(syncEvent)
  })

  onCleanup(() => dispatch(DISPOSED_PACED_TEXT_EVENT))

  return value
}

export function PacedMarkdown(props: { text: string; cacheKey: string; streaming: boolean; media?: boolean }) {
  const value = createPacedValue(
    () => props.text,
    () => props.streaming,
  )

  return (
    <Show when={value()}>
      <Markdown
        text={value()}
        cacheKey={props.cacheKey}
        streaming={props.streaming}
        media={props.media}
        deferUntilReady
      />
    </Show>
  )
}

export function CurrentUserMessageDisplay(props: {
  sessionID: string
  message: SessionMessageUser
  text: string
  agent: string
  model: SessionMessageAssistant["model"]
  actions?: SessionUserActions
  comments?: SessionUserComment[]
  references?: SessionUserAttachmentReference[]
  voice?: boolean
  run?: UserRun
  /** The newest delivered prompt, whose revert undoes the last turn. */
  latest?: boolean
  /** Whether run changes snap now, while a message arrives, rather than spring. Omitted, folding always snaps. */
  runSnaps?: () => boolean
  /** The pointer is somewhere in this message's run, so its last bubble shows the run's meta line. */
  runHovered?: boolean
  /** An open menu keeps its run's meta line in view while the pointer is on the menu. */
  onMenuOpenChange?: (open: boolean) => void
  /** Folds a long message to its first lines with a Read more toggle. Omitted, the message always shows in full. */
  fold?: boolean
  showTimestamp?: boolean
  /** Whether a folded message is open. The timeline owns it so it survives row recycling. */
  expanded?: boolean
  onExpandedChange?: (expanded: boolean) => void
}) {
  const data = useData()
  const dialog = useDialog()
  const i18n = useI18n()

  const fold = createDisclosure({
    open: () => props.expanded,
    onOpenChange: (expanded) => props.onExpandedChange?.(expanded),
  })

  const expanded = fold.open
  const setExpanded = fold.setOpen

  const status = createMemo(() => props.actions?.pending?.status(props.message.id))
  // A prompt still `sending` has no server row yet, so nothing can move, delete, revert or fork it.
  const sending = createMemo(() => status() === "sending")
  const pending = createMemo(() => status() !== undefined && status() !== "queued" && !sending())
  const waiting = createMemo(() => status() === "steering" || status() === "stranded" || sending())
  const showTimestamp = () => props.showTimestamp && !waiting()
  // SAFETY: opted-in reads leave stored files as `media:` refs, a PromptAttachment variant the generated message type does not list.
  const files = createMemo(() => (props.message.files ?? []) as PromptAttachment[])
  const attachments = createMemo(() => deduplicateAttached(files().filter(attached)))
  const references = createMemo(() => props.references ?? [])
  const inlineFiles = createMemo(() => files().filter((file) => !!file.mention))
  const agents = createMemo(() => props.message.agents ?? [])
  const comments = createMemo(() => props.comments ?? [])
  // Quotes give a message without text a bubble of its own.
  const bubble = createMemo(() => !!props.text || comments().length > 0)
  const copyText = () => (props.voice ? props.text : props.message.text)

  // Mobile shows the current agent and model in the composer and switch notices, so repeating them per message is noise.
  const mobile = createMediaQuery("(max-width: 767px)")

  const agentItems = createMemo<MetaItem[]>(() => {
    const agent = agentLabel(props.agent, data.agents)

    return agent ? [{ label: agent }] : []
  })

  // The menu names the day relatively: Today and Yesterday, then the date this year, then the date with its year.
  // A plain function, not a memo, so each menu open compares against the current day.
  const sent = () => {
    const created = new Date(props.message.time.created)
    const now = new Date()
    const midnight = (date: Date) => new Date(date.getFullYear(), date.getMonth(), date.getDate()).getTime()
    const days = Math.round((midnight(now) - midnight(created)) / 86_400_000)
    const time = new Intl.DateTimeFormat(i18n.locale(), { timeStyle: "short" }).format(created)

    if (days === 0 || days === 1) {
      const day = new Intl.RelativeTimeFormat(i18n.locale(), { numeric: "auto" }).format(-days, "day")

      return `${day[0]?.toLocaleUpperCase(i18n.locale())}${day.slice(1)}, ${time}`
    }

    if (created.getFullYear() === now.getFullYear())
      return new Intl.DateTimeFormat(i18n.locale(), {
        month: "short",
        day: "numeric",
        hour: "numeric",
        minute: "2-digit",
      }).format(created)

    return new Intl.DateTimeFormat(i18n.locale(), { dateStyle: "medium", timeStyle: "short" }).format(created)
  }

  // A waiting steer reads agent · model · Pending; mobile shows the agent and model in the composer instead.
  const metaLabels = createMemo(() => (mobile() ? [] : [...agentItems(), ...modelItems(data, props.model)]))

  // In a run, only the last message keeps the meta line; every bubble offers its actions from its own chevron.
  // Bubble corners tighten where two bubbles meet, as in the iOS app's grouped corners.
  const folded = createMemo(() => !!props.run?.below && bubble())

  const meetsAbove = createMemo(
    () => !!props.run?.above && bubble() && attachments().length === 0 && references().length === 0,
  )

  const runPose = () => ({
    meta: folded() && !showTimestamp() ? 0 : 1,
    top: meetsAbove() ? 1 : 0,
    bottom: folded() ? 1 : 0,
  })

  // The first paint is the resting pose; the spring's first write lands a frame later.
  const restingPose = untrack(runPose)

  let root: HTMLDivElement | undefined
  springStyle(
    () => root,
    runPose,
    (el, value) => {
      el.style.setProperty("--user-run-meta", `${value.meta}`)
      el.style.setProperty("--user-run-top", `${value.top}`)
      el.style.setProperty("--user-run-bottom", `${value.bottom}`)
      el.toggleAttribute("data-run-meta-hidden", value.meta === 0)
    },
    // Folding a meta line away is instant while the next message grows in to take its place; otherwise it springs in step
    // with the line that replaces it.
    { ...userRunSpring, snap: () => folded() && (props.runSnaps?.() ?? true) },
  )

  // Delivery drops the Pending footer at once rather than fading it like the hover reveal.
  createEffect(
    on(
      waiting,
      (now, before) => {
        if (now || !before || !root) return
        const element = root
        element.toggleAttribute("data-delivering", true)
        requestAnimationFrame(() => element.toggleAttribute("data-delivering", false))
      },
      { defer: true },
    ),
  )

  const [action, setAction] = createSignal(createMessageActionState())

  const capabilities = createMemo<MessageActionCapabilities>(() => ({
    pending: pending(),
    canPending: !!props.actions?.pending,
    canRevert: !!props.actions?.revert,
    canFork: !!props.actions?.fork,
  }))

  const actionView = createMemo(() => viewMessageActions(action(), capabilities()))

  const runAction = (kind: MessageAction) => {
    const input = { sessionID: props.sessionID, messageID: props.message.id }

    if (kind === "queue") return props.actions?.pending?.queue(input)

    if (kind === "remove") return props.actions?.pending?.remove(input)

    if (kind === "revert") return props.actions?.revert?.(input)

    return props.actions?.fork?.(input)
  }

  const dispatch = (event: MessageActionEvent) => {
    const next = transitionMessageAction(action(), event)
    setAction(next.state)
    next.effects.forEach((effect) => {
      // The executor turns a synchronous throw into a rejection, so every outcome settles the attempt.
      void new Promise<void>((resolve) => resolve(runAction(effect.action))).then(
        () => dispatch({ type: "succeeded", attempt: effect.attempt }),
        () => dispatch({ type: "failed", attempt: effect.attempt }),
      )
    })
  }

  const request = (kind: MessageAction) => dispatch({ type: "requested", action: kind, capabilities: capabilities() })

  onCleanup(() => dispatch({ type: "disposed" }))

  const renderMenu = () => (
    <Show when={!sending()}>
      <span data-slot="user-message-menu">
        <Menu gutter={4} placement="top-end" onOpenChange={(open) => props.onMenuOpenChange?.(open)}>
          {/* The chevron explains itself, so it carries only an accessible name, no tooltip. */}
          <Menu.Trigger
            as={IconButton}
            icon={<Icon name="chevron-down" />}
            size="small"
            variant="ghost-muted"
            onMouseDown={(event: MouseEvent) => event.preventDefault()}
            onClick={(event: MouseEvent) => event.stopPropagation()}
            aria-label={i18n.t("ui.message.moreActions")}
          />
          <Menu.Portal>
            <Menu.Content>
              <Menu.Group>
                <Menu.GroupLabel>
                  <Show when={!waiting()} fallback={i18n.t("ui.message.pending")}>
                    <time dateTime={new Date(props.message.time.created).toISOString()}>{sent()}</time>
                  </Show>
                </Menu.GroupLabel>
              </Menu.Group>
              <Menu.Separator />
              <Show when={pending() && props.actions?.pending}>
                <Menu.Item disabled={actionView().disabled.queue} onSelect={() => request("queue")}>
                  <Icon name="bullet-list" />
                  {i18n.t("ui.message.moveToQueue")}
                </Menu.Item>
              </Show>
              <Menu.Item disabled={!copyText()} onSelect={() => void writeClipboard(copyText())}>
                <Icon name="copy" />

                {i18n.t("ui.message.copyMessage")}
              </Menu.Item>
              {/* Like the iOS app, a Voice message also offers the full prompt the session received. */}
              <Show when={props.voice}>
                <Menu.Item onSelect={() => void writeClipboard(props.message.text)}>
                  <Icon name="copy" />
                  {i18n.t("ui.message.copyFullMessage")}
                </Menu.Item>
              </Show>
              {/* A pending steer has no history to fork from yet. */}
              <Show when={!pending()}>
                <Menu.Item disabled={actionView().disabled.fork} onSelect={() => request("fork")}>
                  <Icon name="fork" />
                  {i18n.t("ui.message.forkMessage")}
                </Menu.Item>
              </Show>
              {/* A pending steer is withdrawn rather than reverted; a sent message reverts only where the host allows it. */}
              <Show
                when={pending() && props.actions?.pending}
                fallback={
                  <Show when={props.actions?.revert}>
                    <Menu.Separator />
                    <Menu.Item disabled={actionView().disabled.revert} onSelect={() => request("revert")}>
                      <Icon name="reset" />
                      {props.latest ? i18n.t("ui.message.undoMessage") : i18n.t("ui.message.revertMessage")}
                    </Menu.Item>
                  </Show>
                }
              >
                <Menu.Separator />
                <Menu.Item
                  data-variant="critical"
                  disabled={actionView().disabled.remove}
                  onSelect={() => request("remove")}
                >
                  <Icon name="trash" />
                  {i18n.t("ui.message.deletePending")}
                </Menu.Item>
              </Show>
            </Menu.Content>
          </Menu.Portal>
        </Menu>
      </span>
    </Show>
  )

  const secrets = createMemo(() => Option.getOrUndefined(decodeAttachedSecrets(props.message.metadata))?.secrets ?? [])

  const renderAttachments = () => (
    <Show when={attachments().length > 0 || references().length > 0 || secrets().length > 0}>
      <div data-slot="user-message-attachments">
        <For each={secrets()}>
          {(secret) => (
            <AttachmentCard title={secret.name}>
              <Icon name="lock" />
              <span data-slot="attachment-card-label">
                {secret.scope === "project" ? i18n.t("ui.secret.card.project") : i18n.t("ui.secret.card.global")}
              </span>
            </AttachmentCard>
          )}
        </For>
        <For each={references()}>
          {(file) => (
            <AttachmentCard title={file.name} hover={file.path}>
              {typeLabel(file.name, file.mime, i18n.t("ui.common.file"))}
            </AttachmentCard>
          )}
        </For>
        <Index each={attachments()}>
          {(file) => {
            const mediaTarget = createMemo(() =>
              resolveAttachmentMediaTarget(file(), { peekMedia: data.peekMedia, hasReader: !!data.readMedia }),
            )

            const media = createAttachmentMedia(mediaTarget)
            const name = () => file().name ?? i18n.t("ui.message.attachment.alt")
            const image = () => file().mime.startsWith("image/")

            const width = () => {
              const current = file()

              return "width" in current ? current.width : undefined
            }

            const height = () => {
              const current = file()

              return "height" in current ? current.height : undefined
            }

            return (
              <Show
                when={!image()}
                fallback={
                  <div
                    data-slot="user-message-attachment"
                    data-type="image"
                    data-clickable={media.view().clickable ? "true" : undefined}
                    data-placeholder={media.view().placeholder ? "true" : undefined}
                    data-width={width()}
                    data-height={height()}
                    onClick={(event) => {
                      const src = media.view().src
                      const origin = event.currentTarget

                      if (src) return dialog.show(() => <ImagePreview src={src} alt={name()} origin={origin} />)

                      if (media.view().canRetry) media.retry()
                    }}
                  >
                    <Switch>
                      <Match when={media.view().src}>
                        {(src) => (
                          <img
                            data-slot="user-message-attachment-image"
                            src={src()}
                            width={width()}
                            height={height()}
                            alt={name()}
                          />
                        )}
                      </Match>
                      <Match when={media.view().status === "failed"}>
                        <div
                          data-slot="user-message-attachment-icon"
                          role="img"
                          aria-label={i18n.t("ui.fileMedia.state.error", {
                            kind: i18n.t("ui.fileMedia.kind.image"),
                          })}
                        >
                          <Icon name="outline-photo" size="small" />
                        </div>
                      </Match>
                    </Switch>
                  </div>
                }
              >
                <AttachmentCard
                  title={getFilename(name())}
                  hover={name()}
                  clickable={!!props.actions?.openAttachment}
                  onClick={() => props.actions?.openAttachment?.(file())}
                >
                  {typeLabel(name(), file().mime, i18n.t("ui.common.file"))}
                </AttachmentCard>
              </Show>
            )
          }}
        </Index>
      </div>
    </Show>
  )

  // Inline quotes follow the text inside the fold, so Collapse long messages folds the whole bubble.
  const renderBody = () => (
    <>
      <Show when={props.text}>
        <CurrentHighlightedText text={props.text} files={inlineFiles()} agents={agents()} references={references()} />
      </Show>
      <Show when={comments().length > 0}>
        <UserMessageQuotes comments={comments()} />
      </Show>
    </>
  )

  return (
    <div
      ref={root}
      data-component="user-message"
      data-pending={waiting() ? "true" : undefined}
      data-run-folded={folded() ? "" : undefined}
      data-run-above={meetsAbove() ? "" : undefined}
      data-run-hovered={props.runHovered ? "" : undefined}
      data-show-timestamp={showTimestamp() ? "" : undefined}
      data-run-meta-hidden={restingPose.meta === 0 ? "" : undefined}
      style={{
        "--user-run-meta": `${restingPose.meta}`,
        "--user-run-top": `${restingPose.top}`,
        "--user-run-bottom": `${restingPose.bottom}`,
      }}
      data-timeline-part-id={props.text ? `${props.message.id}:text:0` : undefined}
    >
      {renderAttachments()}
      <Show when={bubble()}>
        <div data-slot="user-message-body" data-voice={props.voice ? "true" : undefined}>
          <Show when={props.voice}>
            <div data-slot="user-message-voice" role="img" aria-label={i18n.t("ui.message.voice")}>
              <Tooltip appearance="compact" value={i18n.t("ui.message.voice")} placement="top" gutter={4}>
                <Icon name="outline-wave-audio" size="small" />
              </Tooltip>
            </div>
          </Show>
          <div data-slot="user-message-text" dir="auto" onCopy={copySessionReferences}>
            <Show when={props.fold} fallback={renderBody()}>
              <UserMessageFold
                id={`${props.message.id}-text`}
                text={props.text}
                expanded={expanded()}
                onExpandedChange={setExpanded}
              >
                {renderBody()}
              </UserMessageFold>
            </Show>
            {renderMenu()}
          </div>
        </div>
      </Show>
      {/* Like the TUI, a pending steer of only attachments still offers its actions. */}
      <Show when={bubble() || pending() || showTimestamp()}>
        <div data-slot="user-message-copy-wrapper">
          <span data-slot="user-message-meta-wrap">
            <span data-slot="user-message-meta">
              <Show when={metaLabels().length > 0}>
                <span data-slot="user-message-meta-label">
                  <MetaItems items={metaLabels()} slot="user-message" />
                </span>
              </Show>
              <Show when={showTimestamp()}>
                <Show when={metaLabels().length > 0}>
                  <span data-slot="user-message-meta-separator" aria-hidden="true">
                    {"\u00B7"}
                  </span>
                </Show>
                <MessageTimestamp timestamp={props.message.time.created} />
              </Show>
              {/* Pending closes the line and stays in view; the agent and model before it show on hover. */}
              <UserMessageTransition active={waiting()}>
                <Show when={metaLabels().length > 0}>
                  <span data-slot="user-message-pending-separator" aria-hidden="true">
                    {"\u00B7"}
                  </span>
                </Show>
                <span data-slot="user-message-pending">{i18n.t("ui.message.pending")}</span>
              </UserMessageTransition>
            </span>
          </span>
          <Show when={!bubble() && pending()}>{renderMenu()}</Show>
        </div>
      </Show>
    </div>
  )
}

// The OpenCode iOS app's fold (UserBubbleFold): a message past 12 lines shows its first 8, so a fold always hides at
// least 5 lines and a message just past the limit never folds away a line or two.
const USER_MESSAGE_FOLD = { over: 12, show: 8 }

function UserMessageFold(props: {
  id: string
  text: string
  expanded: boolean
  onExpandedChange: (expanded: boolean) => void
  children: JSX.Element
}) {
  const i18n = useI18n()
  // Hard line breaks are a floor on the laid-out lines, so most long messages fold before the row is first measured.
  const [lines, setLines] = createSignal(props.text.trimEnd().split("\n").length)
  const long = () => lines() > USER_MESSAGE_FOLD.over
  const folded = () => long() && !props.expanded

  let content: HTMLDivElement | undefined
  let toggle: HTMLButtonElement | undefined

  // The text is laid out whole and clipped, so its own height is the measure at any width.
  const measure = () => {
    // A cached tab's timeline is detached while hidden and measures 0.
    if (!content?.isConnected || content.offsetHeight === 0) return
    const lineHeight = parseFloat(getComputedStyle(content).lineHeight) || 20
    setLines(Math.round(content.offsetHeight / lineHeight))
  }

  onMount(() => {
    // The bubble gets its wrapping width after the surrounding view mounts.
    queueMicrotask(measure)
    const observer = new ResizeObserver(measure)
    observer.observe(content!)
    onCleanup(() => observer.disconnect())
  })

  // Opening grows the row downward, so its top stays put. Closing a message whose top is scrolled above the screen
  // would leave the reader past its end, so then the toggle stays where it was pressed.
  const flip = () => {
    const opening = !props.expanded
    const scroller = toggle ? scrollParent(toggle) : undefined
    const above = !!content && !!scroller && content.getBoundingClientRect().top < viewportTop(scroller)
    const before = toggle?.getBoundingClientRect().top
    props.onExpandedChange(opening)

    if (opening || !above || before === undefined || !toggle || !scroller) return
    const moved = before - toggle.getBoundingClientRect().top

    if (moved > 1) scroller.scrollTop -= moved
  }

  return (
    <>
      <div
        id={props.id}
        data-slot="user-message-fold"
        data-folded={folded() ? "" : undefined}
        style={{ "max-height": folded() ? `${USER_MESSAGE_FOLD.show}lh` : undefined }}
      >
        <div ref={content}>{props.children}</div>
      </div>
      <Show when={long()}>
        <button
          ref={toggle}
          type="button"
          data-slot="user-message-fold-toggle"
          aria-expanded={props.expanded}
          aria-controls={props.id}
          onClick={flip}
        >
          <span>{props.expanded ? i18n.t("ui.message.showLess") : i18n.t("ui.message.readMore")}</span>
          <Icon name="chevron-down" />
        </button>
      </Show>
    </>
  )
}

function viewportTop(scroller: Element) {
  return scroller === document.scrollingElement ? 0 : scroller.getBoundingClientRect().top
}

function scrollParent(element: HTMLElement) {
  for (let node = element.parentElement; node; node = node.parentElement) {
    const overflow = getComputedStyle(node).overflowY

    if ((overflow === "auto" || overflow === "scroll") && node.scrollHeight > node.clientHeight) return node
  }

  return document.scrollingElement
}

function CurrentHighlightedText(props: {
  text: string
  files: PromptAttachment[]
  agents: PromptAgentAttachment[]
  references?: SessionUserAttachmentReference[]
}) {
  const segments = createMemo(() => {
    const references = [
      ...props.files.flatMap((file) =>
        file.mention ? [{ start: file.mention.start, end: file.mention.end, type: "file" as const }] : [],
      ),
      ...(props.references ?? []).flatMap((file) =>
        (file.mentions ?? []).map((mention) => ({ start: mention.start, end: mention.end, type: "file" as const })),
      ),
      ...props.agents.flatMap((agent) =>
        agent.mention ? [{ start: agent.mention.start, end: agent.mention.end, type: "agent" as const }] : [],
      ),
    ].sort((a, b) => a.start - b.start)

    const result: HighlightSegment[] = []

    // Plain text between references may contain URLs, which become links.
    const pushText = (text: string) =>
      result.push(
        ...linkSegments(text).map(
          (segment): HighlightSegment => ({
            text: segment.text,
            type: segment.href ? "link" : undefined,
          }),
        ),
      )

    let last = 0
    references.forEach((reference) => {
      if (reference.start < last) return

      if (reference.start > last) pushText(props.text.slice(last, reference.start))
      result.push({ text: props.text.slice(reference.start, reference.end), type: reference.type })
      last = reference.end
    })

    if (last < props.text.length) pushText(props.text.slice(last))

    return result
  })

  return (
    <For each={segments()}>
      {(segment) => (
        <Show
          when={segment.type === "link"}
          fallback={
            <span data-highlight={segment.type}>
              <Show
                when={segment.type && segment.text.startsWith("@")}
                fallback={<SessionReferenceText text={segment.text} />}
              >
                <span data-slot="user-message-mention-prefix">@</span>
                {segment.text.slice(1)}
              </Show>
            </span>
          }
        >
          <a data-slot="user-message-link" href={segment.text} target="_blank" rel="noopener noreferrer">
            {segment.text}
          </a>
        </Show>
      )}
    </For>
  )
}

type HighlightSegment = { text: string; type?: "file" | "agent" | "link" }

function copySessionReferences(event: ClipboardEvent & { currentTarget: HTMLDivElement }) {
  const selection = window.getSelection()

  if (event.defaultPrevented || !event.clipboardData || !selection || selection.isCollapsed) return
  const ranges = Array.from({ length: selection.rangeCount }, (_, index) => selection.getRangeAt(index))

  if (!ranges.every((range) => event.currentTarget.contains(range.commonAncestorContainer))) return
  const text = sessionReferenceClipboardText(event.currentTarget, ranges)

  if (text === undefined) return
  event.preventDefault()
  event.clipboardData.setData("text/plain", text)
}

function SessionReferenceText(props: { text: string }) {
  const markdown = useMarkdown()
  const root = document.createElement("span")
  createEffect(() => root.replaceChildren(sessionReferenceText(props.text, (id) => markdown?.sessionTitle?.(id))))
  onCleanup(
    setupSessionLinks(
      root,
      () => markdown?.openSession,
      () => markdown?.sessionMenu,
    ),
  )

  return root
}

/** A compaction the server admitted but has not started, drawn as the divider a started one opens with. */
export function SessionCompactionQueued() {
  const i18n = useI18n()

  return (
    <div data-component="session-compaction-message">
      <CompactionDivider label={i18n.t("ui.messagePart.compaction.queued")} />
    </div>
  )
}

function CompactionDivider(props: { label: string }) {
  return (
    <div class="py-2">
      <TimelineSeparator label={props.label} />
    </div>
  )
}

export function SessionCompactionMessage(props: { message: SessionMessageCompaction; error: string }) {
  const i18n = useI18n()
  const summary = () => (props.message.status === "failed" ? "" : props.message.summary)

  const error = () => {
    if (props.message.status !== "failed") return ""

    if (props.message.error.type === "aborted" || props.message.error.type === "compaction.interrupted") return ""

    return props.error
  }

  const compact = createMemo(
    () => new Intl.NumberFormat(i18n.locale(), { notation: "compact", maximumFractionDigits: 1 }),
  )

  // Usage of the compaction request itself; the resulting context size only shows on the next assistant step.
  const usage = () => {
    if (props.message.status === "running" || !props.message.tokens) return ""
    const tokens = props.message.tokens
    const input = tokens.input + tokens.cache.read + tokens.cache.write
    const output = tokens.output + tokens.reasoning

    if (input + output <= 0) return ""

    return i18n.t("ui.messagePart.compaction.usage", {
      input: compact().format(input),
      output: compact().format(output),
    })
  }

  const outcome = () => {
    if (props.message.status !== "failed")
      return props.message.status === "completed" && props.message.native?.messages
        ? "ui.messagePart.providerCompaction"
        : "ui.messagePart.compaction"

    if (props.message.error.type === "aborted") return "ui.messagePart.compaction.cancelled"

    if (props.message.error.type === "compaction.interrupted") return "ui.messagePart.compaction.interrupted"

    return "ui.messagePart.compaction.failed"
  }

  const label = createMemo(() => [i18n.t(outcome()), usage()].filter(Boolean).join(" · "))

  return (
    <Show
      when={props.message.reason === "manual" || props.message.status === "failed"}
      fallback={
        <QuietCompaction
          id={props.message.id}
          created={props.message.time.created}
          running={props.message.status === "running"}
          summary={summary()}
          usage={usage()}
        />
      }
    >
      <div data-component="session-compaction-message">
        <Show when={props.message.status !== "failed"}>
          <CompactionDivider label={i18n.t("ui.messagePart.compaction.started")} />
        </Show>
        <Show when={summary().trim()}>
          <div data-component="text-part" data-timeline-part-id={props.message.id}>
            <div data-slot="text-part-body">
              <PacedMarkdown
                text={summary()}
                cacheKey={props.message.id}
                streaming={props.message.status === "running"}
              />
            </div>
          </div>
        </Show>
        <Show when={props.message.status === "running"}>
          <div role="status" class="py-2">
            <BasicTool
              icon="archive"
              trigger={{ title: i18n.t("ui.messagePart.compaction.running") }}
              status="running"
              locked
              hideDetails
            />
          </div>
        </Show>
        <Show when={props.message.status !== "running"}>
          <div class="py-2">
            <TimelineSeparator label={label()} />
          </div>
        </Show>
        <Show when={error()}>
          <Card variant="error" class="error-card">
            <LinkedText text={error()} />
          </Card>
        </Show>
      </div>
    </Show>
  )
}

/**
 * An automatic compaction, drawn as one divider that reads Compacting, then Compacted. Its height never changes, and
 * clicking it opens the summary.
 */
function QuietCompaction(props: { id: string; created: number; running: boolean; summary: string; usage: string }) {
  const i18n = useI18n()
  const [open, setOpen] = createSignal(false)
  // A new one waits out the grace before showing Compacting; one that ends inside it, as a precomputed summary does,
  // only fades in as Compacted. One already running or finished when the history loads shows without an entrance.
  const initial = createCompactionEntranceState({ ageMs: Date.now() - props.created, running: props.running })
  const [entrance, setEntrance] = createSignal(initial.state)
  const enter = createMemo(() => selectCompactionEnter(entrance()))
  let graceTimer: ReturnType<typeof setTimeout> | undefined

  const runEntrance = (effect: CompactionEntranceEffect) => {
    clearTimeout(graceTimer)
    graceTimer = undefined

    if (effect.type === "schedule-grace")
      graceTimer = setTimeout(() => dispatchEntrance(GRACE_ELAPSED_EVENT), effect.delayMs)
  }

  const dispatchEntrance = (event: CompactionEntranceEvent) => {
    const result = transitionCompactionEntrance(untrack(entrance), event)
    setEntrance(result.state)
    result.effects.forEach(runEntrance)
  }

  initial.effects.forEach(runEntrance)
  createEffect(() => dispatchEntrance({ type: "running.changed", running: props.running }))
  onCleanup(() => dispatchEntrance(DISPOSED_COMPACTION_ENTRANCE_EVENT))

  const expandable = () => !props.running && !!props.summary.trim()

  const label = createMemo(() =>
    splitEnding(i18n.t("ui.messagePart.compaction.running"), i18n.t("ui.messagePart.compaction.done")),
  )

  return (
    <div data-component="session-compaction-message" data-quiet="" data-enter={enter()}>
      <div class="py-2">
        <button
          type="button"
          data-slot="session-compaction-divider"
          data-state={props.running ? "running" : "done"}
          class="flex h-8 w-full items-center gap-3 text-v2-text-text-faint"
          disabled={!expandable()}
          aria-busy={props.running}
          aria-expanded={expandable() ? open() : undefined}
          aria-controls={expandable() && open() ? `${props.id}-summary` : undefined}
          aria-label={props.running ? label().running : label().done}
          onClick={() => setOpen((value) => !value)}
        >
          <span data-slot="session-compaction-line" data-side="start" class="h-px min-w-0 flex-1">
            <span data-slot="session-compaction-light" />
          </span>
          <span
            data-slot="session-compaction-label"
            class="relative flex shrink-0 whitespace-pre text-[13px] font-[440] leading-text-compact tracking-[-0.04px]"
          >
            <span>{label().stem}</span>
            <span data-slot="session-compaction-ending" class="grid justify-items-start">
              <span data-slot="session-compaction-running">{label().ending.running}</span>
              <span data-slot="session-compaction-done">{label().ending.done}</span>
            </span>
            <span data-slot="session-compaction-glint" aria-hidden="true">
              <span data-slot="session-compaction-glint-stem">{label().stem}</span>
              <span data-slot="session-compaction-glint-ending">{label().ending.running}</span>
            </span>
          </span>
          <span data-slot="session-compaction-line" data-side="end" class="h-px min-w-0 flex-1">
            <span data-slot="session-compaction-light" />
          </span>
        </button>
      </div>
      <Show when={expandable() && open()}>
        <div id={`${props.id}-summary`} data-slot="session-compaction-summary">
          <div data-component="text-part" data-timeline-part-id={props.id}>
            <div data-slot="text-part-body">
              <PacedMarkdown text={props.summary} cacheKey={props.id} streaming={false} />
            </div>
          </div>
          <Show when={props.usage}>
            <div class="mt-2 text-[13px] leading-text-compact text-v2-text-text-faint tabular-nums">{props.usage}</div>
          </Show>
        </div>
      </Show>
    </div>
  )
}

/**
 * Splits Compacting and Compacted at their shared stem, so only the ending changes when the compaction ends. It splits
 * between whole characters as they are read, so a vowel sign stays with its consonant.
 */
function splitEnding(running: string, done: string) {
  const graphemes = new Intl.Segmenter(undefined, { granularity: "grapheme" })
  const chars = Array.from(graphemes.segment(running), (part) => part.segment)
  const others = Array.from(graphemes.segment(done), (part) => part.segment)
  const at = chars.findIndex((char, index) => char !== others[index])
  const stem = chars.slice(0, at === -1 ? chars.length : at).join("")

  return { running, done, stem, ending: { running: running.slice(stem.length), done: done.slice(stem.length) } }
}

export function AssistantTextContent(props: {
  id: string
  text: string
  message: SessionMessageAssistant
  showCopy: boolean
  keepCopyVisible?: boolean
  showTimestamp?: boolean
  turnDurationMs?: number | null
  turnTokensPerSecond?: number
  /** The finished turn's web searches and fetches, shown as a chip in its footer. */
  sources?: TurnSources
  onOpenSources?: () => void
  /** The media files the finished turn named, shown as a gallery above its footer. */
  media?: TurnMediaFiles
}) {
  const data = useData()
  const i18n = useI18n()
  const sourcesHost = useSources()
  const numfmt = createMemo(() => new Intl.NumberFormat(i18n.locale()))
  // A footer that arrives after the reply rendered belongs to a turn that just finished, so its chip fades in.
  let rendered = false
  onMount(() => (rendered = true))
  const sources = () => (props.showCopy && sourcesHost?.enabled ? props.sources : undefined)

  const interrupted = () => isInterruptedError(props.message.error)

  const labels = createMemo<MetaItem[]>(() => {
    const agent = agentLabel(props.message.agent, data.agents)

    return [...(agent ? [{ label: agent }] : []), ...modelItems(data, props.message.model)]
  })

  const duration = createMemo(() => {
    const completed = props.message.time.completed

    const ms =
      props.turnDurationMs === null
        ? -1
        : props.turnDurationMs !== undefined
          ? props.turnDurationMs
          : completed !== undefined
            ? completed - props.message.time.created
            : -1

    if (!(ms >= 0)) return ""
    const total = Math.round(ms / 1000)

    if (total < 60) return i18n.t("ui.message.duration.seconds", { count: numfmt().format(total) })

    return i18n.t("ui.message.duration.minutesSeconds", {
      minutes: numfmt().format(Math.floor(total / 60)),
      seconds: numfmt().format(total % 60),
    })
  })

  // Mobile omits the per-response agent and model; see CurrentUserMessageDisplay.
  const mobile = createMediaQuery("(max-width: 767px)")

  const sentAt = createMemo(() => {
    const at = props.message.time.completed ?? props.message.time.created

    return Number.isFinite(at) ? at : undefined
  })

  const meta = createMemo<MetaItem[]>(() => {
    const dur = props.showCopy || sources() ? duration() : ""
    const at = dur ? sentAt() : undefined

    return [
      ...(mobile() ? [] : labels()),
      ...(dur
        ? [
            {
              label: dur,
              tooltip: at !== undefined ? () => <SentTimeTooltip timestamp={at} /> : undefined,
            },
          ]
        : []),
      ...(interrupted() ? [{ label: i18n.t("ui.message.interrupted") }] : []),
    ]
  })

  const speed = createMemo(() => {
    if (props.turnTokensPerSecond === undefined) return undefined

    return i18n.t("ui.message.tokensPerSecond", {
      value: new Intl.NumberFormat(i18n.locale(), {
        minimumFractionDigits: 1,
        maximumFractionDigits: 1,
      }).format(props.turnTokensPerSecond),
    })
  })

  const copy = createCopyFeedback()

  return (
    <Show when={props.text}>
      <div data-component="text-part" data-timeline-part-id={props.id}>
        <div data-slot="text-part-body">
          <PacedMarkdown
            text={props.text}
            cacheKey={props.id}
            streaming={props.message.time.completed === undefined}
            media
          />
        </div>
        <Show when={props.showCopy && props.media?.paths.length ? props.media : undefined}>
          {(media) => <TurnMediaGallery media={media()} />}
        </Show>
        <Show when={sources()} fallback={<Show when={props.showCopy || props.showTimestamp}>{copyFooter()}</Show>}>
          {(value) => (
            <div data-slot="text-part-footer">
              <SourcesChip
                sources={value()}
                icons={sourcesHost?.icons ?? "letters"}
                appear={rendered}
                onOpen={() => props.onOpenSources?.()}
              />
              {copyFooter()}
            </div>
          )}
        </Show>
      </div>
    </Show>
  )

  function copyFooter() {
    return (
      <div
        data-slot="text-part-copy-wrapper"
        data-keep-copy-visible={props.keepCopyVisible ? "" : undefined}
        data-show-timestamp={props.showTimestamp ? "" : undefined}
      >
        <Show when={props.showCopy || sources()}>
          <MessageActionButton
            copied={copy.copied()}
            size="small"
            label={copy.copied() ? i18n.t("ui.message.copied") : i18n.t("ui.message.copyResponse")}
            onMouseDown={(event) => event.preventDefault()}
            onClick={() => copy.copy(props.text)}
            aria-label={copy.copied() ? i18n.t("ui.message.copied") : i18n.t("ui.message.copyResponse")}
          />
        </Show>
        <Show when={meta().length > 0 || props.showTimestamp}>
          <span data-slot="text-part-meta">
            <MetaItems items={meta()} slot="text-part" />
            <Show when={meta().length > 0 && speed()}>
              {(label) => (
                <span data-slot="text-part-meta-speed">
                  <span aria-hidden="true">{"\u00B7"}</span>
                  <span dir="auto">{label()}</span>
                </span>
              )}
            </Show>
            <Show when={props.showTimestamp}>
              <Show when={meta().length > 0}>
                <span data-slot="text-part-meta-separator" aria-hidden="true">
                  {"\u00B7"}
                </span>
              </Show>
              <MessageTimestamp timestamp={props.message.time.created} />
            </Show>
          </span>
        </Show>
      </div>
    )
  }
}

export function AssistantReasoningContent(props: {
  id: string
  content: SessionMessageAssistantReasoning
  /** Finished thoughts that follow this one with nothing between, shown and timed with it. */
  more?: { id: string; content: SessionMessageAssistantReasoning }[]
  streaming: boolean
  defaultOpen?: boolean
  open?: boolean
  onOpenChange?: (open: boolean) => void
  onContentRendered?: () => void
}) {
  const i18n = useI18n()
  const heading = createMemo(() => (props.streaming ? reasoningHeading(props.content.text) : ""))

  const parts = createMemo(() => [{ id: props.id, content: props.content }, ...(props.more ?? [])])

  const duration = createMemo(() => {
    const times = parts().flatMap((part) => {
      const time = part.content.time

      return time?.completed === undefined ? [] : [Math.max(0, time.completed - time.created)]
    })

    if (times.length < parts().length) return undefined
    const total = Math.round(times.reduce((sum, time) => sum + time, 0) / 1000)
    const numfmt = new Intl.NumberFormat(i18n.locale())

    if (total < 60) return i18n.t("ui.message.duration.seconds", { count: numfmt.format(total) })

    return i18n.t("ui.message.duration.minutesSeconds", {
      minutes: numfmt.format(Math.floor(total / 60)),
      seconds: numfmt.format(total % 60),
    })
  })

  return (
    <div
      data-component="reasoning-part"
      data-timeline-part-id={props.more?.length ? undefined : props.id}
      data-timeline-part-ids={
        props.more?.length
          ? parts()
              .map((part) => part.id)
              .join(",")
          : undefined
      }
    >
      <BasicTool
        icon="mcp"
        status={props.streaming ? "running" : "completed"}
        compact
        hasContent
        allowOpenWhilePending
        hideDetails={parts().every((part) => !part.content.text.trim())}
        open={props.open}
        defaultOpen={props.defaultOpen}
        onOpenChange={(value) => {
          props.onOpenChange?.(value)
          props.onContentRendered?.()
        }}
        trigger={(open) => (
          <div data-slot="basic-tool-tool-info-structured">
            <div data-slot="basic-tool-tool-info-main">
              <span data-slot="basic-tool-tool-title">
                <TextShimmer
                  text={i18n.t(props.streaming ? "ui.sessionTurn.status.thinking" : "ui.message.thought")}
                  active={props.streaming}
                />
              </span>
              <Show
                when={props.streaming && !open()}
                fallback={
                  <Show when={!props.streaming && duration()}>
                    {(value) => <span data-slot="basic-tool-tool-subtitle">{value()}</span>}
                  </Show>
                }
              >
                <span data-slot="basic-tool-tool-subtitle">
                  <TextReveal text={heading()} />
                </span>
              </Show>
            </div>
          </div>
        )}
      >
        <Show
          when={props.more?.length}
          fallback={<PacedMarkdown text={props.content.text} cacheKey={props.id} streaming={props.streaming} />}
        >
          <div data-slot="reasoning-part-run">
            <Index each={parts()}>
              {(part) => (
                <Show when={part().content.text.trim()}>
                  <div data-timeline-part-id={part().id}>
                    <PacedMarkdown text={part().content.text} cacheKey={part().id} streaming={false} />
                  </div>
                </Show>
              )}
            </Index>
          </div>
        </Show>
      </BasicTool>
    </div>
  )
}
