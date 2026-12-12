import {
  createEffect,
  createMemo,
  createResource,
  createSelector,
  createSignal,
  createUniqueId,
  For,
  onCleanup,
  onMount,
  Show,
  Suspense,
  lazy,
  type JSX,
} from "solid-js"
import { createStore } from "solid-js/store"
import { Portal } from "solid-js/web"
import { createResizeObserver } from "@solid-primitives/resize-observer"
import { createMediaQuery } from "@solid-primitives/media"
import { Key } from "@solid-primitives/keyed"
import { FileIcon } from "@opencode/ui/file-icon"
import { Icon } from "@opencode/ui/icon"
import { IconButton } from "@opencode/ui/icon-button"
import { Loader } from "@opencode/ui/loader"
import { ProviderModelIcon } from "@/providers/models/provider-group"
import { usePlatform } from "@/runtime/platform/platform"
import { useI18n } from "@opencode/ui/context/i18n"
import { Button } from "@opencode/ui/button"
import { Keybind } from "@opencode/ui/keybind"
import { Menu } from "@opencode/ui/menu"
import { MenuScroll } from "@opencode/ui/menu-scroll"
import { Tooltip } from "@opencode/ui/tooltip"
import { AttachmentCard } from "@opencode/session-ui/attachment-card"
import { useMarkdown } from "@opencode/session-ui/context/markdown"
import { ProgressCircle } from "@opencode/ui/progress-circle"
import type { Upload } from "../attachments/uploads"
import { CommentCard, commentCardTarget, quoteTooltip } from "@opencode/session-ui/comment-card"
import { typeLabel } from "@opencode/session-ui/message-file"
import { getFilename } from "@opencode/util/path"
import { Skill } from "@opencode/schema/skill"
import type {
  ComposerAgentPart,
  ComposerAttachment,
  ComposerAttachmentMentionPart,
  ComposerComment,
  ComposerFilePart,
  ComposerOption,
  ComposerPrompt,
  ComposerSkillPart,
  ComposerSuggestion,
} from "../types"
import type { ComposerEditorModel, ComposerSelectControl } from "./interaction"
import { formatAttachmentSize, isAttachment, promptLength } from "../prompt-parts"
import {
  activeSuggestionOptionID,
  editorMatchesPrompt,
  getCursorPosition,
  isEditorDomBlank,
  isPromptInlineBlank,
  suggestionOptionID,
} from "./dom"
import {
  INITIAL_EDITOR_SYNC_STATE,
  INPUT_PARSED,
  INPUT_PARSED_BLANK,
  storeChanged,
  transitionEditorSync,
} from "./machine"
import { composerHistoryPreviewHeight, composerPopoverActiveID, isComposerPopoverOpen } from "../suggestions/machine"
import { QuoteCommentEditor } from "./quote-comment"
import { attachmentMentionExperiment } from "./attachment-mention-experiment"
import { selectQuoteCommentView, type QuoteCommentController } from "../quote-comment-machine"
import "../attachments/attachments.css"
import "./editor.css"
import "@/shell/palette-menu.css"

const MobilePanelDrawer = lazy(async () => {
  const { MobilePanelDrawer } = await import("@/shell/mobile-panel-drawer")

  return { default: MobilePanelDrawer }
})

type ComposerMode = "normal" | "shell"

const COMPOSER_SUGGESTION_MAX_HEIGHT = 320

const COMPOSER_SUGGESTION_ROW_HEIGHT = 28

const COMPOSER_SUGGESTION_ROW_PEEK = 18

const COMPOSER_SUGGESTION_TOP_PADDING = 6

const COMPOSER_SUGGESTION_SEARCH_HEIGHT = 28

const COMPOSER_SUGGESTION_CONTEXT_RESERVE = 80

export type ComposerSecretItem = {
  readonly name: string
  readonly scope: "global" | "project"
  readonly projectID?: string
}

export type ComposerEditorProps = {
  controller: ComposerEditorModel
  disabled?: boolean
  readOnly?: boolean
  borderUnderlay?: boolean
  class?: string
  modelControl?: JSX.Element
  modelControlsVisible?: boolean
  /** The model control sets the variant and speed itself, so their own selects stay out of the composer. */
  modelControlTunes?: boolean
  attachKeybind?: string[]
  attachShortcut?: string
  alternateKeybind?: string[]
  queueFirstKeybind?: string[]
  queueFirstLabel?: string
  exitShellKeybind?: string[]
  suggestionBoundary?: () => HTMLElement | undefined
  secrets?: readonly ComposerSecretItem[]
  secretEditor?: JSX.Element
  secretLabel?: string
  onAddSecret?: () => void
  onSecretClick?: (secret: ComposerSecretItem) => void
  onSecretRemove?: (name: string) => void
}

