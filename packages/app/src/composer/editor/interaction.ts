import { Predicate } from "effect"
import { createEffect, createMemo, createSignal, on, onCleanup, untrack, type Accessor } from "solid-js"
import { unwrap } from "solid-js/store"
import { useFilteredList } from "@opencode/ui/hooks"
import { abort } from "@opencode/util/abort"
import { createComposerAttachments, type ComposerAttachmentConfig } from "../attachments/attachments"
import type { Upload } from "../attachments/uploads"
import { resolveBlobUrl } from "@/runtime/persistence/drafts"
import { createComposerEditorActions, type ComposerStateStoreInput } from "./actions"
import type {
  ComposerAttachment,
  ComposerComment,
  ComposerHistory,
  ComposerHistoryEntry,
  ComposerOption,
  ComposerPersistedState,
  ComposerSuggestion,
} from "../types"
import {
  composerPopoverActiveID,
  createComposerInteractionState,
  isComposerPopoverOpen,
  selectComposerMode,
  transitionComposer,
  type ComposerInteractionCommand,
  type ComposerInteractionEvent,
  type ComposerInteractionState,
  type ComposerSavedDraft,
} from "../suggestions/machine"
import { getCursorPosition, setCursorPosition, setSelectionRange } from "./dom"
import { clonePrompt, insertAttachmentMention, isAttachment, promptLength } from "../prompt-parts"
import type { ComposerDelivery, ComposerQueue } from "../adapter"
import { isCommentItem } from "../state"
import { createQuoteCommentController, type QuoteCommentController } from "../quote-comment-machine"
import {
  INITIAL_MENTION_SEARCH_STATE,
  isMentionFileStale,
  selectMentionFiles,
  selectMentionSessionsPending,
  transitionMentionSearch,
  type MentionSearchEffect,
  type MentionSearchEvent,
} from "./mention-search-machine"

const MENTION_CONTEXT_CLOSED: MentionSearchEvent = Object.freeze({ type: "context.closed" })

export type ComposerSelectControl = {
  options: Accessor<ComposerOption[]>
  current: Accessor<string>
  onSelect: (id: string) => void
  keybind?: Accessor<string[]>
}

export type ComposerEditorView = {
  draftOnly?: boolean
  placeholder?: Accessor<string>
  suggestion?: {
    text: Accessor<string | undefined>
    acceptLabel: Accessor<string>
    clear: () => void
  }
  add?: {
    onAttach: () => void
  }
  agent?: ComposerSelectControl
  variant?: ComposerSelectControl
  speed?: ComposerSelectControl
  submit: {
    available?: Accessor<boolean>
    stopping: Accessor<boolean>
    /** A send pressed while agents and models load, which goes through once they do. */
    held?: Accessor<boolean>
    /** A send is held, or is preparing and handing off its draft; the submit button shows progress. */
    busy?: Accessor<boolean>
    /** False while a send, client command or quote is underway, so the composer cannot submit it twice. */
    canSubmit?: Accessor<boolean>
    working?: Accessor<boolean>
    queue?: ComposerQueue
    /** The quote comment editor's Mod+Enter send, which takes the composer's Mod+Enter delivery. */
    quote?: ComposerCommentSend
    /** A plugin comment editor's send, which takes the follow-up behavior the composer's Enter uses. */
    comment?: ComposerCommentSend
    onSubmit: (options?: { alternate?: boolean; first?: boolean }) => void
    onStop: () => void
  }
  shell?: {
    onOpen: () => void
    onClose: () => void
  }
}

/** Sends one attached part on its own; `delivery` is undefined while the session is idle. */
export type ComposerCommentSend = {
  available: Accessor<boolean>
  delivery: Accessor<ComposerDelivery | undefined>
  onSubmit: (key: string, comment: string) => Promise<boolean>
}

const DRAFT_EDITED: ComposerInteractionEvent = Object.freeze({ type: "draft.edited" })

const HISTORY_RESET: ComposerInteractionEvent = Object.freeze({ type: "history.reset" })

const NO_IDS: readonly string[] = Object.freeze([])

