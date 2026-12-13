import { ImagePreview } from "@opencode/ui/image-preview"
import { useDialog } from "@opencode/ui/context/dialog"
import type { ReferenceInfo, SessionInfo } from "@opencode/client/promise"
import type { Links, MountedSession } from "@opencode/plugin/gui"
import { createComponent, createEffect, createMemo, createSignal, on, onCleanup } from "solid-js"
import { Predicate } from "effect"
import type { ComposerSuggestion } from "./types"
import { createComposerEditor, type ComposerEditorModel } from "./editor/interaction"
import { selectionFromLines, type SelectedLineRange, useFile } from "@/workspaces/files/model"
import { useComments } from "@/composer/comments"
import { useCommand } from "@/shell/commands/command"
import { useLanguage } from "@/runtime/i18n/language"
import { orderedSpeeds } from "@/providers/models/speed"
import { usePluginHost } from "@/runtime/plugin/host"
import { usePluginAttachment } from "@/runtime/plugin/host-apis"
import { usePlatform } from "@/runtime/platform/platform"
import { useWorkspaceLocation } from "@/workspaces/location"
import { useData, useServer } from "@/runtime/server/current"
import { useServerSDK } from "@/runtime/server/client"
import { readLocalImage } from "@/runtime/server/image"
import { showToast } from "@/shell/notifications/toast"
import { formatServerError } from "@/runtime/server/errors"
import { Skill } from "@opencode/schema/skill"
import { Session } from "@opencode/schema/session"
import { abort } from "@opencode/util/abort"
import { parseSessionMention } from "@opencode/util/session-mention"
import { createKnownServerSessions, createServerSessionEntries } from "@/shell/commands/palette"
import { rankSessionTitle } from "./session-match"
import { useTabs } from "@/shell/tabs/tabs"
import type { ComposerAdapter, ComposerControls, ComposerQueue } from "./adapter"
import { attachmentMentionLabels, isAttachment } from "./prompt-parts"
import { isCommentItem, type AttachmentMentionPart } from "./state"
import type { ComposerAttachment } from "./types"
import type { PromptHistoryComment } from "./history/entry"
import { createComposerHistory } from "./history/store"
import { createComposerSubmit } from "./submit"
import { composerSubmitView } from "./machine"
import { isComposerPopoverOpen } from "./suggestions/machine"
import { useAttachmentDestination } from "./attachments/destination"
import { parseClientSlashCommand } from "./client-slash-command"
import { composerSecrets, secretScopeKey } from "@/secrets/composer-secret-state"

const NO_ATTACHMENTS: ComposerAttachment[] = []

const NO_ATTACHMENT_MENTIONS: AttachmentMentionPart[] = []

const NO_SUGGESTIONS: ComposerSuggestion[] = []

function sameAttachments(a: readonly ComposerAttachment[], b: readonly ComposerAttachment[]) {
  if (a.length !== b.length) return false

  return a.every((item, index) => {
    const other = b[index]!

    if (
      item.type !== other.type ||
      item.id !== other.id ||
      item.filename !== other.filename ||
      item.mime !== other.mime
    )
      return false

    return item.type === "path"
      ? other.type === "path" && item.path === other.path
      : other.type === "image" && item.sourcePath === other.sourcePath
  })
}

function sameAttachmentMentions(a: readonly AttachmentMentionPart[], b: readonly AttachmentMentionPart[]) {
  if (a.length !== b.length) return false

  return a.every((item, index) => item.attachmentID === b[index]!.attachmentID && item.content === b[index]!.content)
}

export type ComposerModel = ComposerEditorModel & {
  readonly model: ComposerControls["model"]
}

const sendFailedTitle = {
  shell: "prompt.toast.shellSendFailed.title",
  command: "prompt.toast.commandSendFailed.title",
  prompt: "prompt.toast.promptSendFailed.title",
} as const