export function ComposerEditor(props: ComposerEditorProps) {
  const i18n = useI18n()
  const markdown = useMarkdown()
  const platform = usePlatform()
  const state = props.controller.state
  const view = props.controller.view
  const suggestionsID = createUniqueId()

  // Command and mention suggestions keep focus in the editor, which points at the active row; history has its own input.
  const suggestionsOpen = () =>
    !view.draftOnly && isComposerPopoverOpen(state) && state.popover.type !== "history" && !search()

  let root: HTMLDivElement | undefined
  let composer: HTMLFormElement | undefined
  let content: HTMLDivElement | undefined
  let editor: HTMLDivElement | undefined
  let viewport: HTMLDivElement | undefined
  let controlsViewport!: HTMLDivElement
  let controlsContent!: HTMLDivElement
  const [overflow, setOverflow] = createStore({ start: false, end: false })
  // A history preview holds the composer at the height it had when the list opened.
  const historyHeight = createMemo(() => composerHistoryPreviewHeight(state))
  // Phones and tablets in the web app, whatever their width. Electron desktop never uses the touch dock: on Windows,
  // Chromium reports (hover: none) and (pointer: coarse) over remote desktop and on touch-capable 2-in-1s or pen
  // displays even when a physical keyboard and mouse are connected.
  const touch = platform.platform === "desktop" ? () => false : createMediaQuery("(hover: none) and (pointer: coarse)")
  // The shell's slot at the bottom of the screen; without one (a page), the touch bar stays under the composer.
  const [dock, setDock] = createSignal<HTMLElement>()
  // The touch bar shows while the user is composing and hides when focus leaves the composer, so reading a reply with
  // the keyboard down gets the screen back. Stop stays reachable either way, since the bar is the only place a touch
  // device can stop a run.
  const touchBar = () => touch() && (props.controller.composing() || view.submit.stopping())

  onMount(() => {
    const leave = (event: FocusEvent) => {
      const target = event.relatedTarget

      if (target instanceof Node && (root?.contains(target) || dock()?.contains(target))) return
      props.controller.setComposing(false)
    }

    document.addEventListener("focusout", leave)
    onCleanup(() => document.removeEventListener("focusout", leave))
  })

  onMount(() => setDock(document.querySelector<HTMLElement>('[data-slot="composer-touch-bar-mount"]') ?? undefined))

  createEffect(() => {
    const preview = historyHeight() !== undefined

    if (preview) props.controller.parts()

    // Show the beginning of each prompt; attachments remain accessible above it in the same viewport.
    const frame = requestAnimationFrame(() => {
      if (preview && content && editor)
        content.scrollTop += editor.getBoundingClientRect().top - content.getBoundingClientRect().top

      updateScroll()
    })

    onCleanup(() => cancelAnimationFrame(frame))
  })

  const updateOverflow = () => {
    const offset = Math.abs(controlsViewport.scrollLeft)
    setOverflow({
      start: offset > 1,
      end: controlsViewport.scrollWidth - controlsViewport.clientWidth - offset > 1,
    })
  }

  // The bottom fade shrinks with the remaining scroll so the last line ends clear of it.
  const [fadeBottom, setFadeBottom] = createSignal(0)

  const updateScroll = () => {
    const scroller = historyHeight() !== undefined ? content : viewport

    if (!scroller) return
    setFadeBottom(Math.min(16, Math.max(0, scroller.scrollHeight - scroller.clientHeight - scroller.scrollTop)))
  }

  onMount(() => {
    const observer = new ResizeObserver(updateOverflow)
    observer.observe(controlsViewport)
    observer.observe(controlsContent)
    updateOverflow()
    // Typing and width changes both resize the editor, so it is the only element that needs watching.
    const scrollObserver = new ResizeObserver(updateScroll)

    if (editor) scrollObserver.observe(editor)
    onCleanup(() => {
      observer.disconnect()
      scrollObserver.disconnect()
    })
  })
  let sync = INITIAL_EDITOR_SYNC_STATE
  let firstFocus = true
  // A press puts the caret where it lands, and focus follows in the same task.
  let pressed = false
  let pressTimer: ReturnType<typeof setTimeout> | undefined

  onCleanup(() => clearTimeout(pressTimer))

  const updateCursor = () => {
    const cursor = editor && getCursorPosition(editor)

    if (cursor !== undefined) props.controller.onCursor(cursor)
  }

  const mode = createMemo(() => props.controller.mode())

  const activeAttachmentID = createMemo(() => {
    if (state.popover.type !== "context") return undefined
    const id = composerPopoverActiveID(state)

    if (!id?.startsWith("attachment:")) return undefined

    return id.slice("attachment:".length)
  })

  const buttons = createMemo(() => ({
    opacity: mode() === "normal" ? 1 : 0,
    "pointer-events": mode() === "normal" ? ("auto" as const) : ("none" as const),
    transition: "opacity 200ms ease",
  }))

  createEffect(() => {
    const parts = props.controller.parts()

    if (!editor) return
    // The DOM already shows the user's own input and any update that leaves the text alone (an attachment), so
    // neither rewrites it, which would move the caret and drop native undo. Each check reads every part, so an
    // in-place store update runs this again.
    const matches = editorMatchesPrompt(editor, parts)
    const blank = !matches && isPromptInlineBlank(parts) && isEditorDomBlank(editor)
    const step = transitionEditorSync(sync, storeChanged(matches, blank))
    sync = step.state

    if (step.render) renderComposerEditor(editor, parts)
  })

  // Image previews for attachment mentions, by attachment id, loaded the first time one is mentioned.
  const [thumbnails, setThumbnails] = createStore<Record<string, string | undefined>>({})
  const requestedThumbnails = new Set<string>()

  // Runs after the sync above, so it decorates the pills the editor shows now, re-rendered or not.
  createEffect(() => {
    const parts = props.controller.parts()

    if (!editor || !parts.some((part) => part.type === "attachment")) return

    for (const part of parts) {
      if (!isAttachment(part) || !part.mime.startsWith("image/") || requestedThumbnails.has(part.id)) continue

      if (!parts.some((item) => item.type === "attachment" && item.attachmentID === part.id)) continue

      requestedThumbnails.add(part.id)
      void props.controller
        .previewAttachment(part)
        .catch(() => undefined)
        .then((url) => (url ? setThumbnails(part.id, url) : requestedThumbnails.delete(part.id)))
    }

    decorateAttachmentMentions(editor, parts, thumbnails, (bytes) => formatAttachmentSize(bytes, i18n.locale()))
  })

  // Kept out of JSX: an inline ternary prop compiles to a memo created on every read, and the popover reads
  // search from a ResizeObserver callback, where that memo has no owner and is never disposed.
  const search = () => {
    if (state.popover.type !== "history" && state.popover.type !== "command-menu") return

    return {
      value: state.popover.query,
      label: i18n.t(state.popover.type === "history" ? "ui.promptInput.history" : "ui.promptInput.commands"),
      placeholder: state.popover.type === "history" ? i18n.t("ui.promptInput.history.search") : "/",
      onValueChange: props.controller.setQuery,
      onKeyDown: props.controller.onKeyDown,
    }
  }

  return (
    <div
      ref={root}
      class={`relative size-full flex flex-col gap-0 ${props.class ?? ""}`}
      onKeyDown={() => props.controller.setComposing(true)}
    >
      <input
        ref={props.controller.setFileInput}
        type="file"
        multiple
        class="hidden"
        onChange={(event) => {
          const list = event.currentTarget.files

          if (list) props.controller.addAttachments(Array.from(list))
          event.currentTarget.value = ""
        }}
      />
      <Show when={!view.draftOnly && isComposerPopoverOpen(state)}>
        <ComposerEditorPopover
          id={suggestionsID}
          emptyLabel={i18n.t("ui.promptInput.noMatchingItems")}
          label={i18n.t(state.popover.type === "context" ? "ui.promptInput.context" : "ui.promptInput.commands")}
          items={props.controller.suggestions()}
          boundary={props.suggestionBoundary}
          activeID={composerPopoverActiveID(state)}
          search={search()}
          history={state.popover.type === "history" ? mode() : undefined}
          // Clicking into the draft keeps the previewed entry to edit; anywhere else cancels back to the draft.
          onClose={(target) =>
            props.controller.dispatch({ type: editor?.contains(target) ? "popover.close" : "popover.dismiss" })
          }
          preview={props.controller.previewAttachment}
          onActiveChange={(item) => props.controller.dispatch({ type: "popover.active", id: item.id })}
          onSelect={(item) => props.controller.dispatch({ type: "popover.select", item })}
        />
      </Show>
      <form
        ref={composer}
        data-component="composer"
        data-dock-border-underlay={props.borderUnderlay ? "true" : undefined}
        class="group/composer relative w-full overflow-clip rounded-xl bg-v2-background-bg-base"
        style={{ height: historyHeight() === undefined ? undefined : `${historyHeight()}px` }}
        classList={{
          "shadow-[var(--v2-elevation-raised)]": !props.borderUnderlay,
          "flex flex-col": historyHeight() !== undefined,
        }}
        onSubmit={(event) => {
          event.preventDefault()

          if (!props.disabled) props.controller.submit()
        }}
        onDragEnter={props.controller.onDragEnter}
        onDragOver={props.controller.onDragOver}
        onDrop={props.controller.onDrop}
      >
        <div
          ref={content}
          data-slot="composer-content"
          data-history-preview={historyHeight() !== undefined ? "" : undefined}
          class="min-h-0"
          classList={{ "flex-1 overflow-y-auto no-scrollbar": historyHeight() !== undefined }}
          style={{ "--composer-fade-bottom": `${fadeBottom()}px` }}
          onScroll={updateScroll}
        >
          <Show when={mode() === "normal"}>
            <Show when={props.secretEditor}>
              <div class="px-2 pt-2">{props.secretEditor}</div>
            </Show>
            <ComposerAttachments
              attachments={props.controller.attachments()}
              uploads={props.controller.uploads()}
              comments={props.controller.comments()}
              files={props.controller.files()}
              activeAttachmentID={activeAttachmentID()}
              secrets={props.secrets}
              activeCommentID={state.activeContextID}
              removeLabel={i18n.t("ui.promptInput.removeAttachment")}
              onAttachmentClick={props.controller.openAttachment}
              onAttachmentMention={props.controller.mentionAttachment}
              preview={props.controller.previewAttachment}
              onAttachmentRemove={(attachment) => props.controller.removeAttachment(attachment.id)}
              onUploadCancel={(upload) => props.controller.cancelUpload(upload.id)}
              onCommentClick={(comment) => props.controller.toggleContext(comment.key)}
              onCommentRemove={(comment) => props.controller.removeContext(comment.key)}
              onFileRemove={(file) => props.controller.removeContext(file.key)}
              onSecretClick={props.onSecretClick}
              onSecretRemove={props.onSecretRemove}
              quoteComment={props.controller.quoteComment}
              onQuoteFocus={props.controller.focusQuotePrompt}
              onQuoteComment={(quote, comment) => props.controller.commentQuote(quote.key, comment)}
              quoteSubmit={view.submit.quote}
              searchPaths={props.controller.searchPaths}
            />
          </Show>

          <div
            data-component="composer-scroll"
            data-scrollable
            class="relative overflow-y-auto"
            classList={{ "max-h-[180px]": historyHeight() === undefined }}
            onScroll={updateScroll}
            ref={viewport}
          >
            <div
              ref={(element) => {
                editor = element
                props.controller.setEditor(element)
              }}
              data-component="composer-editor"
              role="textbox"
              aria-multiline="true"
              aria-label={i18n.t("ui.promptInput.label")}
              aria-controls={state.popover.type === "history" || suggestionsOpen() ? suggestionsID : undefined}
              aria-autocomplete={suggestionsOpen() ? "list" : undefined}
              aria-activedescendant={
                suggestionsOpen()
                  ? activeSuggestionOptionID(
                      suggestionsID,
                      props.controller.suggestions(),
                      composerPopoverActiveID(state),
                    )
                  : undefined
              }
              dir={mode() === "normal" ? "auto" : "ltr"}
              contenteditable={!props.disabled && !props.readOnly}
              autocapitalize={mode() === "normal" ? "sentences" : "off"}
              autocorrect={mode() === "normal" ? "on" : "off"}
              enterkeyhint={touch() ? "enter" : undefined}
              spellcheck={mode() === "normal"}
              // @ts-expect-error
              autocomplete="off"
              class="relative z-10 block w-full whitespace-pre-wrap bg-transparent ps-4 pe-[var(--composer-scroll-end)] pt-4 pb-2 text-[13px] font-[440] leading-5 text-v2-text-text-base focus:outline-none [&_[data-mention=file]]:text-syntax-property [&_[data-mention=attachment]]:text-syntax-property [&_[data-mention=agent]]:text-syntax-type [&_[data-mention=reference]]:text-v2-text-text-muted"
              classList={{ "font-mono! tracking-[-0.04px]": mode() === "shell", "opacity-50": props.disabled }}
              data-attachment-sizes={attachmentMentionExperiment.size ? "" : undefined}
              data-attachment-replace-at={attachmentMentionExperiment.replaceAt ? "" : undefined}
              style={{
                "unicode-bidi": mode() === "normal" ? "plaintext" : undefined,
                "text-align": "start",
                "--attachment-thumbnail-size": `${attachmentMentionExperiment.thumbnail}px`,
              }}
              onContextMenu={(event) => {
                const target = event.target instanceof Element ? event.target : undefined
                const mention = target?.closest<HTMLElement>('[data-mention="session"]')
                const part = mention ? mentionParts.get(mention) : undefined
                const menu = markdown?.sessionMenu

                if (part?.type !== "session" || !menu) return
                event.preventDefault()
                menu({ sessionID: part.id, x: event.clientX, y: event.clientY })
              }}
              onInput={(event) => {
                const prompt = parseComposerEditor(event.currentTarget)
                const cursor = getCursorPosition(event.currentTarget) ?? promptLength(prompt)
                const parts = props.controller.parts()
                sync = transitionEditorSync(
                  sync,
                  event.currentTarget.firstChild && isPromptInlineBlank(prompt) ? INPUT_PARSED_BLANK : INPUT_PARSED,
                ).state
                // Every keystroke runs this, so a plain text draft skips the copies a mixed one needs.
                props.controller.onInput(
                  prompt.length === 1 ? prompt[0]!.content : prompt.map((part) => part.content).join(""),
                  parts.some(isAttachment) ? [...prompt, ...parts.filter(isAttachment)] : prompt,
                  cursor,
                )
              }}
              onKeyDown={(event) => {
                // A touch keyboard's Return only ever adds a line, even over suggestions; the touch bar sends. iOS
                // also reports Shift on Return whenever autocapitalization arms it, which used to flip Return
                // between sending and a newline. Only a hardware keyboard (an iPad's) has Cmd or Ctrl, and
                // Cmd+Return sends there.
                if (touch() && event.key === "Enter" && !event.metaKey && !event.ctrlKey) return

                // Capture the opening footprint before the controller applies its first history preview.
                const height =
                  !isComposerPopoverOpen(state) && event.shiftKey && event.key === "ArrowUp"
                    ? composer?.getBoundingClientRect().height
                    : undefined

                if (!view.draftOnly && props.controller.onKeyDown(event, height)) return

                const mod = event.metaKey || event.ctrlKey

                if (mod && event.key === "ArrowUp" && !event.shiftKey && !event.altKey) {
                  if (view.submit.queue?.editFirst()) event.preventDefault()

                  return
                }

                // Safari delivers the Enter that confirms an IME candidate after compositionend, so only its
                // keyCode 229 shows it belongs to the composition.
                if (event.key === "Enter" && !event.shiftKey && !event.isComposing && event.keyCode !== 229) {
                  event.preventDefault()

                  if (event.repeat) return
                  // On touch, Cmd+Return is the touch bar's primary action, since plain Return cannot send.
                  props.controller.submit(
                    !touch() && event.altKey && !mod
                      ? { first: true }
                      : mod && !touch()
                        ? { alternate: true }
                        : undefined,
                  )
                }
              }}
              // The editor holds one flat run of text, mentions and <br>s. A touch keyboard's Return arrives as a
              // paragraph, which would wrap the next line in a <div> the parser joins without a newline; replace it
              // with the line break Shift+Enter inserts. Only beforeinput is cancelled, so iOS still applies its
              // autocorrection and capitalization around the Return.
              onBeforeInput={(event) => {
                if (event.inputType !== "insertParagraph") return
                event.preventDefault()
                document.execCommand("insertLineBreak")
              }}
              onKeyUp={updateCursor}
              onPointerUp={updateCursor}
              onPaste={(event) => {
                props.controller.onPaste(event)
                // Programmatic multiline insertion does not reliably reveal the caret.
                requestAnimationFrame(() => {
                  const selection = window.getSelection()

                  if (!editor || !viewport || !selection?.isCollapsed || !selection.rangeCount) return

                  if (!editor.contains(selection.anchorNode)) return
                  const caret = selection.getRangeAt(0).getBoundingClientRect()

                  if (!caret.height) return
                  const bounds = viewport.getBoundingClientRect()

                  // Matches the viewport's 16px scroll-padding, which keeps the caret clear of the fades.
                  if (caret.bottom > bounds.bottom - 16) viewport.scrollTop += caret.bottom - bounds.bottom + 16

                  if (caret.top < bounds.top + 16) viewport.scrollTop += caret.top - bounds.top - 16
                })
              }}
              // On click rather than press: the bar raises the composer, and a tap's compatibility mouse events would land
              // on whatever moved under the finger.
              onClick={() => props.controller.setComposing(true)}
              onPointerDown={() => {
                pressed = true
                clearTimeout(pressTimer)
                pressTimer = setTimeout(() => (pressed = false))
              }}
              onFocus={() => {
                // A request dock can replace the editor. Focus on the new editor that no press caused must keep the
                // draft's caret.
                if (firstFocus && !pressed) props.controller.restoreCaret()
                firstFocus = false
                props.controller.dispatch({ type: "focus.editor" })
              }}
            />
            <Show when={!props.controller.value()}>
              <div
                dir={mode() === "normal" ? "auto" : "ltr"}
                class="pointer-events-none absolute inset-x-0 top-0 ps-4 pe-[var(--composer-scroll-end)] pt-4 text-[13px] font-[440] leading-5 text-v2-text-text-faint"
                classList={{ "font-mono! tracking-[-0.04px]": mode() === "shell" }}
                style={{ "unicode-bidi": mode() === "normal" ? "plaintext" : undefined, "text-align": "start" }}
              >
                {view.placeholder?.() ??
                  (mode() === "shell"
                    ? i18n.t("ui.promptInput.placeholder.shell")
                    : i18n.t("ui.promptInput.placeholder.normal", { slash: "/", at: "@" }))}
              </div>
            </Show>
          </div>
        </div>

        <div class="flex h-11 shrink-0 items-center px-2" classList={{ hidden: touch() && mode() === "shell" }}>
          <Show when={!touch()}>
            <div
              class="flex shrink-0 items-center"
              aria-hidden={mode() === "shell"}
              inert={mode() === "shell" ? true : undefined}
              style={buttons()}
            >
              <ComposerEditorAddMenu
                disabled={view.draftOnly || mode() === "shell"}
                title={i18n.t("ui.promptInput.add")}
                keybind={props.attachKeybind ?? ["Mod", "U"]}
                attachLabel={i18n.t("ui.promptInput.attachments")}
                attachShortcut={props.attachShortcut ?? "Mod+U"}
                secretLabel={props.secretLabel}
                commandsLabel={i18n.t("ui.promptInput.commands")}
                contextLabel={i18n.t("ui.promptInput.context")}
                shellLabel={i18n.t("ui.promptInput.shell")}
                onAttach={props.controller.attach}
                onAddSecret={props.onAddSecret}
                onCommands={props.controller.openCommands}
                onContext={props.controller.openContext}
                onShell={props.controller.openShell}
              />
            </div>
          </Show>
          <div
            ref={controlsViewport}
            data-slot="composer-controls"
            data-overflow-start={overflow.start}
            data-overflow-end={overflow.end}
            class="h-full min-w-0 flex-1 overflow-x-auto overscroll-x-contain no-scrollbar"
            classList={{ "ms-1 me-3": !touch() }}
            onScroll={updateOverflow}
            // Chromium leaves a partly visible control where it is when it takes focus, cut off by the edge.
            onFocusIn={() => document.activeElement?.scrollIntoView({ block: "nearest", inline: "nearest" })}
            aria-hidden={mode() === "shell"}
            inert={mode() === "shell" ? true : undefined}
            style={buttons()}
          >
            <div ref={controlsContent} class="flex h-full w-max min-w-full items-center gap-0.5">
              <Show when={view.agent} keyed>
                {(control) => (
                  <ComposerEditorConfiguredSelect
                    fitMenuToOptions
                    title={i18n.t("ui.promptInput.chooseAgent")}
                    keybind={["Mod", "."]}
                    control={control}
                  />
                )}
              </Show>
              <Show when={props.modelControlsVisible ?? true}>
                {props.modelControl}
                <Show when={!props.modelControlTunes && view.variant} keyed>
                  {(control) => (
                    <Show when={control.options().length > 1}>
                      <ComposerEditorConfiguredSelect
                        mobileDrawer
                        title={i18n.t("ui.promptInput.chooseVariant")}
                        keybind={["Shift", "Mod", "D"]}
                        control={control}
                        class={control.current() === "default" ? "composer-variant-default" : undefined}
                      />
                    </Show>
                  )}
                </Show>
                <Show when={!props.modelControlTunes && view.speed} keyed>
                  {(control) => (
                    // Hidden at the standard speed, so it adds nothing to the composer until a speed is chosen with
                    // the speed command.
                    <Show when={control.options().length > 1 && control.current() !== "standard"}>
                      <ComposerEditorConfiguredSelect
                        mobileDrawer
                        title={i18n.t("ui.promptInput.chooseSpeed")}
                        control={control}
                      />
                    </Show>
                  )}
                </Show>
              </Show>
            </div>
          </div>
          <Show when={!touch()}>
            <div data-slot="composer-actions" class="flex shrink-0 items-center">
              <Show when={mode() === "normal"}>
                <ComposerEditorAlternateDelivery
                  controller={props.controller}
                  keybind={props.alternateKeybind ?? ["Mod", "Enter"]}
                  firstKeybind={props.queueFirstKeybind ?? ["Alt", "Enter"]}
                  firstLabel={props.queueFirstLabel}
                />
              </Show>
              <Show when={mode() === "shell"}>
                <Button
                  data-action="composer-exit-shell"
                  type="button"
                  variant="ghost-faint"
                  size="small"
                  class="me-3 gap-1.5 px-1.5"
                  onClick={() => {
                    // Before the mode change unmounts this button, so focus keeps its ring state.
                    props.controller.restoreFocus()
                    props.controller.dispatch({ type: "mode.normal" })
                  }}
                >
                  {i18n.t("ui.promptInput.exitShell")}
                  <span class="hidden sm:block">
                    <Keybind keys={props.exitShellKeybind ?? ["ESC"]} variant="neutral" />
                  </span>
                </Button>
              </Show>
              <ComposerEditorSubmitButton
                mode={mode()}
                stopping={view.submit.stopping()}
                busy={view.submit.busy?.() ?? false}
                disabled={!props.controller.canSubmit()}
                sendLabel={i18n.t("ui.promptInput.send")}
                stopLabel={i18n.t("ui.promptInput.stop")}
                onSubmit={() => props.controller.submit()}
                onStop={props.controller.stop}
              />
            </div>
          </Show>
        </div>
      </form>
      <Show when={touchBar()}>
        <Show when={dock()} fallback={<ComposerEditorTouchBar controller={props.controller} />}>
          {(mount) => (
            <Portal mount={mount()}>
              <ComposerEditorTouchBar controller={props.controller} docked />
            </Portal>
          )}
        </Show>
      </Show>
    </div>
  )
}