export function createComposerEditor(input: {
  store: ComposerStateStoreInput
  history?: ComposerHistory
  commands: Accessor<ComposerSuggestion[]>
  context: Accessor<ComposerSuggestion[]>
  searchContextFiles: (query: string, signal?: AbortSignal) => ComposerSuggestion[] | Promise<ComposerSuggestion[]>
  /** Reads reactively, so newly found sessions refresh the list without waiting on file search. */
  searchSessions?: (query: string) => ComposerSuggestion[]
  /** Loads sessions matching `word` into what `searchSessions` reads; settles once they are in. */
  requestSessionSearch?: (word: string, signal: AbortSignal) => Promise<void>
  openAttachment?: (attachment: ComposerAttachment, origin?: HTMLElement) => void
  /** An object URL for the image file at this path, which a path attachment references without its bytes. */
  readImage?: (path: string) => Promise<string | undefined>
  openContext?: (key: string) => void
  onContextRemove?: (item: ComposerComment) => void
  onQuoteComment?: (item: Extract<ComposerComment, { type: "quote" }>, comment: string) => void
  quoteComment?: QuoteCommentController
  onEditor?: (element: HTMLElement) => void
  onSuggestionSelect?: (item: ComposerSuggestion) => (() => void) | void
  view: ComposerEditorView
  attachments?: ComposerAttachmentConfig
}) {
  let editor: HTMLElement | undefined
  let fileInput: HTMLInputElement | undefined
  let focusFrame: number | undefined
  let focusRequest: { cursor: number; selectionEnd?: number; composing: boolean } | undefined
  // The user is writing: they tapped into the editor, pressed a key in the composer, or an action of theirs returned
  // focus to it (editing a queued prompt, closing the model picker). A session or draft opening focuses the editor
  // without a keyboard and does not count.
  const [composing, setComposing] = createSignal(false)

  const cancelFocus = () => {
    if (focusFrame === undefined) return
    cancelAnimationFrame(focusFrame)
    focusFrame = undefined
    focusRequest = undefined
  }

  const flushFocus = () => {
    const request = focusRequest

    if (!request) return
    cancelFocus()

    if (!editor) return

    editor.focus()

    if (request.composing) setComposing(true)

    if (request.selectionEnd !== undefined && request.selectionEnd > request.cursor) {
      setSelectionRange(editor, request.cursor, request.selectionEnd)

      return
    }

    setCursorPosition(editor, request.cursor)
  }

  onCleanup(cancelFocus)
  const draft = createComposerEditorActions(input.store)
  const quoteComment = input.quoteComment ?? createQuoteCommentController()
  // A signal, not a store: the machine shares frozen states, which a store write would merge into and mutate. Memos
  // keep readers of one field from rerunning when another changes.
  const [readState, writeState] = createSignal(createComposerInteractionState())
  const popover = createMemo(() => readState().popover)
  const drag = createMemo(() => readState().drag)
  const focus = createMemo(() => readState().focus)
  const activeContextID = createMemo(() => readState().activeContextID)

  const state: ComposerInteractionState = {
    get popover() {
      return popover()
    },
    get drag() {
      return drag()
    },
    get focus() {
      return focus()
    },
    get activeContextID() {
      return activeContextID()
    },
  }

  // The draft holds the only copy of the mode, so hydration, queue edits and sends change it without the editor.
  const mode = () => selectComposerMode(draft.state)

  createEffect(on(mode, (next) => dispatch({ type: "mode.synced", mode: next }), { defer: true }))
  // Another draft replaces this one, so neither recalled history nor its saved draft applies to it.
  createEffect(
    on(
      () => draft.state,
      () => dispatch(HISTORY_RESET),
      { defer: true },
    ),
  )

  function addPart(part: ComposerPersistedState["prompt"][number]) {
    if (isAttachment(part)) return false

    if (part.type === "file" || part.type === "agent") {
      draft.addMention(part)

      return true
    }

    draft.addText(part.content)

    return true
  }

  const attachments = input.attachments
    ? createComposerAttachments({
        ...input.attachments,
        capture: () => ({
          scope: unwrap(draft.state),
          current: () => draft.state.prompt,
          cursor: () => draft.state.cursor,
          set: (prompt, cursor) => {
            const inlineChanged = !sameInlineParts(draft.state.prompt, prompt)
            draft.setPrompt(prompt, cursor)
            dispatch(DRAFT_EDITED)

            if (inlineChanged && cursor !== undefined && editor && document.activeElement === editor)
              restoreFocus(cursor)
          },
        }),
        editor: () => editor,
        focusEditor: () => editor?.focus(),
        addPart,
        setDraggingType: (type) => dispatch({ type: type ? "drag.enter" : "drag.leave" }),
        shouldMentionPaste: () => mode() === "normal",
      })
    : undefined

  // Recalled history stays recalled until a file is actually added, so a cancelled picker loses nothing.
  const attach = () => {
    if (!attachments) {
      input.view.add?.onAttach()

      return
    }

    // The add menu leaves focus on its trigger, so return it to the editor once files are picked.
    attachments.pick(
      () => fileInput?.click(),
      () => restoreFocus(),
    )
  }

  // Debounced and abortable: each keystroke or close replaces the pending searches instead of queueing behind them.
  const [mentionSearch, setMentionSearch] = createSignal(INITIAL_MENTION_SEARCH_STATE)
  const mentionRuns = new Map<number, { timer: ReturnType<typeof setTimeout>; controller?: AbortController }>()

  const dispatchMentionSearch = (event: MentionSearchEvent) => {
    const previous = untrack(mentionSearch)
    const next = transitionMentionSearch(previous, event)

    if (next.state !== previous) setMentionSearch(next.state)
    next.effects.forEach(runMentionSearch)
  }

  const runMentionSearch = (effect: MentionSearchEffect) => {
    const attempt = effect.attempt

    if (effect.type === "file.debounce") {
      mentionRuns.set(attempt, {
        timer: setTimeout(() => dispatchMentionSearch({ type: "file.debounce.fired", attempt }), effect.delayMs),
      })

      return
    }

    clearTimeout(mentionRuns.get(attempt)?.timer)

    if (effect.type === "file.abort" || effect.type === "session.abort") {
      const controller = mentionRuns.get(attempt)?.controller
      mentionRuns.delete(attempt)

      if (controller) abort(controller)

      return
    }

    const controller = new AbortController()

    if (effect.type === "file.search") {
      mentionRuns.set(attempt, {
        controller,
        timer: setTimeout(() => dispatchMentionSearch({ type: "file.timed-out", attempt }), effect.timeoutMs),
      })
      void Promise.try(() => input.searchContextFiles(effect.query, controller.signal)).then(
        (items) => dispatchMentionSearch({ type: "file.resolved", attempt, items }),
        () => dispatchMentionSearch({ type: "file.failed", attempt }),
      )

      return
    }

    mentionRuns.set(attempt, {
      controller,
      timer: setTimeout(() => dispatchMentionSearch({ type: "session.timed-out", attempt }), effect.timeoutMs),
    })
    // A failed search settles too: the titles already known still match locally.
    const settled = () => dispatchMentionSearch({ type: "session.settled", attempt })
    void Promise.try(() => input.requestSessionSearch?.(effect.word, controller.signal)).then(settled, settled)
  }

  createEffect(() => {
    if (state.popover.type !== "context") return untrack(() => dispatchMentionSearch(MENTION_CONTEXT_CLOSED))
    const query = state.popover.query
    untrack(() => dispatchMentionSearch({ type: "context.changed", query, hasSessions: !!input.requestSessionSearch }))
  })
  onCleanup(() => dispatchMentionSearch({ type: "disposed" }))

  const contextOpen = createMemo(() => state.popover.type === "context")
  const fileRows = createMemo(() => selectMentionFiles(mentionSearch()))

  const contextList = useFilteredList<ComposerSuggestion>({
    items: (query) => {
      if (!contextOpen()) return []

      const sessions = input.searchSessions?.(query) ?? []

      // Only session titles and attachment filenames contain spaces; fuzzy matches elsewhere would keep the popover over prose.
      if (/\s/.test(query)) {
        const attachments = input.context().filter((item) => item.kind === "attachment" && item.label.includes(" "))

        return [...attachments, ...sessions]
      }

      const fixed = input.context().filter((item) => item.kind !== "file")
      const recent = input.context().filter((item) => item.kind === "file" && item.recent)

      const seen = new Set(recent.map((item) => item.id))

      return [...fixed, ...sessions, ...recent, ...fileRows().filter((item) => !seen.has(item.id))]
    },
    key: (item) => item.id,
    filterKeys: ["label"],
    skipFilter: (item) => item.kind === "session" || (item.kind === "file" && !item.recent),
    groupBy: (item) => {
      if (item.kind === "attachment") return "attachment"

      if (item.kind === "session") return "session"

      if (item.kind === "reference") return "reference"

      if (item.kind === "skill") return "skill"

      if (item.kind === "agent") return "agent"

      if (item.kind === "resource") return "resource"

      if (item.recent) return "recent"

      return "file"
    },
    sortGroupsBy: (a, b) => {
      const order = ["attachment", "skill", "agent", "session", "reference", "resource", "recent", "file"]

      return order.indexOf(a.category) - order.indexOf(b.category)
    },
  })

  const commandList = useFilteredList<ComposerSuggestion>({
    items: () => input.commands(),
    key: (item) => item.id,
    filterKeys: ["trigger", "title"],
  })

  const list = () => (state.popover.type === "context" ? contextList : commandList)

  const history = createMemo<ComposerSuggestion[]>(() =>
    (input.history?.entries(mode()) ?? []).map((entry, index) => ({
      id: `history:${index}`,
      kind: "history",
      label: entry.prompt.map((part) => ("content" in part ? part.content : "")).join(""),
      description: entry.prompt.flatMap((part) => (isAttachment(part) ? [part.filename] : [])).join(", "),
      history: entry,
    })),
  )

  // Files from the previous query stay listed while the next search runs, but the keyboard can't highlight or pick them.
  const stale = (item: ComposerSuggestion) =>
    state.popover.type === "context" &&
    item.kind === "file" &&
    !item.recent &&
    isMentionFileStale(mentionSearch(), state.popover.query)

  const selectable = () => suggestions().flatMap((item) => (stale(item) ? [] : [item.id]))

  const suggestions = () => {
    if (state.popover.type !== "history") return list().flat()
    const query = state.popover.query.trim().toLowerCase()

    return history().filter((item) => `${item.label} ${item.description}`.toLowerCase().includes(query))
  }

  const execute = (command: ComposerInteractionCommand) => {
    if (command.type === "history.preview") {
      const item = history().find((entry) => entry.id === command.id)

      if (item?.history) applyHistory(item.history, { focus: false })

      return
    }

    if (command.type === "history.apply") {
      applyHistory(command.entry, { cursor: command.cursor })

      return
    }

    if (command.type === "history.restore") {
      applyHistory(command.draft.entry, { cursor: command.draft.cursor, focus: command.focus })

      return
    }

    if (command.type === "draft.setMode") {
      draft.setMode(command.mode)

      if (command.mode === "shell") input.view.shell?.onOpen()

      if (command.mode === "normal") input.view.shell?.onClose()

      return
    }

    if (command.type === "draft.setText") {
      draft.setText(command.value)

      return
    }

    if (command.type === "draft.addText") {
      draft.addText(command.value)

      return
    }

    if (command.type === "draft.removeTextBefore") {
      draft.removeTextBefore(command.value)

      return
    }

    if (command.type === "mention.add") {
      if (command.item.mention) draft.addMention(command.item.mention, command.range)

      return
    }

    if (command.type === "popover.filter") {
      ;(command.popover === "command" ? commandList : contextList).onInput(command.query)

      return
    }

    if (command.type === "suggestion.select") {
      const item = suggestions().find((entry) => entry.id === command.id)

      if (item) dispatch({ type: "popover.select", item })

      return
    }

    if (command.type === "focus.editor") requestAnimationFrame(() => editor?.focus())
  }

  // Effects dispatch too, so neither the transition nor its commands subscribe the caller.
  function dispatch(event: ComposerInteractionEvent) {
    return untrack(() => {
      if (event.type === "popover.active" && !selectable().includes(event.id)) return false

      if (event.type === "popover.close") cancelFocus()
      const previous = readState()
      const result = transitionComposer(previous, event, draft.state)
      const action = event.type === "popover.select" ? input.onSuggestionSelect?.(event.item) : undefined

      if (event.type === "popover.select") {
        if (!action) result.commands.forEach(execute)

        if (action && event.item.kind === "command" && previous.popover.type !== "command-menu") {
          draft.setPrompt(draft.state.prompt.filter(isAttachment), 0)
        }
      }

      if (result.state !== previous) writeState(result.state)

      if (event.type !== "popover.select") result.commands.forEach(execute)
      action?.()

      return result.handled
    })
  }

  const onKeyDown = (event: KeyboardEvent, height?: number) => {
    // Escape, Enter and Tab cancel, confirm or cycle IME candidates; Safari can report them as keyCode 229.
    if (
      event.isComposing ||
      (event.keyCode === 229 && (event.key === "Escape" || event.key === "Enter" || event.key === "Tab"))
    )
      return true

    flushFocus()

    const ctrl = event.ctrlKey && !event.metaKey && !event.altKey && !event.shiftKey
    const open = isComposerPopoverOpen(readState())

    // Every keystroke lands here. With no list open only Escape, Backspace and Ctrl+G reach the machine, so typing
    // neither lists suggestions nor builds an event.
    const handled =
      (open || event.key === "Escape" || event.key === "Backspace" || (ctrl && event.key.toLowerCase() === "g")) &&
      dispatch({
        type: "key.down",
        key: event.key,
        ctrl,
        composing: event.isComposing,
        ids: open ? selectable() : NO_IDS,
        empty:
          event.key === "Backspace" &&
          draft.state.prompt.every((part) => !("content" in part) || part.content.length === 0),
      })

    if (handled) event.preventDefault()

    if (handled && event.key !== "Enter" && event.key !== "Tab" && isComposerPopoverOpen(readState())) {
      const activeID = composerPopoverActiveID(readState()) ?? ""
      requestAnimationFrame(() =>
        document.querySelector(`[data-suggestion-id="${CSS.escape(activeID)}"]`)?.scrollIntoView({ block: "nearest" }),
      )
    }

    if (handled) return true

    // The suggestion lists don't page, and a page key must not move the caret out of the query or page the timeline.
    if (
      isComposerPopoverOpen(readState()) &&
      (event.key === "PageUp" || event.key === "PageDown") &&
      !event.shiftKey &&
      !event.altKey &&
      !event.ctrlKey &&
      !event.metaKey
    ) {
      event.preventDefault()

      return true
    }

    if (event.key === "Escape" && input.view.submit.queue?.editing()) {
      event.preventDefault()
      input.view.submit.queue.cancelEdit()

      return true
    }

    if (
      !open &&
      !event.shiftKey &&
      !event.altKey &&
      !event.ctrlKey &&
      !event.metaKey &&
      event.key === "Tab" &&
      acceptSuggestion()
    ) {
      event.preventDefault()

      return true
    }

    if (
      !open &&
      !event.shiftKey &&
      !event.altKey &&
      !event.ctrlKey &&
      !event.metaKey &&
      event.key === "Escape" &&
      dismissSuggestion()
    ) {
      event.preventDefault()

      return true
    }

    if (
      !event.altKey &&
      !event.ctrlKey &&
      !event.metaKey &&
      (event.key === "ArrowUp" || event.key === "ArrowDown") &&
      (event.shiftKey
        ? event.key === "ArrowUp" && openHistory(height)
        : navigateHistory(event.key === "ArrowUp" ? "up" : "down"))
    ) {
      event.preventDefault()

      return true
    }

    return event.defaultPrevented
  }

  createEffect(() => {
    if (!isComposerPopoverOpen(state)) return
    const ids = selectable()

    if (state.popover.activeID ? state.popover.chosen && ids.includes(state.popover.activeID) : ids.length === 0) return
    dispatch({ type: "popover.results", ids })
  })

  // A space ends the mention once nothing matches, so `@` can still start ordinary prose.
  createEffect(() => {
    if (state.popover.type !== "context" || !/\s/.test(state.popover.query)) return

    if (selectMentionSessionsPending(mentionSearch(), state.popover.query, !!input.requestSessionSearch)) return

    if (contextList.grouped.state === "ready" && contextList.flat().length === 0) dispatch({ type: "popover.close" })
  })

  const restoreFocus = (cursor = draft.state.cursor ?? promptLength(draft.state.prompt), selectionEnd?: number) =>
    requestFocus({ cursor, selectionEnd, composing: true })

  // Focus for a draft that just loaded: the caret lands as with restoreFocus, but the user has not started writing.
  const focusDraft = (cursor = draft.state.cursor ?? promptLength(draft.state.prompt), selectionEnd?: number) =>
    requestFocus({ cursor, selectionEnd, composing: false })

  const acceptSuggestion = () => {
    if (isComposerPopoverOpen(readState())) return false
    const text = input.view.suggestion?.text()

    if (!text) return false
    input.view.suggestion?.clear()
    draft.setText(text)
    dispatch(DRAFT_EDITED)
    restoreFocus(text.length)

    return true
  }

  const dismissSuggestion = () => {
    if (isComposerPopoverOpen(readState())) return false

    if (!input.view.suggestion?.text()) return false
    input.view.suggestion.clear()

    return true
  }

  const requestFocus = (request: { cursor: number; selectionEnd?: number; composing: boolean }) => {
    cancelFocus()
    focusRequest = request
    focusFrame = requestAnimationFrame(flushFocus)
  }

  const applyHistory = (entry: ComposerHistoryEntry, options?: { focus?: boolean; cursor?: number }) => {
    input.history?.restore?.(entry.metadata)
    const cursor = options?.cursor ?? promptLength(entry.prompt)
    draft.setPrompt(clonePrompt(entry.prompt), cursor)

    if (options?.focus !== false) restoreFocus(cursor)
  }

  const captureDraft = (): ComposerSavedDraft => ({
    entry: { prompt: clonePrompt(draft.state.prompt), metadata: input.history?.capture?.() },
    cursor: draft.state.cursor,
  })

  const caretInEditor = (element: HTMLElement) => {
    const selection = window.getSelection()

    return !!selection?.isCollapsed && element.contains(selection.anchorNode)
  }

  // `height` is the composer's height before the first preview replaces the draft; the composer keeps it while open.
  const openHistory = (height?: number) => {
    if (isComposerPopoverOpen(readState()) || !editor || !history().length || !caretInEditor(editor)) return false

    if (draft.state.prompt.some((part) => "content" in part && part.content.length > 0)) return false

    return dispatch({ type: "history.open", id: history()[0]!.id, saved: captureDraft(), height })
  }

  const navigateHistory = (direction: "up" | "down") => {
    if (isComposerPopoverOpen(readState()) || !input.history || !editor || !caretInEditor(editor)) return false
    const text = draft.state.prompt.map((part) => ("content" in part ? part.content : "")).join("")

    return dispatch({
      type: "history.step",
      direction,
      text,
      cursor: getCursorPosition(editor) ?? text.length,
      entries: input.history.entries(mode()),
      capture: captureDraft,
    })
  }

  return {
    state,
    mode,
    view: input.view,
    composing,
    setComposing,
    suggestions,
    dispatch,
    onKeyDown,
    acceptSuggestion,
    dismissSuggestion,
    value() {
      return draft.state.prompt.map((part) => ("content" in part ? part.content : "")).join("")
    },
    parts() {
      return draft.state.prompt
    },
    contextItem(id: string) {
      return draft.state.context.items.find((item) => item.key === id)
    },
    comments() {
      return draft.state.context.items.filter(isCommentItem)
    },
    files() {
      return draft.state.context.items.flatMap((item) => (item.type === "file" && !item.comment?.trim() ? [item] : []))
    },
    attachments(): ComposerAttachment[] {
      return draft.state.prompt.filter(isAttachment)
    },
    uploads(): Upload[] {
      return attachments?.pending() ?? []
    },
    cancelUpload(id: string) {
      attachments?.cancel(id)
    },
    toggleContext(id: string) {
      dispatch({ type: "context.active", id })
      input.openContext?.(id)
    },
    quoteComment,
    focusQuotePrompt: () => restoreFocus(),
    commentQuote(id: string, comment: string) {
      const item = draft.state.context.items.find((entry) => entry.key === id)

      if (item?.type === "quote") input.onQuoteComment?.(item, comment)
    },
    async searchPaths(query: string) {
      return (await input.searchContextFiles(query)).flatMap((item) => (item.path ? [item.path] : []))
    },
    removeContext(id: string) {
      const item = draft.state.context.items.find((entry) => entry.key === id)

      if (item) input.onContextRemove?.(item)
      draft.removeContext(id)
      quoteComment.retain(draft.state.context.items.map((entry) => entry.key))
      dispatch(DRAFT_EDITED)

      if (state.activeContextID === id) dispatch({ type: "context.active", id })
    },
    openAttachment(attachment: ComposerAttachment, origin?: HTMLElement) {
      input.openAttachment?.(attachment, origin)
    },
    mentionAttachment(attachment: ComposerAttachment) {
      const current = draft.state.prompt

      if (!current.some((part) => isAttachment(part) && part.id === attachment.id)) return
      const cursor = Math.min(draft.state.cursor ?? promptLength(current), promptLength(current))
      const currentPopover = readState().popover

      const range =
        currentPopover.type === "context" ? activeMentionRange(current, cursor, currentPopover.query) : undefined

      const inserted = insertAttachmentMention(current, cursor, attachment, range)
      draft.setPrompt(inserted.prompt, inserted.cursor)
      dispatch({ type: "popover.close" })
      dispatch(DRAFT_EDITED)
      restoreFocus(inserted.cursor)
    },
    /** The image an attachment shows, whether its bytes are in the draft store or in a file at its path. */
    previewAttachment(attachment: ComposerAttachment): Promise<string | undefined> {
      if (!attachment.mime.startsWith("image/")) return Promise.resolve(undefined)

      if (attachment.type === "image") return resolveBlobUrl(attachment.blob)

      return input.readImage?.(attachment.path) ?? Promise.resolve(undefined)
    },
    removeAttachment(id: string) {
      draft.removeAttachment(id)
      dispatch(DRAFT_EDITED)
    },
    canSubmit() {
      if (input.view.submit.available?.() === false) return false

      if (input.view.submit.canSubmit?.() === false) return false

      if (input.view.draftOnly) return false

      if (attachments?.pending().length) return false
      const persisted = draft.state

      if (selectComposerMode(persisted) === "shell") {
        return persisted.prompt.some((part) => "content" in part && !!part.content.trim())
      }

      if (persisted.prompt.some(isAttachment)) return true

      if (persisted.context.items.some(isCommentItem)) return true

      if (!isComposerPopoverOpen(readState()) && input.view.suggestion?.text()) return true

      return persisted.prompt.some((part) => "content" in part && !!part.content.trim())
    },
    setEditor(element: HTMLElement) {
      editor = element
      input.onEditor?.(element)
    },
    restoreCaret() {
      if (editor) setCursorPosition(editor, draft.state.cursor ?? promptLength(draft.state.prompt))
    },
    restoreFocus,
    focusDraft,
    onInput(value: string, prompt?: ComposerPersistedState["prompt"], cursor?: number) {
      cancelFocus()

      if (prompt) draft.setPrompt(prompt, cursor)

      if (input.view.draftOnly) return
      dispatch({ type: "input.changed", value, persist: !prompt })
    },
    onCursor(cursor: number) {
      draft.setCursor(cursor)
    },
    openCommands() {
      dispatch({ type: "commands.open" })
    },
    openContext() {
      dispatch({ type: "context.open" })
    },
    openShell() {
      dispatch({ type: "mode.shell" })
    },
    submit(options?: { alternate?: boolean; first?: boolean }) {
      if (input.view.submit.available?.() === false) return

      if (input.view.draftOnly) return

      if (attachments?.pending().length) return
      input.view.submit.onSubmit(options)
      dispatch({ type: "popover.close" })
    },
    stop() {
      input.view.submit.onStop()
    },
    addHistory(prompt: ComposerPersistedState["prompt"], mode: "normal" | "shell") {
      input.history?.add(prompt, mode)
    },
    resetHistory() {
      dispatch(HISTORY_RESET)
    },
    onPaste(event: ClipboardEvent) {
      const clipboard = event.clipboardData
      const text = clipboard?.getData("text/plain")

      if (attachments && shouldHandlePasteAsAttachment(clipboard, !!input.attachments?.readClipboardImage)) {
        void attachments.handlePaste(event)

        return
      }

      if (!text) return
      event.preventDefault()
      // insertText emits input events per line, repeatedly parsing and saving the draft.
      // Escaped HTML inserts multiline text once and preserves native selection and undo.
      const normalized = text.replace(/\r\n?/g, "\n")
      const multiline = normalized.includes("\n")

      const value = multiline
        ? normalized.replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll(">", "&gt;")
        : normalized

      if (
        Predicate.isFunction(document.execCommand) &&
        document.execCommand(multiline ? "insertHTML" : "insertText", false, value)
      )
        return
      const target = event.currentTarget
      const selection = window.getSelection()

      if (!(target instanceof HTMLElement) || !selection?.rangeCount || !target.contains(selection.anchorNode)) return
      const range = selection.getRangeAt(0)
      range.deleteContents()
      const node = document.createTextNode(normalized)
      range.insertNode(node)
      range.setStartAfter(node)
      range.collapse(true)
      selection.removeAllRanges()
      selection.addRange(range)
      target.dispatchEvent(new InputEvent("input", { bubbles: true, inputType: "insertFromPaste", data: normalized }))
    },
    // The document's dragover owns the drag state. A dragleave fires on every move between the editor's own
    // nodes, so clearing the state here made the dropzone flicker.
    onDragEnter(event: DragEvent) {
      event.preventDefault()
    },
    onDragOver(event: DragEvent) {
      event.preventDefault()
    },
    clearDrag() {
      dispatch({ type: "drag.leave" })
    },
    onDrop(event: DragEvent) {
      event.preventDefault()
      dispatch({ type: "drag.leave" })

      if (attachments) {
        event.stopPropagation()
        void attachments.handleDrop(event)

        return
      }
    },
    attach,
    setFileInput(element: HTMLInputElement) {
      fileInput = element
    },
    addAttachments(files: File[]) {
      if (!attachments) return
      void attachments.addAttachments(files)
      restoreFocus()
    },
    setQuery(value: string) {
      dispatch({ type: "popover.query", value })
    },
  }
}