export function createComposerModel(adapter: ComposerAdapter, options?: { queue?: ComposerQueue }): ComposerModel {
  const sdk = useWorkspaceLocation()
  const data = useData()
  const server = useServer()

  const available = () =>
    server.conn.type !== "plugin" || !server.conn.managed || server.ctx.sdk.connection.status() === "connected"

  const files = useFile()
  const links = usePluginHost().links
  const plugins = usePluginAttachment()
  const comments = useComments()
  const dialog = useDialog()
  const command = useCommand()
  const language = useLanguage()
  const platform = usePlatform()
  const serverSDK = useServerSDK()
  const tabs = useTabs()
  const prompt = adapter.state
  // Editor actions write the captured store directly, rather than going through the context methods.
  createEffect(
    on(
      () => prompt.context.items(),
      (items) => prompt.quoteSource.retain(items.map((item) => item.key)),
    ),
  )
  let editor: HTMLDivElement | undefined
  // The element `prompt.stop` binds its keys to.
  const [editorElement, setEditorElement] = createSignal<HTMLDivElement>()
  // A path attachment's image is read through the server, which can see both local and uploaded paths.
  const pathImages = new Map<string, Promise<string | undefined>>()
  const pathImageReads = new AbortController()
  onCleanup(() => {
    abort(pathImageReads)
    pathImages.forEach((url) => void url.then((value) => value && URL.revokeObjectURL(value)))
  })

  const mode = () => prompt.mode.current()
  const history = createComposerHistory()

  const recent = createMemo(() => {
    const all = plugins.files.opened()
    const active = plugins.files.active()

    return active ? [active, ...all.filter((path) => path !== active)] : all
  })

  const attachments = createMemo(
    () => {
      const items = prompt.current().filter(isAttachment)

      return items.length ? items : NO_ATTACHMENTS
    },
    NO_ATTACHMENTS,
    { equals: sameAttachments },
  )

  const attachmentPills = createMemo(
    () => {
      const items = prompt.current().filter((part): part is AttachmentMentionPart => part.type === "attachment")

      return items.length ? items : NO_ATTACHMENT_MENTIONS
    },
    NO_ATTACHMENT_MENTIONS,
    { equals: sameAttachmentMentions },
  )

  const commentCount = createMemo(() => {
    if (mode() === "shell") return 0

    return prompt.context.items().filter(isCommentItem).length
  })

  const blank = createMemo(() => {
    const text = prompt
      .current()
      .map((part) => ("content" in part ? part.content : ""))
      .join("")

    return text.trim().length === 0 && attachments().length === 0 && commentCount() === 0
  })

  const stopping = createMemo(() => adapter.working() && blank())

  const placeholder = () => {
    if (mode() === "shell") return language.t("prompt.placeholder.shell", { example: "git status" })

    if (adapter.working() || (options?.queue?.count() ?? 0) > 0)
      return language.t("ui.promptInput.placeholder.followUp", { slash: "/", at: "@" })

    return language.t("ui.promptInput.placeholder.normal", { slash: "/", at: "@" })
  }

  const suggestion = createMemo(() => {
    if (adapter.kind !== "active-session") return undefined

    if (!available() || mode() !== "normal" || adapter.working()) return undefined

    if ((options?.queue?.count() ?? 0) > 0 || options?.queue?.editing()) return undefined

    if (!blank()) return undefined
    const text = adapter.suggestion?.text()

    return text?.trim() ? text : undefined
  })

  const historyComments = () => {
    const byID = new Map(comments.all().map((item) => [`${item.file}\n${item.id}`, item] as const))

    return prompt.context.items().flatMap((item) => {
      const comment = item.comment?.trim()

      if (!comment || item.type !== "file") return []
      const selection = item.commentID ? byID.get(`${item.path}\n${item.commentID}`)?.selection : undefined

      const nextSelection =
        selection ??
        (item.selection
          ? ({ start: item.selection.startLine, end: item.selection.endLine } satisfies SelectedLineRange)
          : undefined)

      if (!nextSelection) return []

      return [
        {
          id: item.commentID ?? item.key,
          path: item.path,
          selection: { ...nextSelection },
          comment,
          time: item.commentID ? (byID.get(`${item.path}\n${item.commentID}`)?.time ?? Date.now()) : Date.now(),
          origin: item.commentOrigin,
          preview: item.preview,
        } satisfies PromptHistoryComment,
      ]
    })
  }

  const restoreHistoryComments = (items: PromptHistoryComment[]) => {
    comments.replace(
      items.map((item) => ({
        id: item.id,
        file: item.path,
        selection: { ...item.selection },
        comment: item.comment,
        time: item.time,
      })),
    )
    // History records file comments only; notes and quotes stay with the draft while it is browsed.
    prompt.context.replaceComments([
      ...prompt.context.items().filter((item) => item.type !== "file"),
      ...items.map((item) => ({
        type: "file" as const,
        path: item.path,
        selection: selectionFromLines(item.selection),
        comment: item.comment,
        commentID: item.id,
        commentOrigin: item.origin,
        preview: item.preview,
      })),
    ])
  }

  const referenceDescription = (reference: ReferenceInfo) =>
    reference.source.type === "git" ? reference.source.repository : reference.source.path

  const references = createMemo(() =>
    (data.location.reference.list({ directory: sdk().directory }) ?? [])
      .filter((reference) => !reference.hidden)
      .map((reference) => ({
        id: `reference:${reference.name}`,
        kind: "reference" as const,
        label: `@${reference.name}`,
        path: reference.path,
        description: reference.description ?? referenceDescription(reference),
        mention: {
          type: "file" as const,
          path: reference.path,
          content: `@${reference.name}`,
          start: 0,
          end: 0,
          mime: "application/x-directory",
          filename: reference.name,
        },
      })),
  )

  const skills = createMemo(() => data.location.skill.list({ directory: sdk().directory }) ?? [])

  // Keep searched sessions local until one is actually picked, so opening `@` does not flush the global session
  // store once per search result across every open tab.
  const searchedSessions = new Map<string, SessionInfo>()

  const sessions = createServerSessionEntries({
    server: server.key,
    known: createKnownServerSessions(() => server.ctx),
    apply: server.ctx.data.session.apply,
    projects: server.ctx.projects.list,
    load: async (search, signal) => {
      const page = await serverSDK.api.session.list({ parentID: null, search, archived: false, limit: 50 }, { signal })
      page.data.forEach((session) => searchedSessions.set(session.id, session))

      return page
    },
    get: async (sessionID, signal) => {
      const session = await serverSDK.api.session.get({ sessionID }, { signal })
      searchedSessions.set(session.id, session)

      return session
    },
    untitled: () => language.t("command.session.new"),
    category: () => language.t("command.category.session"),
    recentCategory: () => language.t("palette.group.recentSessions"),
    recentLimit: Number.POSITIVE_INFINITY,
  })

  const attachedMentions = createMemo<ComposerSuggestion[]>(() => {
    const items = attachments()

    if (items.length === 0) return NO_SUGGESTIONS
    const labels = attachmentMentionLabels(items, attachmentPills())

    return items.map((attachment) => {
      const label = labels.get(attachment.id) ?? attachment.filename
      const detail = attachment.type === "path" ? attachment.path : attachment.sourcePath

      return {
        id: `attachment:${attachment.id}`,
        kind: "attachment" as const,
        label,
        description: detail && detail !== label ? detail : undefined,
        attachment,
        mention: {
          type: "attachment" as const,
          attachmentID: attachment.id,
          filename: attachment.filename,
          mime: attachment.mime,
          content: `@${label}`,
          start: 0,
          end: 0,
        },
      }
    })
  })

  const context = createMemo<ComposerSuggestion[]>(() => [
    ...attachedMentions(),
    ...references(),
    ...skills().map((skill) => ({
      id: `skill:${skill.id}`,
      kind: "skill" as const,
      label: `@${skill.id}`,
      description: skill.description,
      mention: {
        type: "skill" as const,
        id: Skill.ID.make(skill.id),
        name: Skill.Name.make(skill.name),
        content: `@${skill.id}`,
        start: 0,
        end: 0,
      },
    })),
    ...adapter
      .controls()
      .agents.available.filter((agent) => !agent.hidden && agent.mode !== "primary")
      .map((agent) => ({
        id: `agent:${agent.name}`,
        kind: "agent" as const,
        label: `@${agent.name}`,
        mention: { type: "agent" as const, name: agent.name, content: `@${agent.name}`, start: 0, end: 0 },
      })),
    ...recent().map((path) => ({
      id: `file:${path}`,
      kind: "file" as const,
      label: path,
      path,
      recent: true,
      mention: { type: "file" as const, path, content: `@${path}`, start: 0, end: 0 },
    })),
  ])

  const slashCommands = createMemo(() => [
    ...(data.location.command.list({ directory: sdk().directory }) ?? []).map((item) => ({
      id: `custom.${item.name}`,
      trigger: item.name,
      title: item.name,
      description: item.description,
      type: "custom" as const,
    })),
    ...command.options
      .filter((item) => !item.disabled && !item.id.startsWith("suggested.") && item.slash)
      .map((item) => ({
        id: item.id,
        trigger: item.slash!,
        title: item.title,
        description: item.description,
        arguments: item.slashArguments,
        type: "builtin" as const,
      })),
  ])

  const commands = createMemo<ComposerSuggestion[]>(() => [
    ...slashCommands().map((item) => ({
      id: item.id,
      kind: "command" as const,
      label: `/${item.trigger}`,
      trigger: item.trigger,
      title: item.title,
      description: item.description,
      keybind: command.keybindParts(item.id),
    })),
  ])

  const variants = createMemo(() => ["default", ...adapter.controls().model.selection.variant.list()])

  const submission = createComposerSubmit({
    adapter,
    mode,
    commands: () => data.location.command.list({ directory: sdk().directory }),
    editor: () => editor,
    queueScroll: () => requestAnimationFrame(() => editor?.scrollIntoView({ block: "nearest" })),
    addToHistory: (value, mode) => controller.addHistory(value, mode),
    removeFromHistory: (value, mode, comments) => history.remove(value, mode, mode === "shell" ? [] : comments),
    resetHistory: () => controller.resetHistory(),
    closePopover: () => controller.dispatch({ type: "popover.close" }),
    delivery: (alternate) => {
      const queue = options?.queue

      if (!queue) return "steer"

      return (alternate ? queue.alternate() : queue.delivery()) ?? "steer"
    },
    queueFirst: (inboxID) => options?.queue?.first(inboxID),
    ready: (sessionID) => plugins.ready(server.key, sessionID),
    notify: {
      missingSelection: () =>
        showToast({
          title: language.t("prompt.toast.modelAgentRequired.title"),
          description: language.t("prompt.toast.modelAgentRequired.description"),
        }),
      unqueueable: () => showToast({ title: language.t("prompt.toast.unqueueable.title") }),
      failed: (kind, error) =>
        showToast({
          title: language.t(sendFailedTitle[kind]),
          description:
            kind === "command"
              ? formatServerError(error, language.t, language.t("common.requestFailed"))
              : composerErrorMessage(language, error),
        }),
    },
    comments: {
      capture: historyComments,
      clear: comments.clear,
      remove: comments.remove,
      restore: restoreHistoryComments,
    },
    secrets: {
      capture: () => {
        const key = secretScopeKey(adapter.kind === "active-session" ? adapter.session().id : undefined, sdk().directory)

        return [...composerSecrets.attached(key)]
      },
      clear: () => {
        const key = secretScopeKey(adapter.kind === "active-session" ? adapter.session().id : undefined, sdk().directory)
        composerSecrets.clearAttached(key)
      },
      restore: (items) => {
        const key = secretScopeKey(adapter.kind === "active-session" ? adapter.session().id : undefined, sdk().directory)
        composerSecrets.restore(key, items)
      },
    },
    clientCommand: (text) => {
      const selected = parseClientSlashCommand(slashCommands(), text)

      if (!selected) return

      // A command declines only keys, so a slash command's `false` means nothing more.
      return async () => {
        await command.trigger(selected.id, "slash", selected.input)
      }
    },
  })

  const submitView = createMemo(() => composerSubmitView(submission.state()))

  const commentSendable = () =>
    available() && !adapter.controls().model.loading && submitView().canSubmit && !options?.queue?.undoing()

  const controller = createComposerEditor({
    store: prompt.store,
    history: {
      entries: (mode) => history.entries(mode).map((entry) => ({ prompt: entry.prompt, metadata: entry.comments })),
      add: (value, mode) => history.add(value, mode, mode === "shell" ? [] : historyComments()),
      capture: historyComments,
      // SAFETY: `entries` stores each entry's comments as its metadata, and the editor restores only metadata it read there.
      restore: (metadata) => restoreHistoryComments(metadata as PromptHistoryComment[]),
    },
    commands,
    context,
    // The server narrows by the first word; the title match then needs the whole query.
    requestSessionSearch: (word, signal) => sessions.search(word, signal).then(() => undefined),
    searchSessions: (query) => {
      const project = sdk().current?.project.id

      const open = new Set(
        tabs.store.flatMap((tab) => (tab.type === "session" && tab.server === server.key ? [tab.sessionId] : [])),
      )

      return sessions
        .items("")
        .flatMap((entry) => {
          if (adapter.kind === "active-session" && entry.sessionID === adapter.session().id) return []
          const mention = entry.sessionID && parseSessionMention(entry.sessionID)

          if (!mention) return []
          const local = !project || entry.project?.id === project || entry.directory === sdk().directory

          // A bare `@` offers this project's recent sessions; other projects appear once a title is typed.
          if (!query && !local) return []
          const rank = query ? rankSessionTitle(entry.title, query) : 0

          if (rank === undefined) return []

          const suggestion: ComposerSuggestion = {
            id: `session:${mention.id}`,
            kind: "session",
            label: entry.title,
            description: entry.description,
            mention: {
              type: "session",
              id: Session.ID.make(mention.id),
              content: `@${entry.title}`,
              start: 0,
              end: 0,
            },
          }

          return [{ suggestion, local, rank, open: open.has(mention.id), updated: entry.updated ?? 0 }]
        })
        .toSorted(
          (a, b) =>
            Number(b.local) - Number(a.local) ||
            a.rank - b.rank ||
            Number(b.open) - Number(a.open) ||
            b.updated - a.updated,
        )
        .slice(0, 5)
        .map((item) => item.suggestion)
    },
    searchContextFiles: async (query, signal) =>
      (await files.searchFilesAndDirectories(query, { signal })).map((path) => ({
        id: `file:${path}`,
        kind: "file",
        label: path,
        path,
        mention: { type: "file", path, content: `@${path}`, start: 0, end: 0 },
      })),
    onQuoteComment: (item, comment) => prompt.context.updateComment(item.commentID, { comment }),
    quoteComment: prompt.quoteComment,
    onContextRemove(item) {
      if (item.type === "file" && item.commentID) comments.remove(item.path, item.commentID)
    },
    openAttachment(attachment, origin) {
      void controller.previewAttachment(attachment).then((src) => {
        if (src) dialog.show(() => createComponent(ImagePreview, { src, alt: attachment.filename, origin }))
      })
    },
    readImage(path) {
      const existing = pathImages.get(path)

      if (existing) return existing

      const url = readLocalImage(serverSDK.api, sdk().directory, path, pathImageReads.signal)
        .then((blob) => blob && URL.createObjectURL(blob))
        .catch(() => undefined)

      pathImages.set(path, url)
      // A failed read retries the next time the attachment shows.
      void url.then((value) => value || pathImages.delete(path))

      return url
    },
    openContext(key) {
      const item = controller.contextItem(key)

      if (item?.type === "note") {
        // The plugin that attached the note reveals its subject.
        const href = item.live?.href ?? item.href

        if (href) links.open({ href, origin: item.origin, session: plugins.current() })

        return
      }

      if (item?.type === "file") openComment(item, links, plugins.current(), comments)
    },
    onEditor(element) {
      // SAFETY: the editor's only `setEditor` call passes its editable root, a `<div>` (`editor/editor.tsx`).
      editor = element as HTMLDivElement
      setEditorElement(editor)

      if (adapter.kind === "active-session") adapter.setEditor(editor)
    },
    onSuggestionSelect(item) {
      if (item.kind === "session" && item.mention?.type === "session") {
        const session = searchedSessions.get(item.mention.id)

        if (session) data.session.remember(session)

        return
      }

      if (item.kind !== "command") return
      const selected = slashCommands().find((entry) => entry.id === item.id)

      if (!selected || selected.type === "custom") return

      if (selected.arguments) return

      return () => command.trigger(selected.id, "slash")
    },
    attachments: {
      picker: platform.openAttachmentPickerDialog,
      directory: () => sdk().directory,
      destination: useAttachmentDestination(adapter.controls),
      isDialogActive: () => !!dialog.active,
      duplicate: () => showToast({ title: language.t("prompt.toast.attachmentDuplicate.title") }),
      onUploadError: (error) =>
        showToast({
          variant: "error",
          title: language.t("prompt.toast.uploadFailed.title"),
          description: composerErrorMessage(language, error),
        }),
      onError: (error) =>
        showToast({
          variant: "error",
          title: language.t("common.requestFailed"),
          description: error instanceof Error ? error.message : String(error),
        }),
      readClipboardImage: platform.readClipboardImage,
      getPathForFile: platform.getPathForFile,
      onDragCancel: platform.onDragCancel,
      store: platform.draftStore?.putBlob,
    },
    view: {
      placeholder,
      suggestion:
        adapter.kind === "active-session"
          ? {
              text: suggestion,
              acceptLabel: () => language.t("prompt.suggestion.accept"),
              clear: () => adapter.suggestion?.clear(),
            }
          : undefined,
      get agent() {
        const agents = adapter.controls().agents

        return agents.visible && agents.options.length > 0
          ? {
              options: () => adapter.controls().agents.options.map((name) => ({ id: name, label: name })),
              current: () => adapter.controls().agents.current,
              onSelect: (value: string) => adapter.controls().agents.select(value),
              keybind: () => command.keybindParts("agent.cycle"),
            }
          : undefined
      },
      variant: {
        options: () => {
          const preview = adapter.controls().model.preview

          return (preview ? ["default", ...preview.variants] : variants()).map((value) => ({ id: value, label: value }))
        },
        current: () =>
          adapter.controls().model.preview?.variant ??
          adapter.controls().model.selection.variant.current() ??
          "default",
        onSelect: (value) => {
          if (adapter.controls().model.loading) return

          adapter.controls().model.selection.variant.set(value === "default" ? undefined : value)
        },
        keybind: () => command.keybindParts("model.variant.cycle"),
      },
      speed: {
        options: () =>
          orderedSpeeds(adapter.controls().model.selection.speed?.list() ?? []).map((id) =>
            id === undefined ? { id: "standard", label: language.t("composer.speed.standard") } : { id, label: id },
          ),
        current: () => adapter.controls().model.selection.speed?.current() ?? "standard",
        onSelect: (value) => {
          if (adapter.controls().model.loading) return

          adapter.controls().model.selection.speed?.set(value === "standard" ? undefined : value)
        },
        keybind: () => command.keybindParts("model.speed.cycle"),
      },
      submit: {
        available,
        stopping,
        held: () => submitView().held,
        busy: () => submitView().busy,
        canSubmit: () => submitView().canSubmit,
        working: adapter.working,
        queue: options?.queue,
        quote:
          adapter.kind === "active-session"
            ? {
                available: commentSendable,
                delivery: () => (adapter.working() ? (options?.queue?.alternate() ?? "steer") : undefined),
                onSubmit: submission.submitComment,
              }
            : undefined,
        comment:
          adapter.kind === "active-session"
            ? {
                available: commentSendable,
                delivery: () => (adapter.working() ? (options?.queue?.delivery() ?? "steer") : undefined),
                onSubmit: (key: string, comment: string) =>
                  submission.submitComment(key, comment, { alternate: false }),
              }
            : undefined,
        onSubmit: (submitOptions) => {
          if (!available()) return
          const queue = options?.queue

          if (queue?.undoing()) return

          // Confirming an edit re-admits the queued prompt instead of sending
          // the composer value as a new prompt. Enter keeps it queued in
          // place; the alternate action sends it as a steer.
          if (queue?.editing()) {
            queue.confirmEdit(submitOptions?.alternate ? "steer" : "queue")

            return
          }

          // With no draft to send, the explicit alternate shortcut acts on the next queued prompt.
          // Plain Enter, touch's primary send and an empty shell composer still do nothing.
          if (submitOptions?.alternate && mode() === "normal" && blank()) {
            if (adapter.working() && submitView().canSubmit && prompt.context.items().length === 0) queue?.steerFirst()

            return
          }

          if (adapter.kind === "active-session") {
            const suggested = !submitOptions?.alternate && !submitOptions?.first ? suggestion() : undefined
            adapter.suggestion?.clear()

            if (suggested) {
              prompt.set([{ type: "text", content: suggested, start: 0, end: suggested.length }], suggested.length)
            }
          }

          void submission.submit(new Event("submit"), submitOptions)
        },
        onStop: () => void submission.stop(),
      },
    },
  })

  Object.defineProperty(controller, "model", { get: () => adapter.controls().model })

  command.register("composer-editor", () => [
    {
      id: "file.attach",
      title: language.t("prompt.action.attachFile"),
      category: language.t("command.category.file"),
      keybind: "mod+u",
      editable: true,
      disabled: mode() !== "normal",
      onSelect: () => controller.attach(),
    },
    {
      id: "prompt.mode.toggle",
      title: language.t("command.prompt.mode.toggle"),
      category: language.t("command.category.session"),
      keybind: "mod+shift+x",
      onSelect: () => void controller.dispatch({ type: mode() === "normal" ? "mode.shell" : "mode.normal" }),
    },
    {
      id: "prompt.mode.shell",
      title: language.t("command.prompt.mode.shell"),
      category: language.t("command.category.session"),
      disabled: mode() === "shell",
      onSelect: () => void controller.dispatch({ type: "mode.shell" }),
    },
    {
      id: "prompt.mode.normal",
      title: language.t("command.prompt.mode.normal"),
      category: language.t("command.category.session"),
      disabled: mode() === "normal",
      onSelect: () => void controller.dispatch({ type: "mode.normal" }),
    },
    {
      id: "prompt.stop",
      title: language.t("command.prompt.stop"),
      category: language.t("command.category.session"),
      keybind: "escape,ctrl+g",
      editable: true,
      target: editorElement,
      disabled: !adapter.working() && !submitView().held,
      // An open list, a queued prompt being edited and shell mode each take the key first in the editor.
      skip: (event) =>
        isComposerPopoverOpen(controller.state) ||
        (event.key === "Escape" && (!!options?.queue?.editing() || mode() === "shell")),
      onSelect: () => void submission.stop(),
    },
  ])

  // SAFETY: the `model` getter defined on the controller above completes `ComposerModel`.
  return controller as ComposerModel
}

function composerErrorMessage(language: ReturnType<typeof useLanguage>, cause: unknown) {
  if (Predicate.hasProperty(cause, "message") && Predicate.isString(cause.message)) return cause.message

  if (
    Predicate.hasProperty(cause, "data") &&
    Predicate.hasProperty(cause.data, "message") &&
    Predicate.isString(cause.data.message) &&
    cause.data.message
  )
    return cause.data.message

  return language.t("common.requestFailed")
}

function openComment(
  item: { path: string; commentID?: string; commentOrigin?: "review" | "file" },
  links: Links,
  session: MountedSession | undefined,
  comments: ReturnType<typeof useComments>,
) {
  if (!item.commentID) return
  // The plugin that owns the comment's origin reveals it (the review diff or a file tab), keeping the conversation.
  // It opens first, so a preview it replaces unmounts before the request, which then waits for the view to answer.
  links.open({ href: item.path, origin: item.commentOrigin, exact: true, background: true, session })
  comments.open({ file: item.path, id: item.commentID })
}