const mentionParts = new WeakMap<HTMLElement, Exclude<ComposerPrompt[number], ComposerAttachment | { type: "text" }>>()

function renderComposerEditor(editor: HTMLDivElement, prompt: ComposerPrompt) {
  const active = document.activeElement === editor
  editor.replaceChildren(
    ...prompt.flatMap<Node>((part) => {
      if (isAttachment(part)) return []

      if (part.type === "text") return [document.createTextNode(part.content)]
      const mention = document.createElement("span")
      mentionParts.set(mention, part)
      mention.textContent = part.content
      mention.contentEditable = "false"
      mention.dir = "auto"
      mention.style.unicodeBidi = "isolate"
      mention.dataset.mention =
        part.type === "file" && part.mime === "application/x-directory" ? "reference" : part.type

      if (part.type === "session") mention.title = part.id

      if (part.type === "agent") mention.dataset.name = part.name

      if (part.type === "skill") {
        mention.dataset.id = part.id
        mention.dataset.name = part.name
      }

      if (part.type === "attachment") {
        // The "@" gets its own node so the image preview can stand in for it; the pill's text stays the whole label.
        if (part.content.startsWith("@")) {
          const at = document.createElement("span")
          at.dataset.mentionAt = ""
          at.textContent = "@"
          mention.replaceChildren(at, part.content.slice(1))
        }

        mention.dataset.attachmentId = part.attachmentID
        mention.dataset.filename = part.filename
        mention.dataset.mime = part.mime
      }

      if (part.type === "file") {
        mention.dataset.path = part.path

        if (part.mime) mention.dataset.mime = part.mime

        if (part.filename) mention.dataset.filename = part.filename
      }

      return [mention]
    }),
  )

  // Emptying the editor already collapses its caret to the start, which is also its end. Any selection call, even a
  // read, forces a layout, and a submit empties the editor from its key handler.
  if (!active || prompt.every((part) => isAttachment(part) || (part.type === "text" && !part.content))) return
  const selection = window.getSelection()
  const range = document.createRange()
  range.selectNodeContents(editor)
  range.collapse(false)
  selection?.removeAllRanges()
  selection?.addRange(range)
}