export type ComposerEditorModel = ReturnType<typeof createComposerEditor>

function sameInlineParts(a: ComposerPersistedState["prompt"], b: ComposerPersistedState["prompt"]) {
  const inlineA = a.filter((part) => !isAttachment(part))
  const inlineB = b.filter((part) => !isAttachment(part))

  if (inlineA.length !== inlineB.length) return false

  return inlineA.every((part, index) => {
    const other = inlineB[index]!

    return part.type === other.type && part.content === other.content
  })
}

function activeMentionRange(prompt: ComposerPersistedState["prompt"], cursor: number, query: string) {
  const start = cursor - query.length - 1

  if (start < 0) return undefined
  const text = prompt.map((part) => (isAttachment(part) ? "" : part.content)).join("")

  if (text.slice(start, cursor) !== `@${query}`) return undefined

  return { start, end: cursor }
}

export function shouldHandlePasteAsAttachment(
  clipboard: (Pick<DataTransfer, "types"> & { items: ArrayLike<Pick<DataTransferItem, "kind">> }) | null,
  readClipboardImage: boolean,
) {
  const types = Array.from(clipboard?.types ?? [])

  // Word, Excel and other Office apps add RTF and a rendered image beside the text; paste the text.
  // Browsers' "Copy image" also puts text/plain and text/html next to the image, but never RTF.
  if (types.includes("text/plain") && types.includes("text/rtf")) return false

  if (Array.from(clipboard?.items ?? []).some((item) => item.kind === "file")) return true

  if (types.some((type) => type.startsWith("text/"))) return false

  return readClipboardImage
}