/**
 * Shows each attachment mention's image preview and size around its label. Both are CSS (a background image and
 * `attr(data-size)`), so the label stays the pill's whole text for the caret, the parser and copied text.
 */
function decorateAttachmentMentions(
  editor: HTMLElement,
  prompt: ComposerPrompt,
  thumbnails: Record<string, string | undefined>,
  formatSize: (bytes: number) => string,
) {
  for (const element of editor.querySelectorAll<HTMLElement>('[data-mention="attachment"]')) {
    const id = element.dataset.attachmentId
    const attachment = prompt.find((part): part is ComposerAttachment => isAttachment(part) && part.id === id)
    const size = attachment?.size === undefined ? undefined : formatSize(attachment.size)
    const thumbnail = id ? thumbnails[id] : undefined
    const background = thumbnail ? `url(${JSON.stringify(thumbnail)})` : ""

    if (element.dataset.size !== size) {
      if (size === undefined) delete element.dataset.size
      else element.dataset.size = size
    }

    if (element.style.getPropertyValue("--attachment-thumbnail") === background) continue

    if (background) element.style.setProperty("--attachment-thumbnail", background)
    else element.style.removeProperty("--attachment-thumbnail")
    element.toggleAttribute("data-thumbnail", !!background)
  }
}

function parseComposerEditor(editor: HTMLDivElement) {
  const parts: Exclude<ComposerPrompt[number], ComposerAttachment>[] = []
  let buffer = ""
  let position = 0

  const flush = () => {
    if (!buffer) return
    parts.push({ type: "text", content: buffer, start: position, end: position + buffer.length })
    position += buffer.length
    buffer = ""
  }

  const mention = (element: HTMLElement) => {
    flush()
    const content = element.textContent ?? ""
    const original = mentionParts.get(element)

    if (original?.type === "session") {
      parts.push({ ...original, content, start: position, end: position + content.length })
      position += content.length

      return
    }

    if (element.dataset.mention === "agent") {
      const agent: ComposerAgentPart = {
        type: "agent",
        name: element.dataset.name ?? content.slice(1),
        content,
        start: position,
        end: position + content.length,
      }

      parts.push(original?.type === "agent" ? { ...original, ...agent } : agent)
      position += content.length

      return
    }

    if (element.dataset.mention === "skill") {
      const skill: ComposerSkillPart = {
        type: "skill",
        id: Skill.ID.make(element.dataset.id ?? content.slice(1)),
        name: Skill.Name.make(element.dataset.name ?? content.slice(1)),
        content,
        start: position,
        end: position + content.length,
      }

      parts.push(original?.type === "skill" ? { ...original, ...skill } : skill)
      position += content.length

      return
    }

    if (element.dataset.mention === "attachment") {
      const attachment: ComposerAttachmentMentionPart = {
        type: "attachment",
        attachmentID: element.dataset.attachmentId ?? "",
        filename: element.dataset.filename ?? content.slice(1),
        mime: element.dataset.mime ?? "application/octet-stream",
        content,
        start: position,
        end: position + content.length,
      }

      parts.push(original?.type === "attachment" ? { ...original, ...attachment } : attachment)
      position += content.length

      return
    }

    const parsed: ComposerFilePart = {
      type: "file",
      path: element.dataset.path ?? content.slice(1),
      content,
      start: position,
      end: position + content.length,
    }

    const file: ComposerFilePart = original?.type === "file" ? { ...original, ...parsed } : parsed

    if (element.dataset.mime) file.mime = element.dataset.mime

    if (element.dataset.filename) file.filename = element.dataset.filename
    parts.push(file)
    position += content.length
  }

  const visit = (node: Node) => {
    if (node.nodeType === Node.TEXT_NODE) {
      buffer += node.textContent ?? ""

      return
    }

    if (!(node instanceof HTMLElement)) return

    if (node.dataset.mention) {
      mention(node)

      return
    }

    if (node.tagName === "BR") {
      buffer += "\n"

      return
    }

    Array.from(node.childNodes).forEach(visit)
  }

  Array.from(editor.childNodes).forEach((node, index, nodes) => {
    visit(node)

    if (node instanceof HTMLElement && ["DIV", "P"].includes(node.tagName) && index < nodes.length - 1) buffer += "\n"
  })
  flush()

  if (
    parts.every((part) => part.type === "text") &&
    parts.every((part) => part.content.replace(/[\n\u200B]/g, "") === "")
  ) {
    return [{ type: "text" as const, content: "", start: 0, end: 0 }]
  }

  if (parts.length > 0) return parts

  return [{ type: "text" as const, content: "", start: 0, end: 0 }]
}

function ComposerAttachments(props: {
  attachments: ComposerAttachment[]
  uploads?: Upload[]
  comments?: ComposerComment[]
  // Files attached without a mention, such as one restored from a prompt another client sent.
  files?: Extract<ComposerComment, { type: "file" }>[]
  activeAttachmentID?: string
  secrets?: readonly ComposerSecretItem[]
  activeCommentID?: string
  removeLabel: string
  onAttachmentClick?: (attachment: ComposerAttachment, origin: HTMLElement) => void
  onAttachmentMention?: (attachment: ComposerAttachment) => void
  preview: (attachment: ComposerAttachment) => Promise<string | undefined>
  onAttachmentRemove: (attachment: ComposerAttachment) => void
  onUploadCancel?: (upload: Upload) => void
  onCommentClick?: (comment: ComposerComment) => void
  onCommentRemove?: (comment: ComposerComment) => void
  onFileRemove?: (file: Extract<ComposerComment, { type: "file" }>) => void
  onSecretClick?: (secret: ComposerSecretItem) => void
  onSecretRemove?: (name: string) => void
  quoteComment: QuoteCommentController
  onQuoteFocus?: () => void
  onQuoteComment?: (quote: Extract<ComposerComment, { type: "quote" }>, comment: string) => void
  quoteSubmit?: ComposerEditorModel["view"]["submit"]["quote"]
  searchPaths?: (query: string) => Promise<string[]>
}) {
  const i18n = useI18n()
  const percent = (upload: Upload) => (upload.size === 0 ? 100 : Math.floor((upload.loaded / upload.size) * 100))
  // A quote added with its editor open renders its chip in the same update, so the anchors are reactive.
  const [anchors, setAnchors] = createStore<Record<string, HTMLElement | undefined>>({})

  // Plain functions, not inline conditionals: the tooltip reads these from event handlers, outside any owner.
  const quoteTitle = (comment: ComposerComment) => (comment.type === "quote" ? quoteTooltip(comment) : undefined)
  const quoteHint = (comment: ComposerComment) => comment.type === "quote" && props.quoteComment.key() !== comment.key

  const commentActive = (comment: ComposerComment) =>
    comment.key === props.activeCommentID || comment.key === props.quoteComment.key()

  const editing = createMemo(() =>
    props.comments?.find(
      (comment): comment is Extract<ComposerComment, { type: "quote" }> =>
        comment.type === "quote" && comment.key === props.quoteComment.key(),
    ),
  )

  return (
    <Show
      when={
        props.attachments.length > 0 ||
        (props.uploads?.length ?? 0) > 0 ||
        (props.comments?.length ?? 0) > 0 ||
        (props.files?.length ?? 0) > 0 ||
        (props.secrets?.length ?? 0) > 0
      }
    >
      <div data-component="composer-attachments" data-slot="composer-attachments" data-focus-scope class="relative">
        <div
          data-slot="composer-attachments-scroll"
          class="flex flex-nowrap gap-2 overflow-x-auto no-scrollbar px-2 pt-2 pb-1"
        >
          <For each={props.comments ?? []}>
            {(comment) => (
              <div
                ref={(element) => {
                  setAnchors(comment.key, element)
                  onCleanup(() => setAnchors(comment.key, undefined))
                }}
                class="relative group shrink-0"
              >
                <Tooltip
                  value={comment.comment}
                  placement="top"
                  openDelay={800}
                  disabled={comment.type === "quote" || comment.type === "note"}
                  contentClass="max-w-[300px] break-words"
                >
                  <CommentCard
                    comment={comment.comment ?? ""}
                    target={commentCardTarget(comment)}
                    title={quoteTitle(comment)}
                    tooltip={quoteHint(comment) || comment.type === "note"}
                    active={commentActive(comment)}
                    onClick={() => {
                      if (comment.type !== "quote") return props.onCommentClick?.(comment)
                      props.quoteComment.set(props.quoteComment.key() === comment.key ? undefined : comment.key)
                    }}
                  />
                </Tooltip>
                <button
                  type="button"
                  onClick={() => props.onCommentRemove?.(comment)}
                  class="absolute -top-1 -end-1 size-4 rounded-full bg-v2-icon-icon-muted outline-solid outline-1 outline-v2-icon-icon-contrast flex items-center justify-center hover-reveal group-hover:opacity-100"
                  aria-label={props.removeLabel}
                >
                  <Icon name="close" class="text-v2-icon-icon-contrast" />
                </button>
              </div>
            )}
          </For>
          <For each={props.secrets ?? []}>
            {(secret) => (
              <div class="relative group shrink-0" data-slot="composer-secret-card">
                <Tooltip value={i18n.t("ui.secret.card.tooltip")} placement="top">
                  <AttachmentCard
                    title={secret.name}
                    surface="base"
                    clickable
                    onClick={() => props.onSecretClick?.(secret)}
                  >
                    <Icon name="lock" />
                    <span data-slot="attachment-card-label">
                      {secret.scope === "project" ? i18n.t("ui.secret.card.project") : i18n.t("ui.secret.card.global")}
                    </span>
                  </AttachmentCard>
                </Tooltip>
                <button
                  type="button"
                  onClick={() => props.onSecretRemove?.(secret.name)}
                  class="absolute -top-1 -end-1 size-4 rounded-full bg-v2-icon-icon-muted outline-solid outline-1 outline-v2-icon-icon-contrast flex items-center justify-center hover-reveal group-hover:opacity-100"
                  aria-label={props.removeLabel}
                >
                  <Icon name="close" class="text-v2-icon-icon-contrast" />
                </button>
              </div>
            )}
          </For>
          <For each={props.files ?? []}>
            {(file) => (
              <div class="relative group shrink-0" data-slot="composer-context-file">
                <Tooltip value={file.path} placement="top" contentClass="break-all">
                  <AttachmentCard title={file.name ?? getFilename(file.path)} surface="base">
                    <FileIcon node={{ path: file.path, type: "file" }} />
                    <span>
                      {typeLabel(file.name ?? file.path, "text/plain", i18n.t("ui.common.file"))}
                      <Show when={file.selection}>
                        {(selection) =>
                          selection().startLine === selection().endLine
                            ? `:${selection().startLine}`
                            : `:${selection().startLine}-${selection().endLine}`
                        }
                      </Show>
                    </span>
                  </AttachmentCard>
                </Tooltip>
                <button
                  type="button"
                  onClick={() => props.onFileRemove?.(file)}
                  class="absolute -top-1 -end-1 size-4 rounded-full bg-v2-icon-icon-muted outline-solid outline-1 outline-v2-icon-icon-contrast flex items-center justify-center hover-reveal group-hover:opacity-100"
                  aria-label={props.removeLabel}
                >
                  <Icon name="close" class="text-v2-icon-icon-contrast" />
                </button>
              </div>
            )}
          </For>
          <For each={props.attachments}>
            {(attachment) => {
              const image = attachment.mime.startsWith("image/")
              // Restored drafts and history carry image ids only, and path attachments carry no bytes; both load when shown.
              const [url] = createResource(() => image && attachment, props.preview)
              // Read state rather than the resource so loading never suspends; the route boundary would detach the screen and drop editor focus.
              const src = () => (url.state === "ready" ? url() : undefined)
              const missing = () => url.state === "errored" || (url.state === "ready" && !url())
              const active = () => props.activeAttachmentID === attachment.id
              const dimmed = () => !!props.activeAttachmentID && props.activeAttachmentID !== attachment.id
              let tile: HTMLDivElement | undefined

              createEffect(() => {
                if (active()) tile?.scrollIntoView({ block: "nearest", inline: "nearest" })
              })

              return (
                <div
                  ref={tile}
                  data-slot="composer-attachment"
                  data-active={active() ? "true" : undefined}
                  class="relative group shrink-0 self-start rounded-[6px] transition-[opacity,box-shadow] duration-150"
                  classList={{
                    "shadow-[0_0_0_2px_var(--v2-border-border-focus)]": active(),
                    "opacity-55": dimmed(),
                  }}
                >
                  <Tooltip
                    value={attachment.type === "path" ? attachment.path : attachment.filename}
                    placement="top"
                    contentClass="break-all"
                  >
                    <Show
                      when={image && !missing()}
                      fallback={
                        <div
                          onMouseDown={(event) => {
                            if (event.altKey) event.preventDefault()
                          }}
                          onClick={(event) => {
                            if (!event.altKey || event.metaKey || event.ctrlKey || event.shiftKey) return
                            event.preventDefault()
                            props.onAttachmentMention?.(attachment)
                          }}
                        >
                          <AttachmentCard title={attachment.filename} active={active()}>
                            {typeLabel(attachment.filename, attachment.mime, i18n.t("ui.common.file"))}
                          </AttachmentCard>
                        </div>
                      }
                    >
                      <Show when={src()} fallback={<div class="w-[78px] h-[52px]" />}>
                        {(value) => (
                          <img
                            src={value()}
                            alt={attachment.filename}
                            class="w-[78px] h-[52px] rounded-[6px] object-cover"
                            onMouseDown={(event) => {
                              if (event.altKey) event.preventDefault()
                            }}
                            onClick={(event) => {
                              if (event.altKey && !event.metaKey && !event.ctrlKey && !event.shiftKey) {
                                event.preventDefault()
                                props.onAttachmentMention?.(attachment)

                                return
                              }

                              props.onAttachmentClick?.(attachment, event.currentTarget)
                            }}
                          />
                        )}
                      </Show>
                      <div
                        class="absolute inset-0 rounded-[6px] pointer-events-none"
                        classList={{
                          "shadow-[inset_0_0_0_0.5px_var(--v2-border-border-base)]": !active(),
                        }}
                      />
                    </Show>
                  </Tooltip>
                  <button
                    type="button"
                    onClick={() => props.onAttachmentRemove(attachment)}
                    class="absolute -top-1 -end-1 size-4 rounded-full bg-v2-icon-icon-muted outline-solid outline-1 outline-v2-icon-icon-contrast flex items-center justify-center hover-reveal group-hover:opacity-100"
                    aria-label={props.removeLabel}
                  >
                    <Icon name="close" class="text-v2-icon-icon-contrast" />
                  </button>
                </div>
              )
            }}
          </For>
          <For each={props.uploads ?? []}>
            {(upload) => (
              <div class="relative group shrink-0" data-slot="composer-upload">
                <Tooltip value={upload.filename} placement="top" contentClass="break-all">
                  <AttachmentCard title={upload.filename}>
                    <span class="inline-flex items-center gap-1">
                      <ProgressCircle percentage={percent(upload)} />
                      {i18n.t("ui.promptInput.uploading", { percent: percent(upload) })}
                    </span>
                  </AttachmentCard>
                </Tooltip>
                <button
                  type="button"
                  onClick={() => props.onUploadCancel?.(upload)}
                  class="absolute -top-1 -end-1 size-4 rounded-full bg-v2-icon-icon-muted outline-solid outline-1 outline-v2-icon-icon-contrast flex items-center justify-center hover-reveal group-hover:opacity-100"
                  aria-label={i18n.t("ui.promptInput.cancelUpload")}
                >
                  <Icon name="close" class="text-v2-icon-icon-contrast" />
                </button>
              </div>
            )}
          </For>
        </div>
        <div
          data-slot="composer-attachments-fade-left"
          class="pointer-events-none absolute inset-y-0 start-0 z-10 w-6 bg-[linear-gradient(to_right,var(--v2-background-bg-base),transparent)] rtl:bg-[linear-gradient(to_left,var(--v2-background-bg-base),transparent)]"
        />
        <div
          data-slot="composer-attachments-fade-right"
          class="pointer-events-none absolute inset-y-0 end-0 z-10 w-6 bg-[linear-gradient(to_left,var(--v2-background-bg-base),transparent)] rtl:bg-[linear-gradient(to_right,var(--v2-background-bg-base),transparent)]"
        />
        <Show when={editing()} keyed>
          {(current) => (
            <Show when={anchors[current.key]}>
              {(anchor) => (
                <QuoteCommentEditor
                  anchor={anchor()}
                  source={props.quoteComment.anchor()}
                  text={current.text}
                  comment={current.comment ?? ""}
                  view={selectQuoteCommentView(props.quoteComment.state(), current.key, current.comment ?? "")}
                  mention={(query) => props.searchPaths?.(query) ?? Promise.resolve([])}
                  onInput={props.quoteComment.setDraft}
                  send={
                    props.quoteSubmit && {
                      available: props.quoteSubmit.available(),
                      delivery: props.quoteSubmit.delivery(),
                      onSubmit: (comment) => props.quoteComment.send(comment, props.quoteSubmit!.onSubmit),
                    }
                  }
                  onSubmit={(comment) => {
                    props.onQuoteComment?.(current, comment)
                    props.quoteComment.set()
                    props.onQuoteFocus?.()
                  }}
                  onClose={(focus) => {
                    props.quoteComment.set()

                    if (focus) props.onQuoteFocus?.()
                  }}
                />
              )}
            </Show>
          )}
        </Show>
      </div>
    </Show>
  )
}

function ComposerEditorAddMenu(props: {
  disabled?: boolean
  title: string
  keybind?: string[]
  attachLabel: string
  attachShortcut?: string
  secretLabel?: string
  commandsLabel: string
  contextLabel: string
  shellLabel: string
  onAttach: () => void
  onAddSecret?: () => void
  onCommands: () => void
  onContext: () => void
  onShell: () => void
}) {
  const focus = pointerFocusReturn()

  return (
    <Tooltip
      placement="top"
      value={
        <>
          {props.title}
          <Keybind keys={props.keybind ?? []} variant="neutral" />
        </>
      }
    >
      <Menu gutter={6} modal={false} placement="top-start">
        <Menu.Trigger
          {...focus.trigger}
          as={IconButton}
          data-action="composer-attach"
          type="button"
          icon={<Icon name="plus" />}
          variant="ghost-muted"
          size="large"
          disabled={props.disabled}
          aria-label={props.title}
        />
        <Menu.Portal>
          <Menu.Content
            onCloseAutoFocus={focus.onCloseAutoFocus}
            class="[&_[data-slot=menu-v2-item-shortcut]]:w-5 [&_[data-slot=menu-v2-item-shortcut]]:justify-center"
            style={{ "min-width": "180px" }}
          >
            <Menu.Item onSelect={props.onAttach} shortcut={props.attachShortcut}>
              {props.attachLabel}
            </Menu.Item>
            <Show when={props.onAddSecret}>
              <Menu.Item onSelect={() => props.onAddSecret?.()}>
                {props.secretLabel}
              </Menu.Item>
            </Show>
            <Menu.Separator />
            <Menu.Item onSelect={props.onCommands} shortcut="/">
              {props.commandsLabel}
            </Menu.Item>
            <Menu.Item onSelect={props.onContext} shortcut="@">
              {props.contextLabel}
            </Menu.Item>
            <Menu.Item onSelect={props.onShell} shortcut="!">
              {props.shellLabel}
            </Menu.Item>
          </Menu.Content>
        </Menu.Portal>
      </Menu>
    </Tooltip>
  )
}

/**
 * A menu returns focus to its trigger when it closes. Closing with Escape counts as keyboard use, so Chromium would
 * ring a trigger the pointer opened; restore focus without the ring and keep it for keyboard opens.
 */
function pointerFocusReturn() {
  let pointer: HTMLElement | undefined

  return {
    trigger: {
      onPointerDown: (event: PointerEvent & { currentTarget: HTMLElement }) => {
        pointer = event.currentTarget
      },
      onKeyDown: (event: KeyboardEvent) => {
        if (event.key !== "Escape") pointer = undefined
      },
    },
    onCloseAutoFocus: (event: Event) => {
      if (!pointer) return
      event.preventDefault()
      const active = document.activeElement

      // An outside press already moved focus where it belongs.
      if (active && active !== document.body && !active.closest('[role="menu"]')) return
      pointer.focus({ preventScroll: true, focusVisible: false })
    },
  }
}

function ComposerEditorConfiguredSelect(props: {
  mobileDrawer?: boolean
  fitMenuToOptions?: boolean
  title: string
  keybind?: string[]
  control: ComposerSelectControl
  model?: boolean
  class?: string
}) {
  const current = () => props.control.current()
  const providerID = () => props.control.options().find((option) => option.id === current())?.providerID

  return (
    <ComposerEditorSelect
      mobileDrawer={props.mobileDrawer}
      fitMenuToOptions={props.fitMenuToOptions}
      title={props.title}
      class={props.class}
      keybind={props.control.keybind?.() ?? props.keybind}
      options={props.control.options()}
      current={current()}
      currentIcon={
        <Show when={props.model && providerID()}>
          {(id) => <ProviderModelIcon provider={{ id: id(), name: id() }} class="shrink-0 opacity-60" />}
        </Show>
      }
      onSelect={props.control.onSelect}
    />
  )
}

function ComposerEditorSelect(props: {
  mobileDrawer?: boolean
  /** Size the menu to its longest option instead of the shared 160px minimum, with room before the check. */
  fitMenuToOptions?: boolean
  title: string
  keybind?: string[]
  options: ComposerOption[]
  current: string
  currentIcon?: JSX.Element
  class?: string
  onOpenChange?: (open: boolean) => void
  onSelect: (id: string) => void
}) {
  const mobile = createMediaQuery("(max-width: 767px)")
  const [store, setStore] = createStore({ open: false, loaded: false })
  const focus = pointerFocusReturn()
  let trigger: HTMLButtonElement | undefined

  const setOpen = (open: boolean) => {
    setStore("open", open)

    if (open) setStore("loaded", true)
    props.onOpenChange?.(open)
  }

  createEffect(() => {
    if (!mobile() && store.open) setOpen(false)
  })

  const content = () => (
    <>
      {props.currentIcon}
      <span class="truncate capitalize leading-5">
        {props.options.find((option) => option.id === props.current)?.label ?? props.current}
      </span>
      <span class="-ms-0.5 -me-1 flex shrink-0">
        <Icon name="chevron-down" />
      </span>
    </>
  )

  return (
    <Tooltip
      inactive={props.mobileDrawer && mobile()}
      placement="top"
      value={
        <>
          {props.title}
          <Keybind keys={props.keybind ?? []} variant="neutral" />
        </>
      }
    >
      <Show
        when={props.mobileDrawer && mobile()}
        fallback={
          <Menu gutter={6} modal={false} placement="top-start" onOpenChange={props.onOpenChange}>
            <Menu.Trigger
              {...focus.trigger}
              as={Button}
              variant="ghost-muted"
              size="normal"
              class={`max-w-[220px] justify-start ![font-weight:440] ${props.class ?? ""}`}
              aria-label={props.title}
            >
              {content()}
            </Menu.Trigger>
            <Menu.Portal>
              <Menu.Content
                onCloseAutoFocus={focus.onCloseAutoFocus}
                class={props.fitMenuToOptions ? "!min-w-0" : undefined}
              >
                <Menu.RadioGroup value={props.current} onChange={props.onSelect}>
                  <For each={props.options}>
                    {(option) => (
                      <Menu.RadioItem
                        value={option.id}
                        class={props.fitMenuToOptions ? "capitalize !gap-6" : "capitalize"}
                        closeOnSelect
                      >
                        {option.label}
                      </Menu.RadioItem>
                    )}
                  </For>
                </Menu.RadioGroup>
              </Menu.Content>
            </Menu.Portal>
          </Menu>
        }
      >
        <Button
          ref={(element: HTMLButtonElement) => {
            trigger = element
          }}
          variant="ghost-muted"
          size="normal"
          class={`max-w-[220px] justify-start ![font-weight:440] ${props.class ?? ""}`}
          aria-label={props.title}
          aria-haspopup="dialog"
          aria-expanded={store.open}
          onClick={() => setOpen(true)}
        >
          {content()}
        </Button>
        <Show when={store.loaded}>
          <Suspense>
            <MobilePanelDrawer
              hideHeader
              title={props.title}
              open={store.open}
              onOpenChange={setOpen}
              returnFocus={() => trigger}
            >
              <div class="flex flex-col overflow-hidden rounded-lg border border-v2-border-border-base bg-v2-background-bg-layer-02 divide-y divide-v2-border-border-base">
                <For each={props.options}>
                  {(option) => (
                    <Button
                      variant="ghost"
                      class="w-full !h-10 !justify-start !rounded-none !px-3 !font-[440] capitalize focus-visible:!outline-offset-[-2px]"
                      aria-pressed={props.current === option.id}
                      data-state={props.current === option.id ? "pressed" : undefined}
                      onClick={() => {
                        props.onSelect(option.id)
                        setOpen(false)
                      }}
                    >
                      {option.label}
                      <Show when={props.current === option.id}>
                        <Icon name="check" class="ms-auto" />
                      </Show>
                    </Button>
                  )}
                </For>
              </div>
            </MobilePanelDrawer>
          </Suspense>
        </Show>
      </Show>
    </Tooltip>
  )
}

function ComposerEditorPopover(props: {
  id?: string
  emptyLabel: string
  /** The accessible name of the command and context suggestion list. */
  label: string
  items: ComposerSuggestion[]
  activeID?: string
  history?: ComposerMode
  /** A pointer or focus outside the list, at `target`. */
  onClose?: (target: Node) => void
  search?: {
    value: string
    label: string
    placeholder: string
    onValueChange: (value: string) => void
    onKeyDown: (event: KeyboardEvent) => void
  }
  boundary?: () => HTMLElement | undefined
  preview?: (attachment: ComposerAttachment) => Promise<string | undefined>
  onActiveChange: (item: ComposerSuggestion) => void
  onSelect: (item: ComposerSuggestion) => void
}) {
  const i18n = useI18n()
  const listID = props.id ?? createUniqueId()
  const active = createSelector(() => props.activeID)

  const lastAttachmentID = createMemo(() => {
    const attachments = props.items.filter((item) => item.kind === "attachment")

    if (attachments.length === 0 || attachments.length === props.items.length) return undefined

    return attachments.at(-1)?.id
  })

  let container: HTMLDivElement | undefined
  const [store, setStore] = createStore({ maxHeight: COMPOSER_SUGGESTION_MAX_HEIGHT })

  const resize = (height: number) =>
    setStore(
      "maxHeight",
      composerSuggestionMaxHeight(height, props.search !== undefined || !!props.history, !!props.history),
    )

  createEffect(() => {
    if (!props.history || !props.activeID) return

    const frame = requestAnimationFrame(() =>
      container?.querySelector("[data-active]")?.scrollIntoView({ block: "nearest" }),
    )

    onCleanup(() => cancelAnimationFrame(frame))
  })

  createEffect(() => {
    if (!props.history) return

    const dismiss = (event: Event) => {
      if (!(event.target instanceof Node) || container?.contains(event.target)) return

      props.onClose?.(event.target)
    }

    document.addEventListener("pointerdown", dismiss)
    document.addEventListener("focusin", dismiss)
    onCleanup(() => {
      document.removeEventListener("pointerdown", dismiss)
      document.removeEventListener("focusin", dismiss)
    })
  })

  // A detached boundary (e.g. the previous session's timeline while the next one loads) measures 0px.
  const boundary = () => {
    const element = props.boundary?.()

    return element?.isConnected ? element : undefined
  }

  createEffect(() => resize(boundary()?.clientHeight ?? COMPOSER_SUGGESTION_MAX_HEIGHT * 2))
  createResizeObserver(boundary, (rect) => resize(rect.height))

  return (
    <div
      ref={container}
      data-component="composer-suggestions"
      class="absolute inset-x-0 -top-2 z-40 flex -translate-y-full scroll-pb-[18px] flex-col rounded-xl bg-v2-background-bg-base p-1.5 shadow-[var(--v2-elevation-raised)] no-scrollbar"
      classList={{ "overflow-auto": !props.history, "overflow-hidden": !!props.history }}
      style={{ "max-height": `${store.maxHeight}px` }}
      onMouseDown={(event) => event.preventDefault()}
    >
      <Show when={props.history}>
        <Show when={props.search}>
          {(search) => (
            <div class="flex h-7 shrink-0 items-center px-2 py-1">
              <input
                ref={(element) => requestAnimationFrame(() => element.isConnected && element.focus())}
                value={search().value}
                aria-label={search().label}
                placeholder={search().placeholder}
                autocomplete="off"
                spellcheck={false}
                class="w-full bg-transparent text-[13px] leading-5 text-v2-text-text-base outline-none placeholder:text-v2-text-text-faint"
                role="combobox"
                aria-expanded="true"
                aria-autocomplete="list"
                aria-controls={listID}
                aria-activedescendant={props.activeID ? `${listID}-${props.activeID}` : undefined}
                onInput={(event) => search().onValueChange(event.currentTarget.value)}
                onKeyDown={(event) => search().onKeyDown(event)}
                onMouseDown={(event) => event.stopPropagation()}
              />
            </div>
          )}
        </Show>
        <MenuScroll class="min-h-0 flex-1">
          <div id={listID} role="listbox" aria-label={i18n.t("ui.promptInput.history")} class="flex flex-col">
            <Show
              when={props.items.length}
              fallback={<div class="px-2 py-1 text-v2-text-text-muted">{props.emptyLabel}</div>}
            >
              <For each={props.items}>
                {(item) => (
                  <button
                    id={`${listID}-${item.id}`}
                    type="button"
                    role="option"
                    aria-selected={props.activeID === item.id}
                    tabindex={-1}
                    data-suggestion-id={item.id}
                    data-active={props.activeID === item.id ? "" : undefined}
                    class="palette-menu-row"
                    data-size="compact"
                    onPointerMove={(event) => {
                      if (event.movementX || event.movementY) props.onActiveChange(item)
                    }}
                    onClick={() => props.onSelect(item)}
                  >
                    <bdi
                      dir={props.history === "shell" ? "ltr" : "auto"}
                      class="palette-menu-title flex-1 text-start"
                      style={{
                        "font-family": props.history === "shell" ? "var(--font-family-mono)" : undefined,
                        "font-weight": props.history === "shell" ? 440 : "var(--font-weight-regular)",
                      }}
                    >
                      {item.label || item.description || i18n.t("ui.promptInput.history.contextOnly")}
                    </bdi>
                    <Show when={item.description}>
                      <Icon name="file-document" class="shrink-0 text-v2-icon-icon-muted" />
                    </Show>
                  </button>
                )}
              </For>
            </Show>
          </div>
        </MenuScroll>
      </Show>
      <Show when={!props.history}>
        <Show when={props.search}>
          {(search) => (
            <div class="shrink-0 px-2 py-1">
              <input
                ref={(element) => requestAnimationFrame(() => element.focus())}
                value={search().value}
                aria-label={search().label}
                placeholder={search().placeholder}
                class="w-full bg-transparent text-[13px] leading-5 text-v2-text-text-base outline-none placeholder:text-v2-text-text-faint"
                role="combobox"
                aria-expanded="true"
                aria-autocomplete="list"
                aria-controls={listID}
                aria-activedescendant={activeSuggestionOptionID(listID, props.items, props.activeID)}
                onInput={(event) => search().onValueChange(event.currentTarget.value)}
                onKeyDown={(event) => search().onKeyDown(event)}
                onMouseDown={(event) => event.stopPropagation()}
              />
            </div>
          )}
        </Show>
        <div id={listID} role="listbox" aria-label={props.label} class="flex flex-col">
          <Show
            when={props.items.length > 0}
            fallback={<div class="px-2 py-1 text-v2-text-text-muted">{props.emptyLabel}</div>}
          >
            <Show when={lastAttachmentID()}>
              <div
                data-slot="composer-suggestions-section"
                class="flex shrink-0 items-center gap-2 px-2 pt-0.5 pb-1 text-[11px] font-medium leading-4 text-v2-text-text-faint select-none"
              >
                <span class="shrink-0">{i18n.t("ui.promptInput.attachmentsSection")}</span>
                <span class="h-px flex-1 bg-v2-border-border-muted" />
              </div>
            </Show>
            <Key each={props.items} by="id">
              {(item, index) => (
                <>
                  <button
                    id={suggestionOptionID(listID, index())}
                    type="button"
                    role="option"
                    aria-selected={active(item().id)}
                    tabindex={-1}
                    data-suggestion-id={item().id}
                    data-active={active(item().id) ? "" : undefined}
                    class="flex h-7 w-full shrink-0 items-center gap-2 rounded-md px-2 py-1 text-start"
                    classList={{ "bg-v2-overlay-simple-overlay-hover": active(item().id) }}
                    onPointerMove={(event) => {
                      if (event.movementX || event.movementY) props.onActiveChange(item())
                    }}
                    onClick={() => props.onSelect(item())}
                  >
                    <div class="flex min-w-0 flex-1 items-center gap-2">
                      <ComposerSuggestionIcon item={item()} preview={props.preview} />
                      <bdi dir="auto" class="shrink-0 text-v2-text-text-base">
                        {item().label}
                      </bdi>
                      <Show when={item().description}>
                        <span class="min-w-0 truncate text-v2-text-text-muted">{item().description}</span>
                      </Show>
                    </div>
                    <Show when={item().keybind?.length}>
                      <span class="shrink-0 text-v2-text-text-muted">{item().keybind?.join("+")}</span>
                    </Show>
                  </button>
                  <Show when={lastAttachmentID() === item().id}>
                    <div
                      role="separator"
                      data-slot="composer-suggestions-separator"
                      class="my-1 mx-2 h-px shrink-0 bg-v2-border-border-muted"
                    />
                  </Show>
                </>
              )}
            </Key>
          </Show>
        </div>
      </Show>
    </div>
  )
}

function composerSuggestionMaxHeight(boundaryHeight: number, search: boolean, history = false) {
  const reserve = Math.min(COMPOSER_SUGGESTION_CONTEXT_RESERVE, boundaryHeight / 4)
  const limit = Math.min(COMPOSER_SUGGESTION_MAX_HEIGHT, boundaryHeight - reserve)
  // History has padding on both edges and shows whole rows below the pinned search control.
  const chrome = COMPOSER_SUGGESTION_TOP_PADDING * (history ? 2 : 1) + (search ? COMPOSER_SUGGESTION_SEARCH_HEIGHT : 0)
  const row = COMPOSER_SUGGESTION_ROW_HEIGHT
  const peek = history ? 0 : COMPOSER_SUGGESTION_ROW_PEEK

  if (limit < chrome + row + peek) return limit

  return chrome + Math.floor((limit - chrome - peek) / row) * row + peek
}

// "Steer ⌘⏎" / "Queue ⌘⏎" hint next to the submit button: submits with the
// delivery opposite to what plain Enter does. Visible only while the queue
// exposes an alternate (turn running and composer holding a value), so it
// disappears on its own when the current turn ends.
function ComposerEditorAlternateDelivery(props: {
  controller: ComposerEditorModel
  keybind: string[]
  firstKeybind: string[]
  firstLabel?: string
}) {
  const i18n = useI18n()
  const view = props.controller.view

  const action = createMemo(() => {
    const queue = view.submit.queue

    if (!queue || !props.controller.canSubmit()) return undefined

    if (queue.editing()) return "steer" as const

    return queue.alternate()
  })

  // Appears and leaves on the same frame as the placeholder, so typing never shows a fade.
  return (
    <Show when={action()} keyed>
      {(delivery) => (
        <Tooltip
          placement="top"
          inactive={delivery !== "steer" && !view.submit.queue?.count()}
          value={
            <Show
              when={view.submit.queue?.count() && !view.submit.queue?.editing() && props.firstLabel}
              fallback={i18n.t("ui.promptInput.steerHint")}
            >
              <div class="flex flex-col gap-1">
                <div class="flex items-center justify-between gap-4">
                  <span>{delivery === "steer" ? i18n.t("ui.promptInput.steer") : i18n.t("ui.promptInput.queue")}</span>
                  <Keybind keys={props.keybind} variant="neutral" />
                </div>
                <div class="flex items-center justify-between gap-4">
                  <span>{props.firstLabel}</span>
                  <Keybind keys={props.firstKeybind} variant="neutral" />
                </div>
              </div>
            </Show>
          }
        >
          <Button
            data-action="composer-alternate-delivery"
            type="button"
            variant="ghost-faint"
            size="small"
            class="me-3 gap-1.5 px-1.5 ![font-weight:530]"
            onClick={() => props.controller.submit({ alternate: true })}
          >
            {delivery === "steer" ? i18n.t("ui.promptInput.steer") : i18n.t("ui.promptInput.queue")}
            <span class="hidden sm:block">
              <Keybind keys={props.keybind} variant="neutral" />
            </span>
          </Button>
        </Tooltip>
      )}
    </Show>
  )
}

function ComposerEditorSubmitButton(props: {
  mode: ComposerMode
  stopping: boolean
  busy?: boolean
  disabled: boolean
  sendLabel: string
  stopLabel: string
  onSubmit: () => void
  onStop: () => void
}) {
  let sent = Number.NEGATIVE_INFINITY

  return (
    <Tooltip
      placement="top"
      inactive={!props.stopping && props.disabled}
      value={props.stopping ? props.stopLabel : props.sendLabel}
    >
      <IconButton
        data-action="composer-submit"
        type="button"
        disabled={!props.stopping && props.disabled}
        tabIndex={props.mode === "normal" ? undefined : -1}
        icon={
          props.busy && !props.stopping ? (
            <Loader class="size-4" />
          ) : (
            <Icon name={props.stopping ? "stop" : props.mode === "shell" ? "enter" : "arrow-up"} />
          )
        }
        aria-busy={props.busy && !props.stopping}
        variant="submit"
        class="size-7 rounded-md p-[6px]"
        aria-label={props.stopping ? props.stopLabel : props.sendLabel}
        onClick={(event) => {
          event.preventDefault()
          event.stopPropagation()

          if (props.stopping) {
            if (event.timeStamp - sent >= STOP_AFTER_SEND_MS) props.onStop()

            return
          }

          sent = event.timeStamp
          props.onSubmit()
        }}
      />
    </Tooltip>
  )
}

// Stop takes Send's place as soon as a send leaves the composer blank, so the second click of a double click on Send
// would stop the session it just prompted. A Stop this soon after a Send is ignored; the keyboard stop is its own
// shortcut and is not delayed.
const STOP_AFTER_SEND_MS = 400

// The composer's actions on a touch device, where Return only adds a line: this bar is the one way to send, steer,
// queue or stop, and every target is at least 44px. Docked, it spans the bottom of the shell, which is the top of the
// keyboard while one is open. Buttons keep the editor focused so the keyboard stays open.
function ComposerEditorTouchBar(props: { controller: ComposerEditorModel; docked?: boolean }) {
  const i18n = useI18n()
  const view = props.controller.view
  const keep = (event: MouseEvent) => event.preventDefault()

  // Docked, the bar is the bottom edge and pads itself for the home indicator, so the shell's main area and a bottom
  // titlebar stop doing so.
  onMount(() => {
    if (!props.docked) return
    const root = document.documentElement

    root.style.setProperty("--shell-safe-area-bottom", "0px")
    onCleanup(() => root.style.removeProperty("--shell-safe-area-bottom"))
  })

  // The delivery the desktop toolbar offers on Mod+Enter.
  const alternate = createMemo(() => {
    const queue = view.submit.queue

    if (props.controller.mode() !== "normal" || !queue || !props.controller.canSubmit()) return undefined

    if (queue.editing()) return "steer" as const

    return queue.alternate()
  })

  const label = () => {
    const queue = view.submit.queue

    if (props.controller.mode() !== "normal" || !queue) return i18n.t("ui.promptInput.send")

    // A submit while editing puts the prompt back in the queue; the alternate steers it.
    if (queue.editing()) return i18n.t("ui.promptInput.queue")

    if (!queue.alternate()) return i18n.t("ui.promptInput.send")

    return queue.delivery() === "queue" ? i18n.t("ui.promptInput.queue") : i18n.t("ui.promptInput.steer")
  }

  const busy = () => (view.submit.busy?.() ?? false) && !view.submit.stopping()
  let sent = Number.NEGATIVE_INFINITY

  return (
    <div
      data-slot="composer-touch-bar"
      class="flex shrink-0 items-center gap-1 bg-v2-background-bg-base"
      classList={{
        "mt-2 h-14 rounded-xl border border-v2-border-border-base px-1.5": !props.docked,
        "box-content h-14 border-t border-v2-border-border-base px-2 pb-[var(--safe-area-inset-bottom,env(safe-area-inset-bottom,0px))]":
          !!props.docked,
      }}
    >
      <Show
        when={props.controller.mode() === "normal"}
        fallback={
          <Button
            data-action="composer-exit-shell"
            variant="ghost-muted"
            class="h-11 rounded-lg px-3 text-[15px] leading-5"
            onMouseDown={keep}
            onClick={() => {
              props.controller.restoreFocus()
              props.controller.dispatch({ type: "mode.normal" })
            }}
          >
            {i18n.t("ui.promptInput.exitShell")}
          </Button>
        }
      >
        <IconButton
          data-action="composer-attach-file"
          variant="ghost-muted"
          class="size-11 rounded-lg"
          icon={<Icon name="plus" />}
          aria-label={i18n.t("ui.promptInput.add")}
          disabled={view.draftOnly}
          onMouseDown={keep}
          onClick={props.controller.attach}
        />
        <For
          each={
            [
              { action: "composer-commands", glyph: "/", label: "ui.promptInput.commands", run: "openCommands" },
              { action: "composer-context", glyph: "@", label: "ui.promptInput.context", run: "openContext" },
              { action: "composer-shell", glyph: "!", label: "ui.promptInput.shell", run: "openShell" },
            ] as const
          }
        >
          {(key) => (
            <IconButton
              data-action={key.action}
              variant="ghost-muted"
              class="size-11 rounded-lg"
              icon={<span class="font-mono text-[17px] leading-5">{key.glyph}</span>}
              aria-label={i18n.t(key.label)}
              disabled={view.draftOnly}
              onMouseDown={keep}
              onClick={() => props.controller[key.run]()}
            />
          )}
        </For>
      </Show>
      <div class="flex-1" />
      <Show
        when={!view.submit.stopping()}
        fallback={
          <Button
            data-action="composer-submit"
            variant="neutral"
            class="h-11 gap-2 rounded-xl px-4 text-[15px] leading-5"
            onMouseDown={keep}
            onClick={(event: MouseEvent) => {
              if (event.timeStamp - sent >= STOP_AFTER_SEND_MS) props.controller.stop()
            }}
          >
            <Icon name="stop" />
            {i18n.t("ui.promptInput.stop")}
          </Button>
        }
      >
        <Show when={alternate()} keyed>
          {(delivery) => (
            <Button
              data-action="composer-alternate-delivery"
              variant="neutral"
              class="h-11 rounded-xl px-4 text-[15px] leading-5"
              onMouseDown={keep}
              onClick={(event: MouseEvent) => {
                sent = event.timeStamp
                props.controller.submit({ alternate: true })
              }}
            >
              {delivery === "steer" ? i18n.t("ui.promptInput.steer") : i18n.t("ui.promptInput.queue")}
            </Button>
          )}
        </Show>
        <Button
          data-action="composer-submit"
          variant="submit"
          class="h-11 gap-1.5 rounded-xl px-4 text-[15px] leading-5"
          disabled={!props.controller.canSubmit()}
          aria-busy={busy()}
          onMouseDown={keep}
          onClick={(event: MouseEvent) => {
            sent = event.timeStamp
            props.controller.submit()
          }}
        >
          {label()}
          <Show when={busy()} fallback={<Icon name={props.controller.mode() === "shell" ? "enter" : "arrow-up"} />}>
            <Loader class="size-4" />
          </Show>
        </Button>
      </Show>
    </div>
  )
}

function ComposerSuggestionImage(props: {
  attachment: ComposerAttachment
  preview: (attachment: ComposerAttachment) => Promise<string | undefined>
}) {
  const [url] = createResource(() => props.attachment, props.preview)
  const src = () => (url.state === "ready" ? url() : undefined)

  return (
    <Show when={src()} fallback={<Icon name="outline-photo" size="small" class="shrink-0 text-v2-icon-icon-muted" />}>
      {(value) => <img src={value()} alt="" class="size-4 shrink-0 rounded-[3px] object-cover" />}
    </Show>
  )
}

function ComposerSuggestionIcon(props: {
  item: ComposerSuggestion
  preview?: (attachment: ComposerAttachment) => Promise<string | undefined>
}) {
  if (props.item.kind === "attachment") {
    const attachment = props.item.attachment

    if (attachment?.mime.startsWith("image/") && props.preview)
      return <ComposerSuggestionImage attachment={attachment} preview={props.preview} />

    return <FileIcon node={{ path: attachment?.filename ?? props.item.label, type: "file" }} class="size-4 shrink-0" />
  }

  if (props.item.kind === "session") return <Icon name="comment" class="shrink-0" />

  if (props.item.kind === "agent") return <Icon name="brain" size="small" class="shrink-0 text-icon-info-active" />

  if (props.item.kind === "skill") return <Icon name="post-skill" class="shrink-0" />

  if (props.item.kind === "command") return null

  return (
    <FileIcon
      node={{ path: props.item.path ?? props.item.label, type: props.item.kind === "reference" ? "directory" : "file" }}
      class="size-4 shrink-0"
    />
  )
}
